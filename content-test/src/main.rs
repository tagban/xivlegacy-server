// garlemald-server — Rust port of a FINAL FANTASY XIV v1.23b server emulator (lobby/world/map)
// Copyright (C) 2026  Samuel Stegall
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU Affero General Public License for more details.
//
// You should have received a copy of the GNU Affero General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `content-test`: a standalone runner for **Lua-authored** quest-walkthrough
//! tests: a dedicated exe that drives the real content engine in-process so
//! quest/opener walkthroughs can be authored in Lua next to the content.
//!
//! It hosts a spec Lua VM that loads `describe`/`it` test files from
//! `scripts/tests/`, exposes a `walkthrough` bridge bound to the real
//! map-server [`map_server::lua::LuaEngine`] (a separate per-script VM), runs
//! every registered case, and reports pass/fail with a non-zero exit code on
//! any failure, so CI can gate on it.
//!
//! ```text
//! content-test [--script-root DIR] [--specs DIR] [--filter SUBSTR]
//! ```
//! Defaults resolve `./scripts/lua` and `./scripts/tests` (run from the repo
//! root, as the other `run-*.sh` scripts do), falling back to the workspace
//! paths baked in at build time so `cargo run -p content-test` works too.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use mlua::{Function, Lua, Table};

mod client_steps;
mod combat;
mod disconnect;
mod journal;
mod quest_item_rules;
mod quest_items;
mod walkthrough;
use combat::CombatWalkthrough;
use walkthrough::Walkthrough;

#[derive(Parser)]
#[command(
    name = "content-test",
    about = "Garlemald Lua content walkthrough test runner"
)]
struct Args {
    /// Lua content scripts root (default: ./scripts/lua).
    #[arg(long)]
    script_root: Option<PathBuf>,
    /// Spec files root (default: ./scripts/tests).
    #[arg(long)]
    specs: Option<PathBuf>,
    /// Only run tests whose full name contains this substring.
    #[arg(long)]
    filter: Option<String>,

    /// Also cut each passing walkthrough at every client call, as a
    /// disconnect does, and report where the quest can't be finished or
    /// pays differently (see `disconnect.rs`). Report only: the exit code
    /// stays that of the specs.
    #[arg(long)]
    disconnect: bool,

    /// CI gate: explore every quest script as `--disconnect` does (no
    /// walkthrough replay) and fail when a disconnect can leave a quest
    /// that can't be finished (STUCK) or pay a reward twice (PAID TWICE).
    #[arg(long)]
    disconnect_gate: bool,

    /// Report what dropping each quest before it completes leaves the
    /// player (see `disconnect::abandon`). Report only.
    #[arg(long)]
    abandon: bool,

    /// As `--abandon`, and exit non-zero on a drop that keeps a payout a
    /// retake pays again (KEPT PAYOUT: EXP, gil, seals, sellable or
    /// tradeable items). Story items are reported only.
    #[arg(long)]
    abandon_gate: bool,

    /// CI gate (#995): explore every quest script and fail when a sequence
    /// it reaches is sent in the journal as a step the client doesn't have,
    /// or when map-server's journal_steps holds a row no step reaches.
    #[arg(long)]
    journal_gate: bool,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let script_root = resolve_root(args.script_root, "scripts/lua");
    let specs_root = resolve_root(args.specs, "scripts/tests");

    anyhow::ensure!(
        script_root.join("quests").is_dir(),
        "no quests/ under script root {}: pass --script-root",
        script_root.display(),
    );
    let framework = specs_root.join("framework").join("spec.lua");
    anyhow::ensure!(
        framework.is_file(),
        "spec framework not found at {}: pass --specs",
        framework.display(),
    );

    // One spec VM hosts the describe/it registry + both bridges. The Tier-2
    // combat bridge drives an async facade, so it blocks on a shared runtime.
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .context("building the combat runtime")?,
    );
    let lua = Lua::new();
    register_walkthrough(&lua, &script_root)?;
    register_combat(&lua, rt, &script_root)?;
    load_chunk(&lua, &framework).context("loading the spec framework")?;

    let specs = discover_specs(&specs_root);
    for spec in &specs {
        load_chunk(&lua, spec).with_context(|| format!("loading spec {}", spec.display()))?;
    }

    let cases = collect_cases(&lua).context("reading the registered test cases")?;
    println!(
        "content-test: {} spec file(s), {} case(s)\n",
        specs.len(),
        cases.len()
    );

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut disconnect_findings = 0usize;
    for (name, body) in &cases {
        if let Some(filter) = &args.filter
            && !name.contains(filter.as_str())
        {
            continue;
        }
        let _ = walkthrough::take_recordings();
        match body.call::<()>(()) {
            Ok(()) => {
                passed += 1;
                println!("  ok    {name}");
                if args.disconnect {
                    for rec in walkthrough::take_recordings() {
                        match disconnect::sweep(&rec) {
                            Ok(found) => {
                                for f in found {
                                    disconnect_findings += 1;
                                    println!(
                                        "  DROP  {} cut {} in {}: {}",
                                        f.quest,
                                        f.cut,
                                        f.step,
                                        f.problems.join("; ")
                                    );
                                }
                            }
                            Err(e) => println!("  DROP  {}: sweep failed: {e}", rec.code),
                        }
                    }
                }
            }
            Err(e) => {
                failed += 1;
                println!("  FAIL  {name}");
                for line in clean_error(&e.to_string()).lines() {
                    println!("          {line}");
                }
            }
        }
    }

    println!(
        "\n{passed} passed, {failed} failed, {} total",
        passed + failed
    );
    if args.disconnect {
        println!("{disconnect_findings} disconnect finding(s) in the walkthroughs\n");
    }
    let mut gate_failures = 0usize;
    let mut passes = Vec::new();
    if args.disconnect || args.disconnect_gate {
        passes.push(false);
    }
    if args.abandon || args.abandon_gate {
        passes.push(true);
    }
    let gating = |abandon: bool| {
        if abandon {
            args.abandon_gate
        } else {
            args.disconnect_gate
        }
    };
    let mut gate_kinds = Vec::new();
    for abandon in passes {
        let gate = gating(abandon);
        let rows = walkthrough::quest_rows(&script_root);
        let mut jobs = Vec::new();
        for rel in walkthrough::quest_files(&script_root) {
            if let Some(filter) = &args.filter
                && !rel.contains(filter.as_str())
            {
                continue;
            }
            let stem = rel
                .rsplit('/')
                .next()
                .unwrap_or(&rel)
                .trim_end_matches(".lua");
            let Some((quest_id, _, level)) = rows
                .iter()
                .find(|(_, class, _)| class.eq_ignore_ascii_case(stem))
            else {
                println!("  SKIP  {rel}: not in gamedata_quests");
                continue;
            };
            jobs.push((rel, *quest_id, *level));
        }
        // Each script gets its own engine, so the scripts spread over the
        // cores; the report keeps the file order.
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results: Vec<std::sync::Mutex<Option<disconnect::Explored>>> =
            jobs.iter().map(|_| std::sync::Mutex::new(None)).collect();
        // CONTENT_TEST_THREADS overrides (a machine short on memory).
        let workers = std::env::var("CONTENT_TEST_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map_or(1, |n| n.get())
                    .min(8)
            })
            .max(1);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((rel, quest_id, level)) = jobs.get(i) else {
                            break;
                        };
                        let result = if abandon {
                            disconnect::abandon(&script_root, rel, *quest_id, *level)
                        } else {
                            disconnect::explore(&script_root, rel, *quest_id, *level)
                        };
                        *results[i].lock().unwrap() = Some(result);
                    }
                });
            }
        });
        let scanned = jobs.len();
        let mut found = 0usize;
        for ((rel, _, _), result) in jobs.iter().zip(results) {
            match result.into_inner().unwrap() {
                Some(Ok(findings)) => {
                    for f in findings {
                        found += 1;
                        println!(
                            "  SCAN  {} cut {} in {}: {}",
                            f.quest,
                            f.cut,
                            f.step,
                            f.problems.join("; ")
                        );
                        let mut advised = Vec::new();
                        for p in f.problems.iter().filter(|p| disconnect::blocks_ci(p)) {
                            if gate {
                                gate_failures += 1;
                                if !gate_kinds.contains(&abandon) {
                                    gate_kinds.push(abandon);
                                }
                            }
                            let advice = disconnect::advice(p);
                            if !advised.contains(&advice) {
                                advised.push(advice);
                                println!("        fix: {advice}");
                            }
                            if gate && std::env::var_os("GITHUB_ACTIONS").is_some() {
                                // An annotation on the script in the PR's checks.
                                let what = if abandon { "Drop" } else { "Disconnect" };
                                println!(
                                    "::error file=scripts/lua/quests/{}.lua,title={what} in {}::{}: {p}. {advice} (see content-test/src/disconnect.rs)",
                                    f.quest, f.step, f.quest
                                );
                            }
                        }
                    }
                }
                Some(Err(e)) => {
                    // A script the explorer can't run is a gap in the gate.
                    if gate {
                        gate_failures += 1;
                        if !gate_kinds.contains(&abandon) {
                            gate_kinds.push(abandon);
                        }
                    }
                    println!("  SCAN  {rel}: explore failed: {e}");
                    println!("        fix: {}", disconnect::advice("explore failed"));
                }
                None => {
                    if gate {
                        gate_failures += 1;
                        if !gate_kinds.contains(&abandon) {
                            gate_kinds.push(abandon);
                        }
                    }
                    println!("  SCAN  {rel}: explore didn't run");
                }
            }
        }
        let what = if abandon { "drop" } else { "disconnect" };
        println!("{found} {what} finding(s) over {scanned} quest script(s)");
    }
    if gate_kinds.contains(&false) {
        println!(
            "STUCK or PAID TWICE finding(s): each SCAN line names the quest \
             script, the step (hook and NPC class) and the state a disconnect saves (#969)"
        );
    }
    if gate_kinds.contains(&true) {
        println!(
            "KEPT PAYOUT or KEPT STORY ITEMS finding(s): each SCAN line names the quest \
             script, the state it was dropped at and what the player kept"
        );
    }
    if args.journal_gate {
        let workers = std::env::var("CONTENT_TEST_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map_or(1, |n| n.get())
                    .min(8)
            });
        let (problems, items) = journal::check(&script_root, args.filter.as_deref(), workers);
        for p in &problems {
            println!("  JOURNAL {p}");
            println!("        fix: {}", journal::ADVICE);
            if std::env::var_os("GITHUB_ACTIONS").is_some() {
                println!("::error file=map-server/src/journal_steps.rs,title=Journal step::{p}");
            }
        }
        for p in &items {
            println!("  ITEMS {p}");
            let advice = if p.contains("the Current text prints") {
                quest_items::PRINTED_ADVICE
            } else {
                quest_items::ADVICE
            };
            println!("        fix: {advice}");
            if std::env::var_os("GITHUB_ACTIONS").is_some() {
                println!("::error title=Quest Items::{p}");
            }
        }
        println!("{} journal step problem(s)", problems.len());
        println!("{} Quest Items problem(s)", items.len());
        gate_failures += problems.len() + items.len();
    }
    if gate_failures > 0 {
        println!("{gate_failures} gate failure(s)");
        std::process::exit(1);
    }
    if failed > 0 {
        std::process::exit(1);
    }
    Ok(())
}

/// CLI override wins; otherwise prefer `./REL` (run from repo root), then the
/// workspace path baked in at build time (so `cargo run` works anywhere).
fn resolve_root(cli: Option<PathBuf>, rel: &str) -> PathBuf {
    if let Some(p) = cli {
        return p;
    }
    let cwd_rel = PathBuf::from(rel);
    if cwd_rel.exists() {
        return cwd_rel;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|workspace| workspace.join(rel))
        .unwrap_or(cwd_rel)
}

/// Install the `walkthrough` global, bound to the content scripts root so each
/// call spins up its own isolated engine. `walkthrough.start("Man0l0")` starts
/// at SEQ_000. An optional second arg seeds the sequence, e.g.
/// `walkthrough.start("Man0l0", 10)` to walk the post-combat hand-off leg.
fn register_walkthrough(lua: &Lua, script_root: &Path) -> anyhow::Result<()> {
    let table = lua.create_table()?;
    let root = script_root.to_path_buf();
    let start = lua.create_function(move |lua, (code, seq): (String, Option<u32>)| {
        let w =
            Walkthrough::new(&root, &code, seq.unwrap_or(0)).map_err(mlua::Error::RuntimeError)?;
        lua.create_userdata(w)
    })?;
    table.set("start", start)?;
    let root = script_root.to_path_buf();
    let files = lua.create_function(move |_, ()| Ok(walkthrough::reward_guard_files(&root)))?;
    table.set("rewardGuardFiles", files)?;
    let root = script_root.to_path_buf();
    let sweep = lua.create_function(move |_, (rel, expect): (String, Option<String>)| {
        let expect = match expect.as_deref() {
            None | Some("complete") => walkthrough::SweepExpect::Complete,
            Some("give") => walkthrough::SweepExpect::Give,
            Some("battle") => walkthrough::SweepExpect::Battle,
            Some(other) => {
                return Err(mlua::Error::RuntimeError(format!(
                    "rewardSweep: unknown expectation '{other}'"
                )));
            }
        };
        walkthrough::reward_sweep(&root, &rel, expect).map_err(mlua::Error::RuntimeError)
    })?;
    table.set("rewardSweep", sweep)?;
    lua.globals().set("walkthrough", table)?;
    Ok(())
}

/// Install the `combat` global (`combat.start("Man0g0")`): the Tier-2 SEQ_005
/// force-kill bridge. Each `start` stands up a fresh facade (its own world +
/// registry + db), blocking on the shared runtime.
fn register_combat(
    lua: &Lua,
    rt: Arc<tokio::runtime::Runtime>,
    script_root: &Path,
) -> anyhow::Result<()> {
    let table = lua.create_table()?;
    let root = script_root.to_path_buf();
    let start = lua.create_function(move |lua, code: String| {
        let w = CombatWalkthrough::start(rt.clone(), &root, &code)
            .map_err(mlua::Error::RuntimeError)?;
        lua.create_userdata(w)
    })?;
    table.set("start", start)?;
    lua.globals().set("combat", table)?;
    Ok(())
}

fn load_chunk(lua: &Lua, path: &Path) -> anyhow::Result<()> {
    let src =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let name = format!("@{}", path.display());
    lua.load(&src).set_name(name.as_str()).exec()?;
    Ok(())
}

/// Pull `__SPEC.tests` (a `{ name, body }` array the framework builds) into a
/// Rust vector of `(name, function)`.
fn collect_cases(lua: &Lua) -> anyhow::Result<Vec<(String, Function)>> {
    let spec: Table = lua.globals().get("__SPEC")?;
    let tests: Table = spec.get("tests")?;
    let mut cases = Vec::new();
    for case in tests.sequence_values::<Table>() {
        let case = case?;
        let name: String = case.get("name")?;
        let body: Function = case.get("body")?;
        cases.push((name, body));
    }
    Ok(cases)
}

/// Recursively collect `*.lua` spec files, skipping the `framework/` dir
/// (loaded explicitly). Sorted for deterministic run order.
fn discover_specs(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.is_dir() {
                if p.file_name().and_then(|n| n.to_str()) == Some("framework") {
                    continue;
                }
                walk(&p, out);
            } else if p.extension().and_then(|s| s.to_str()) == Some("lua") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// Trim mlua's `runtime error:` prefix and the trailing Lua stack traceback so
/// the failure line shows just the assertion message.
fn clean_error(message: &str) -> String {
    let body = message.strip_prefix("runtime error: ").unwrap_or(message);
    match body.find("stack traceback:") {
        Some(i) => body[..i].trim_end().to_string(),
        None => body.trim_end().to_string(),
    }
}
