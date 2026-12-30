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

//! Map server entry point.
//!
//! The server itself lives in the `map_server` library crate so the engine
//! can also be embedded in-process (see the `content-test` runner). This
//! binary is a thin shim that just runs it.

use anyhow::Result;

/// Stack for the runtime's worker threads and for the thread that runs
/// the server's own future. Tokio's default is 2 MB and the main thread's
/// is the platform's (1 MB on Windows); a stack overflow aborts the whole
/// server, and the Lua command dispatchers are deep (#857).
const STACK: usize = 8 << 20;

fn main() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(STACK)
        .build()?;
    // `run` drives startup, the accept loop and the shutdown save itself,
    // so it gets a thread of the same size instead of the main thread.
    std::thread::Builder::new()
        .name("map-server".into())
        .stack_size(STACK)
        .spawn(move || runtime.block_on(map_server::run()))?
        .join()
        .map_err(|_| anyhow::anyhow!("the map server's thread panicked"))?
}
