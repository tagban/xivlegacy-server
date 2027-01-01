//! Ground height from the operator's own FFXIV 1.23b install, read at run
//! time (a port of `tools/terrain/xivterrain.py`; nothing from the client
//! is stored in the repo). An area's MapLayout file places collision meshes
//! (PHB files) in the world; floors are the up-facing triangles under a
//! point. Field layout coordinates are server world coordinates.
//!
//! Field zones are answered (`*Field*`), and the dungeons in [`DUNGEONS`]:
//! each of those lines up with its layout after one constant offset
//! (server = layout + offset), checked by walking it with tools/nav. Towns
//! and other dungeons don't line up yet (tools/terrain/README.md).
//!
//! The install is found from `XIVLEGACY_CLIENT_DIR`, then `XIV_CLIENT`.
//! Without one every query answers `None` and callers keep their height.
//! Areas load on a blocking thread the first time a zone is asked about;
//! until then the zone answers `Loading`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Triangle bucket size (yalms).
const CELL: f32 = 8.0;
/// A floor's normal must point at least this much up (cos of ~78 degrees).
const MIN_UP: f32 = 0.2;

/// What a ground query found.
#[derive(Debug, Clone, PartialEq)]
pub enum Floors {
    /// The zone's collision is loaded: every floor height, low to high
    /// (empty off the mesh).
    Known(Vec<f32>),
    /// The zone is loading (or has no layout, or no client is set up).
    Unknown,
}

type Mat = [[f32; 4]; 3];

fn matrix(pos: [f32; 3], rot: [f32; 3], scale: [f32; 3]) -> Mat {
    let (cx, sx) = (rot[0].cos(), rot[0].sin());
    let (cy, sy) = (rot[1].cos(), rot[1].sin());
    let (cz, sz) = (rot[2].cos(), rot[2].sin());
    let r = [
        [cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx],
        [sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx],
        [-sy, cy * sx, cy * cx],
    ];
    let mut m = [[0.0; 4]; 3];
    for i in 0..3 {
        m[i] = [
            r[i][0] * scale[0],
            r[i][1] * scale[1],
            r[i][2] * scale[2],
            pos[i],
        ];
    }
    m
}

fn compose(a: &Mat, b: &Mat) -> Mat {
    let mut m = [[0.0; 4]; 3];
    for i in 0..3 {
        for j in 0..4 {
            let mut s: f32 = (0..3).map(|k| a[i][k] * b[k][j]).sum();
            if j == 3 {
                s += a[i][3];
            }
            m[i][j] = s;
        }
    }
    m
}

fn apply(m: &Mat, v: [f32; 3]) -> [f32; 3] {
    let row = |i: usize| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2] + m[i][3];
    [row(0), row(1), row(2)]
}

fn find(hay: &[u8], needle: &[u8], from: usize, to: usize) -> Option<usize> {
    let to = to.min(hay.len());
    if from >= to || needle.len() > to - from {
        return None;
    }
    hay[from..to]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn f32_at(d: &[u8], o: usize) -> Option<f32> {
    u32_at(d, o).map(f32::from_bits)
}

fn vec3_at(d: &[u8], o: usize) -> Option<[f32; 3]> {
    Some([f32_at(d, o)?, f32_at(d, o + 4)?, f32_at(d, o + 8)?])
}

/// Server zone name -> layout area name: `sea0Field01` -> `sea_s0_fld01`.
/// Field zones only (see the module note).
pub fn area_name(zone_name: &str) -> Option<String> {
    let b = zone_name.as_bytes();
    if b.len() < 6 || !b[..3].iter().all(u8::is_ascii_lowercase) || !b[3].is_ascii_digit() {
        return None;
    }
    let rest = &zone_name[4..];
    let split = rest.find(|c: char| c.is_ascii_digit())?;
    let (kind, num) = rest.split_at(split);
    if kind != "Field" || num.is_empty() || !num.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let num: u32 = num.parse().ok()?;
    let reg = &zone_name[..3];
    Some(format!(
        "{reg}_{}{}_fld{num:02}",
        &reg[..1],
        &zone_name[3..4]
    ))
}

/// Dungeon zones whose layout lines up after one offset: (server zone name,
/// layout area, server = layout + offset). From `tools/nav/zones.json`,
/// where each was checked against the zone's monster spawns and walked
/// with go.py; these are the dungeons with battle leves (#845).
const DUNGEONS: &[(&str, &str, [f32; 3])] = &[
    ("sea0Dungeon01", "sea_s0_dun01", [-1730.0, 4.0, -1599.0]), // 131 Mistbeard Cove
    ("sea0Dungeon03", "sea_s0_dun03", [1184.0, -19.9, -767.0]), // 132 Cassiopeia Hollow
    ("fst0Dungeon01", "fst_f0_dun01", [-864.0, -24.0, -2208.0]), // 157 The Mun-Tuy Cellars
    ("wil0Dungeon02", "wil_w0_dun02", [128.0, 168.0, -1376.0]), // 176 Nanawa Mines
];

/// The layout area answering for `zone_name` and its offset (server =
/// layout + offset): a field zone at no offset, or one of [`DUNGEONS`].
fn area_of(zone_name: &str) -> Option<(String, [f32; 3])> {
    if let Some(name) = area_name(zone_name) {
        return Some((name, [0.0; 3]));
    }
    DUNGEONS
        .iter()
        .find(|(zone, _, _)| *zone == zone_name)
        .map(|(_, area, off)| (area.to_string(), *off))
}

/// One MapLayout file: its resource table and its collision placements.
struct Layout {
    resources: HashMap<String, HashMap<String, u32>>,
    blob: Vec<u8>,
    classes: HashMap<u32, String>,
}

impl Layout {
    fn parse(data: &[u8]) -> Option<Self> {
        let count = u32_at(data, 0x24)? as usize;
        let mut resources: HashMap<String, HashMap<String, u32>> = HashMap::new();
        for i in 0..count {
            let o = 0x60 + 32 * i;
            let raw = data.get(o..o + 24)?;
            let key = cstr(&raw[..16]);
            let typ: String = cstr(&raw[16..20]).chars().rev().collect();
            let rid = u32_at(data, o + 20)?;
            resources.entry(key).or_default().insert(typ, rid);
        }
        let base = find(data, b"SEDBlyb", 0, data.len())? + 0x30;
        let len = u32_at(data, base + 4)? as usize;
        let blob = data.get(base..(base + len).min(data.len()))?.to_vec();
        let mut l = Layout {
            resources,
            blob,
            classes: HashMap::new(),
        };
        let n = l.blob.len() / 4;
        for i in 0..n.saturating_sub(4) {
            if l.w(i + 1) == Some(0)
                && l.w(i + 3) == Some(0)
                && let Some(name) = l.string(l.w(i + 2).unwrap_or(0))
            {
                let plain = name.replace(['/', '_'], "");
                if name.contains('/')
                    && name.starts_with(|c: char| c.is_ascii_uppercase())
                    && !plain.is_empty()
                    && plain.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    let short = name.rsplit('/').next().unwrap_or("").to_string();
                    l.classes.insert((4 * i) as u32, short);
                }
            }
        }
        Some(l)
    }

    fn w(&self, i: usize) -> Option<u32> {
        u32_at(&self.blob, 4 * i)
    }

    fn word(&self, off: u32, k: usize) -> Option<u32> {
        self.w(off as usize / 4 + k)
    }

    fn vec(&self, off: u32) -> Option<[f32; 3]> {
        let i = off as usize / 4;
        Some([
            f32::from_bits(self.w(i)?),
            f32::from_bits(self.w(i + 1)?),
            f32::from_bits(self.w(i + 2)?),
        ])
    }

    fn string(&self, off: u32) -> Option<String> {
        let off = off as usize;
        if off == 0 || off >= self.blob.len() {
            return None;
        }
        let end = find(&self.blob, b"\0", off, self.blob.len())?;
        (end - off < 100).then(|| self.blob[off..end].iter().map(|&b| b as char).collect())
    }

    fn class_of(&self, off: u32) -> Option<&str> {
        self.classes.get(&self.word(off, 1)?).map(String::as_str)
    }

    /// (PHB DAT id, world matrix, resource key) for every placed collision
    /// mesh: attribute objects, and models whose resource key has a phb.
    fn collision(&self) -> Vec<(u32, Mat, String)> {
        let inst: std::collections::HashSet<u32> = self
            .classes
            .iter()
            .filter(|(_, v)| *v == "InstanceObject")
            .map(|(k, _)| *k)
            .collect();
        let n = self.blob.len() / 4;
        let mut out = Vec::new();
        for i in 1..n.saturating_sub(16) {
            if !self.w(i).is_some_and(|v| inst.contains(&v)) {
                continue;
            }
            let o = (4 * (i - 1)) as u32;
            let Some(parts) = (|| {
                let pos = [
                    f32::from_bits(self.word(o, 8)?),
                    f32::from_bits(self.word(o, 9)?),
                    f32::from_bits(self.word(o, 10)?),
                ];
                let m = matrix(
                    pos,
                    self.vec(self.word(o, 11)?)?,
                    self.vec(self.word(o, 12)?)?,
                );
                let base = self.word(o, 15)?;
                if self.class_of(base) == Some("UnitTreeObject") {
                    let (arr, n) = (self.word(base, 12)?, self.word(base, 13)?);
                    let mut parts = Vec::new();
                    for k in 0..n.min(100_000) {
                        let e = arr.checked_add(0x30 * k)?;
                        let local = matrix(
                            [
                                f32::from_bits(self.word(e, 0)?),
                                f32::from_bits(self.word(e, 1)?),
                                f32::from_bits(self.word(e, 2)?),
                            ],
                            self.vec(self.word(e, 3)?)?,
                            self.vec(self.word(e, 4)?)?,
                        );
                        parts.push((self.word(e, 6)?, compose(&m, &local)));
                    }
                    Some(parts)
                } else {
                    Some(vec![(base, m)])
                }
            })() else {
                continue;
            };
            for (obj, mat) in parts {
                let key = match self.class_of(obj) {
                    Some("AttributeBaseObject") => self.word(obj, 9).and_then(|w| self.string(w)),
                    Some("BGPartsBaseObject" | "BGChipBaseObject") => {
                        self.word(obj, 8).and_then(|w| self.string(w))
                    }
                    _ => None,
                };
                let Some(key) = key else { continue };
                if let Some(&rid) = self.resources.get(&key).and_then(|r| r.get("phb")) {
                    out.push((rid, mat, key));
                }
            }
        }
        out
    }
}

fn cstr(b: &[u8]) -> String {
    b.iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as char)
        .collect()
}

/// A PHB collision mesh: vertices and triangles.
struct Phb {
    verts: Vec<[f32; 3]>,
    tris: Vec<[u16; 3]>,
}

fn read_phb(data: &[u8]) -> Option<Phb> {
    let g = find(data, b"PHB.GBD", 0, data.len())?;
    let h = |k: usize| u32_at(data, g + 8 + 4 * k).map(|v| v as usize);
    let (o_tbc, l_tbc, o_verts, n_verts) = (h(9)?, h(10)?, h(12)?, h(13)?);
    let (mut n_tris, mut i, end) = (0usize, g + o_tbc, g + o_tbc + l_tbc);
    while let Some(at) = find(data, b"PHB.TBD", i, end) {
        let n = u32_at(data, at + 20)? as usize;
        let o_list = u32_at(data, at + 24)? as usize;
        for k in 0..n {
            n_tris = n_tris.max(usize::from(u16_at(data, at + o_list + 2 * k)?) + 1);
        }
        i = at + 8;
    }
    let verts = (0..n_verts)
        .map(|k| vec3_at(data, g + o_verts + 12 * k))
        .collect::<Option<Vec<_>>>()?;
    let t0 = (g + o_verts).checked_sub((8 * n_tris + 0x7F) & !0x7F)?;
    let tris = (0..n_tris)
        .map(|k| {
            let o = t0 + 8 * k;
            Some([u16_at(data, o)?, u16_at(data, o + 2)?, u16_at(data, o + 4)?])
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Phb { verts, tris })
}

fn cell_of(x: f32, z: f32) -> (i32, i32) {
    ((x / CELL).floor() as i32, (z / CELL).floor() as i32)
}

/// One area's floors (props left out), bucketed by cell. Each floor
/// triangle is stored once (three indices into `verts`); a cell lists the
/// triangles whose bounding box touches it, as a slice of `index` (#984).
pub struct Area {
    verts: Vec<[f32; 3]>,
    tris: Vec<[u32; 3]>,
    /// Cells with any floor, sorted.
    keys: Vec<(i32, i32)>,
    /// `index[starts[i]..starts[i + 1]]` are the triangles of `keys[i]`.
    starts: Vec<u32>,
    index: Vec<u32>,
}

impl Area {
    fn load(data_dir: &Path, layout: &[u8]) -> Option<Self> {
        let layout = Layout::parse(layout)?;
        let mut meshes: HashMap<u32, Option<Phb>> = HashMap::new();
        let mut verts: Vec<[f32; 3]> = Vec::new();
        let mut tris: Vec<[u32; 3]> = Vec::new();
        // (cell, triangle) for every cell a triangle's bounding box touches.
        let mut pairs: Vec<((i32, i32), u32)> = Vec::new();
        for (rid, m, key) in layout.collision() {
            // Scaled primitive colliders ("......col_cyln04_a"): tree
            // trunks, crates, posts.
            if key.get(6..).is_some_and(|k| k.starts_with("col_")) {
                continue;
            }
            let phb = meshes.entry(rid).or_insert_with(|| {
                std::fs::read(dat_path(data_dir, rid))
                    .ok()
                    .and_then(|d| read_phb(&d))
            });
            let Some(phb) = phb else { continue };
            let w: Vec<[f32; 3]> = phb.verts.iter().map(|&v| apply(&m, v)).collect();
            // This placement's vertex k is `verts[remap[k]]` once a kept
            // floor uses it.
            let mut remap = vec![u32::MAX; w.len()];
            for t in &phb.tris {
                let (Some(a), Some(b), Some(c)) = (
                    w.get(usize::from(t[0])),
                    w.get(usize::from(t[1])),
                    w.get(usize::from(t[2])),
                ) else {
                    continue;
                };
                let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                let n = [
                    u[1] * v[2] - u[2] * v[1],
                    u[2] * v[0] - u[0] * v[2],
                    u[0] * v[1] - u[1] * v[0],
                ];
                let ln = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                if ln == 0.0 || n[1] / ln < MIN_UP {
                    continue;
                }
                let (lo, hi) = (
                    cell_of(a[0].min(b[0]).min(c[0]), a[2].min(b[2]).min(c[2])),
                    cell_of(a[0].max(b[0]).max(c[0]), a[2].max(b[2]).max(c[2])),
                );
                let ids = t.map(|k| {
                    let r = &mut remap[usize::from(k)];
                    if *r == u32::MAX {
                        *r = verts.len() as u32;
                        verts.push(w[usize::from(k)]);
                    }
                    *r
                });
                let id = tris.len() as u32;
                tris.push(ids);
                for cx in lo.0..=hi.0 {
                    for cz in lo.1..=hi.1 {
                        pairs.push(((cx, cz), id));
                    }
                }
            }
        }
        drop(meshes);
        drop(layout);
        pairs.sort_unstable();
        let mut keys = Vec::new();
        let mut starts = Vec::new();
        let mut index = Vec::with_capacity(pairs.len());
        for (cell, id) in pairs {
            if keys.last() != Some(&cell) {
                keys.push(cell);
                starts.push(index.len() as u32);
            }
            index.push(id);
        }
        starts.push(index.len() as u32);
        verts.shrink_to_fit();
        tris.shrink_to_fit();
        keys.shrink_to_fit();
        starts.shrink_to_fit();
        Some(Area {
            verts,
            tris,
            keys,
            starts,
            index,
        })
    }

    /// (verts, tris, cell index entries, cells) counts.
    #[cfg(test)]
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        (
            self.verts.len(),
            self.tris.len(),
            self.index.len(),
            self.keys.len(),
        )
    }

    /// Bytes this area holds (its vectors' capacity).
    #[cfg(test)]
    pub fn heap_bytes(&self) -> usize {
        self.verts.capacity() * 12
            + self.tris.capacity() * 12
            + self.keys.capacity() * 8
            + self.starts.capacity() * 4
            + self.index.capacity() * 4
    }

    /// Every floor height under (x, z), low to high.
    pub fn floors(&self, x: f32, z: f32) -> Vec<f32> {
        let mut out = Vec::new();
        let ids = match self.keys.binary_search(&cell_of(x, z)) {
            Ok(i) => &self.index[self.starts[i] as usize..self.starts[i + 1] as usize],
            Err(_) => &[][..],
        };
        for &t in ids {
            let [a, b, c] = self.tris[t as usize];
            let [ax, ay, az] = self.verts[a as usize];
            let [bx, by, bz] = self.verts[b as usize];
            let [cx, cy, cz] = self.verts[c as usize];
            let d = (bx - ax) * (cz - az) - (cx - ax) * (bz - az);
            if d == 0.0 {
                continue;
            }
            let u = ((x - ax) * (cz - az) - (cx - ax) * (z - az)) / d;
            let v = ((bx - ax) * (z - az) - (x - ax) * (bz - az)) / d;
            if u < -1e-6 || v < -1e-6 || u + v > 1.0 + 1e-6 {
                continue;
            }
            out.push(ay + u * (by - ay) + v * (cy - ay));
        }
        out.sort_by(f32::total_cmp);
        // The same floor often comes from several overlapping meshes.
        let mut dedup: Vec<f32> = Vec::with_capacity(out.len());
        for y in out {
            if dedup.last().is_none_or(|l| y - l > 0.05) {
                dedup.push(y);
            }
        }
        dedup
    }
}

fn dat_path(data: &Path, rid: u32) -> PathBuf {
    data.join(format!(
        "{:02X}/{:02X}/{:02X}/{:02X}.DAT",
        rid >> 24,
        (rid >> 16) & 255,
        (rid >> 8) & 255,
        rid & 255
    ))
}

enum Slot {
    Loading,
    Ready(Option<Arc<Area>>),
}

struct Terrain {
    data: PathBuf,
    layouts: OnceLock<HashMap<String, PathBuf>>,
    areas: Mutex<HashMap<String, Slot>>,
}

impl Terrain {
    fn cache_path() -> PathBuf {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .unwrap_or_else(|| PathBuf::from(".cache"));
        base.join("xivlegacy").join("terrain_layouts.json")
    }

    /// Area name -> MapLayout path: the Python tool's cache, else a scan of
    /// the first bytes of every DAT (about 40 s cold), then cached.
    fn layouts(&self) -> &HashMap<String, PathBuf> {
        self.layouts.get_or_init(|| {
            let cache = Self::cache_path();
            if let Ok(text) = std::fs::read_to_string(&cache)
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
                && v.get("data").and_then(|d| d.as_str()) == self.data.to_str()
                && let Some(map) = v.get("layouts").and_then(|l| l.as_object())
            {
                return map
                    .iter()
                    .filter_map(|(k, p)| Some((k.clone(), self.data.join(p.as_str()?))))
                    .collect();
            }
            let mut found: HashMap<String, PathBuf> = HashMap::new();
            let mut paths = Vec::new();
            collect_dats(&self.data, 0, &mut paths);
            paths.sort();
            for path in paths {
                use std::io::Read;
                let Ok(mut f) = std::fs::File::open(&path) else {
                    continue;
                };
                let mut head = [0u8; 21];
                if f.read_exact(&mut head).is_err() || &head != b"MapLayoutResourceData" {
                    continue;
                }
                let mut buf = vec![0u8; 0x20000];
                let n = f.read(&mut buf).unwrap_or(0);
                buf.truncate(n);
                if let Some(i) = find(&buf, b"Root Folder\0", 0, buf.len()) {
                    let name = cstr(&buf[i + 12..]);
                    found.entry(name).or_insert(path);
                }
            }
            let rel: serde_json::Map<String, serde_json::Value> = found
                .iter()
                .filter_map(|(k, p)| {
                    let r = p.strip_prefix(&self.data).ok()?.to_str()?.to_string();
                    Some((k.clone(), serde_json::Value::String(r)))
                })
                .collect();
            let doc = serde_json::json!({ "data": self.data.to_str(), "layouts": rel });
            if let Some(dir) = cache.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&cache, doc.to_string());
            found
        })
    }
}

fn collect_dats(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if depth < 3 {
            if p.is_dir() {
                collect_dats(&p, depth + 1, out);
            }
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dat")) {
            out.push(p);
        }
    }
}

fn terrain() -> Option<&'static Arc<Terrain>> {
    static T: OnceLock<Option<Arc<Terrain>>> = OnceLock::new();
    T.get_or_init(|| {
        let Some(dir) =
            std::env::var_os("XIVLEGACY_CLIENT_DIR").or_else(|| std::env::var_os("XIV_CLIENT"))
        else {
            tracing::warn!(
                "terrain: XIVLEGACY_CLIENT_DIR (or XIV_CLIENT) not set; knockback hits won't push"
            );
            return None;
        };
        let data = PathBuf::from(dir).join("data");
        if !data.is_dir() {
            tracing::warn!(path = %data.display(), "terrain: no 1.23b data folder; knockback hits won't push");
            return None;
        }
        tracing::info!(path = %data.display(), "terrain: ground heights from the client install");
        Some(Arc::new(Terrain {
            data,
            layouts: OnceLock::new(),
            areas: Mutex::new(HashMap::new()),
        }))
    })
    .as_ref()
}

/// Starts loading `zone_name`'s terrain if it isn't loaded (no-op otherwise).
pub fn preload(zone_name: &str) {
    let _ = floors(zone_name, 0.0, 0.0);
}

/// Every floor under (x, z) in the zone named `zone_name`, or `Unknown`
/// while it loads (the first call starts the load on a blocking thread)
/// and where no answer is possible.
pub fn floors(zone_name: &str, x: f32, z: f32) -> Floors {
    // The runtime tests' zone ("test"): flat ground at y 0 everywhere.
    #[cfg(test)]
    if zone_name == "test" {
        let _ = (x, z);
        return Floors::Known(vec![0.0]);
    }
    let Some(t) = terrain() else {
        return Floors::Unknown;
    };
    let Some((name, [ox, oy, oz])) = area_of(zone_name) else {
        return Floors::Unknown;
    };
    let mut areas = match t.areas.lock() {
        Ok(a) => a,
        Err(_) => return Floors::Unknown,
    };
    match areas.get(&name) {
        Some(Slot::Ready(Some(a))) => Floors::Known(
            a.floors(x - ox, z - oz)
                .into_iter()
                .map(|y| y + oy)
                .collect(),
        ),
        Some(Slot::Ready(None)) | Some(Slot::Loading) => Floors::Unknown,
        None => {
            areas.insert(name.clone(), Slot::Loading);
            let t = t.clone();
            std::thread::spawn(move || {
                let area = t
                    .layouts()
                    .get(&name)
                    .and_then(|p| std::fs::read(p).ok())
                    .and_then(|d| Area::load(&t.data, &d))
                    .map(Arc::new);
                tracing::info!(area = %name, loaded = area.is_some(), "terrain: area loaded");
                if let Ok(mut a) = t.areas.lock() {
                    a.insert(name, Slot::Ready(area));
                }
            });
            Floors::Unknown
        }
    }
}

/// Whether `zone_name`'s terrain is loading right now (after `preload` or
/// a first `floors` call), so a caller that can afford to may wait for it.
pub fn loading(zone_name: &str) -> bool {
    let (Some(t), Some((name, _))) = (terrain(), area_of(zone_name)) else {
        return false;
    };
    t.areas
        .lock()
        .is_ok_and(|a| matches!(a.get(&name), Some(Slot::Loading)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The storage before #984 (a full triangle copy per cell), kept to
    /// check the compact one gives the same answers.
    mod before {
        use super::super::*;

        /// One area's floors (props left out), bucketed by cell.
        pub struct OldArea {
            pub cells: HashMap<(i32, i32), Vec<[f32; 9]>>,
        }

        impl OldArea {
            pub fn heap_bytes(&self) -> usize {
                self.cells.capacity() * 33
                    + self
                        .cells
                        .values()
                        .map(|v| v.capacity() * 36)
                        .sum::<usize>()
            }

            pub fn load(data_dir: &Path, layout: &[u8]) -> Option<Self> {
                let layout = Layout::parse(layout)?;
                let mut meshes: HashMap<u32, Option<Phb>> = HashMap::new();
                let mut cells: HashMap<(i32, i32), Vec<[f32; 9]>> = HashMap::new();
                for (rid, m, key) in layout.collision() {
                    // Scaled primitive colliders ("......col_cyln04_a"): tree
                    // trunks, crates, posts.
                    if key.get(6..).is_some_and(|k| k.starts_with("col_")) {
                        continue;
                    }
                    let phb = meshes.entry(rid).or_insert_with(|| {
                        std::fs::read(dat_path(data_dir, rid))
                            .ok()
                            .and_then(|d| read_phb(&d))
                    });
                    let Some(phb) = phb else { continue };
                    let w: Vec<[f32; 3]> = phb.verts.iter().map(|&v| apply(&m, v)).collect();
                    for t in &phb.tris {
                        let (Some(a), Some(b), Some(c)) = (
                            w.get(usize::from(t[0])),
                            w.get(usize::from(t[1])),
                            w.get(usize::from(t[2])),
                        ) else {
                            continue;
                        };
                        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                        let n = [
                            u[1] * v[2] - u[2] * v[1],
                            u[2] * v[0] - u[0] * v[2],
                            u[0] * v[1] - u[1] * v[0],
                        ];
                        let ln = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                        if ln == 0.0 || n[1] / ln < MIN_UP {
                            continue;
                        }
                        let tri = [a[0], a[1], a[2], b[0], b[1], b[2], c[0], c[1], c[2]];
                        let (lo, hi) = (
                            cell_of(a[0].min(b[0]).min(c[0]), a[2].min(b[2]).min(c[2])),
                            cell_of(a[0].max(b[0]).max(c[0]), a[2].max(b[2]).max(c[2])),
                        );
                        for cx in lo.0..=hi.0 {
                            for cz in lo.1..=hi.1 {
                                cells.entry((cx, cz)).or_default().push(tri);
                            }
                        }
                    }
                }
                Some(OldArea { cells })
            }

            /// Every floor height under (x, z), low to high.
            pub fn floors(&self, x: f32, z: f32) -> Vec<f32> {
                let mut out = Vec::new();
                for t in self.cells.get(&cell_of(x, z)).into_iter().flatten() {
                    let [ax, ay, az, bx, by, bz, cx, cy, cz] = *t;
                    let d = (bx - ax) * (cz - az) - (cx - ax) * (bz - az);
                    if d == 0.0 {
                        continue;
                    }
                    let u = ((x - ax) * (cz - az) - (cx - ax) * (z - az)) / d;
                    let v = ((bx - ax) * (z - az) - (x - ax) * (bz - az)) / d;
                    if u < -1e-6 || v < -1e-6 || u + v > 1.0 + 1e-6 {
                        continue;
                    }
                    out.push(ay + u * (by - ay) + v * (cy - ay));
                }
                out.sort_by(f32::total_cmp);
                // The same floor often comes from several overlapping meshes.
                let mut dedup: Vec<f32> = Vec::with_capacity(out.len());
                for y in out {
                    if dedup.last().is_none_or(|l| y - l > 0.05) {
                        dedup.push(y);
                    }
                }
                dedup
            }
        }
    }

    #[test]
    fn area_names_match_the_python_tool() {
        assert_eq!(area_name("sea0Field01").as_deref(), Some("sea_s0_fld01"));
        assert_eq!(area_name("fst0Field03").as_deref(), Some("fst_f0_fld03"));
        assert_eq!(area_name("wil0Town01"), None, "towns aren't trusted");
        assert_eq!(area_name(""), None);
    }

    /// Needs the 1.23b install (`XIV_CLIENT`): spots walked or stood on in
    /// the client land on a dungeon floor once the offset is applied.
    #[test]
    #[ignore]
    fn dungeon_floors_match_walked_spots() {
        let spots = [
            ("sea0Dungeon01", -1694.5, -19.0, -1534.0), // Mistbeard Cove gate
            ("sea0Dungeon03", 1343.5, -54.38, -870.84), // Cassiopeia gate
            ("sea0Dungeon03", 1326.7, -79.4, -780.6),   // stood on, 11421
            ("fst0Dungeon01", -1043.0, -11.8, -2365.0), // Mun-Tuy entrance 1
        ];
        for (zone, x, y, z) in spots {
            let mut f = floors(zone, x, z);
            for _ in 0..600 {
                if !loading(zone) {
                    f = floors(zone, x, z);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let Floors::Known(f) = f else {
                panic!("{zone}: no terrain")
            };
            let near = f.iter().map(|g| (g - y).abs()).fold(f32::MAX, f32::min);
            println!("{zone} ({x}, {z}): floors {f:?}, nearest {near:.2} from {y}");
            assert!(near < 1.5, "{zone} ({x}, {y}, {z}): floors {f:?}");
        }
    }

    #[test]
    fn leve_dungeons_answer_with_their_offset() {
        let (area, off) = area_of("sea0Dungeon03").unwrap();
        assert_eq!(area, "sea_s0_dun03");
        assert_eq!(off, [1184.0, -19.9, -767.0]);
        assert_eq!(area_of("sea0Field01").unwrap().1, [0.0; 3]);
        assert_eq!(area_of("wil0Town01"), None, "towns aren't trusted");
        assert_eq!(area_of("fst0Dungeon03"), None, "only the listed dungeons");
    }

    #[test]
    fn floors_of_one_triangle() {
        // A flat triangle at y = 5 over (0..8, 0..8).
        let a = Area {
            verts: vec![[0.0, 5.0, 0.0], [8.0, 5.0, 0.0], [0.0, 5.0, 8.0]],
            tris: vec![[0, 1, 2]],
            keys: vec![(0, 0)],
            starts: vec![0, 1],
            index: vec![0],
        };
        assert_eq!(a.floors(1.0, 1.0), vec![5.0]);
        assert!(a.floors(7.0, 7.0).is_empty(), "outside the triangle");
    }

    #[test]
    fn matrix_places_points() {
        let m = matrix([1.0, 2.0, 3.0], [0.0, 0.0, 0.0], [2.0, 2.0, 2.0]);
        assert_eq!(apply(&m, [1.0, 1.0, 1.0]), [3.0, 4.0, 5.0]);
        let id = matrix([0.0; 3], [0.0; 3], [1.0; 3]);
        assert_eq!(compose(&m, &id), m);
    }

    /// Every field area and the listed dungeons, from the 1.23b install.
    fn all_areas() -> (PathBuf, Vec<(String, Vec<u8>)>) {
        let dir = std::env::var_os("XIV_CLIENT").expect("XIV_CLIENT");
        let data = PathBuf::from(dir).join("data");
        let t = Terrain {
            data: data.clone(),
            layouts: OnceLock::new(),
            areas: Mutex::new(HashMap::new()),
        };
        let mut names: Vec<String> = t
            .layouts()
            .keys()
            .filter(|k| k.contains("_fld") || DUNGEONS.iter().any(|d| d.1 == k.as_str()))
            .cloned()
            .collect();
        names.sort();
        if let Ok(only) = std::env::var("TERRAIN_ONLY") {
            names.retain(|n| only.split(',').any(|o| o == n));
        }
        let layouts = names
            .into_iter()
            .map(|n| {
                let bytes = std::fs::read(&t.layouts()[&n]).unwrap();
                (n, bytes)
            })
            .collect();
        (data, layouts)
    }

    /// Points to ask in and around every cell the old storage had: an 8 x 8
    /// grid inside each cell and its edges and corners.
    fn probe_points(old: &before::OldArea) -> Vec<(f32, f32)> {
        let mut pts = Vec::new();
        let mut keys: Vec<_> = old.cells.keys().copied().collect();
        keys.sort_unstable();
        for (cx, cz) in keys {
            let (x0, z0) = (cx as f32 * CELL, cz as f32 * CELL);
            for i in 0..8 {
                for k in 0..8 {
                    pts.push((x0 + i as f32 + 0.37, z0 + k as f32 + 0.61));
                }
            }
            pts.push((x0, z0));
            pts.push((x0 + CELL * 0.5, z0));
            pts.push((x0, z0 + CELL * 0.5));
            pts.push((x0 + CELL - 0.001, z0 + CELL - 0.001));
        }
        pts
    }

    /// Needs the 1.23b install: the compact storage answers exactly what the
    /// old one did, bit for bit, over every field area and the listed
    /// dungeons (`XIV_CLIENT=... cargo test --release -p map-server --lib
    /// terrain::tests::compact_matches_before -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn compact_matches_before() {
        let (data, layouts) = all_areas();
        let mut total = 0usize;
        for (name, bytes) in layouts {
            let old = before::OldArea::load(&data, &bytes).expect("old load");
            let new = Area::load(&data, &bytes).expect("new load");
            let mut keys: Vec<_> = old.cells.keys().copied().collect();
            keys.sort_unstable();
            assert_eq!(keys, new.keys, "{name}: cells differ");
            let pts = probe_points(&old);
            let mut hits = 0usize;
            for &(x, z) in &pts {
                let (a, b) = (old.floors(x, z), new.floors(x, z));
                let (a, b): (Vec<u32>, Vec<u32>) = (
                    a.iter().map(|y| y.to_bits()).collect(),
                    b.iter().map(|y| y.to_bits()).collect(),
                );
                assert_eq!(a, b, "{name} ({x}, {z})");
                hits += usize::from(!a.is_empty());
            }
            println!(
                "{name}: {} points, {hits} on a floor, 0 differences",
                pts.len()
            );
            total += pts.len();
        }
        println!("all areas: {total} points, 0 differences");
    }

    /// Needs the 1.23b install: load time, bytes held, RSS and lookup time
    /// per area, old storage and compact (`XIV_CLIENT=... cargo test
    /// --release -p map-server --lib terrain::tests::field_load_cost --
    /// --ignored --nocapture --test-threads 1`; `KEEP=old` or `KEEP=new`
    /// keeps every area loaded to show the total; `KEEP=new-only` loads only
    /// the compact storage, with a size breakdown).
    #[test]
    #[ignore]
    fn field_load_cost() {
        let (data, layouts) = all_areas();
        // Resident size (MB) of this process, from `ps`.
        let rss = || {
            let out = std::process::Command::new("ps")
                .args(["-o", "rss=", "-p", &std::process::id().to_string()])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u64>()
                .unwrap_or(0)
                / 1024
        };
        let keep = std::env::var("KEEP").unwrap_or_default();
        if keep == "new-only" {
            // Only the compact storage, all kept: what a server holding
            // every area would be at, without the old storage's freed memory.
            let r0 = rss();
            let mut held = 0usize;
            let mut areas = Vec::new();
            for (name, bytes) in &layouts {
                let a = Area::load(&data, bytes).unwrap();
                let (v, t, i, c) = a.counts();
                println!(
                    "{name}: {v} verts ({} MB), {t} tris ({} MB), {i} cell entries ({} MB), {c} cells",
                    v * 12 / 1_000_000,
                    t * 12 / 1_000_000,
                    i * 4 / 1_000_000
                );
                held += a.heap_bytes();
                areas.push(a);
            }
            println!(
                "all areas (new only): held {} MB; RSS {r0} -> {} MB",
                held / 1_000_000,
                rss()
            );
            return;
        }
        let (mut kept_old, mut kept_new) = (Vec::new(), Vec::new());
        let (mut held_old, mut held_new) = (0usize, 0usize);
        for (name, bytes) in &layouts {
            let r0 = rss();
            let t = std::time::Instant::now();
            let old = before::OldArea::load(&data, bytes).unwrap();
            let load_old = t.elapsed().as_millis();
            let r1 = rss();
            let t = std::time::Instant::now();
            let new = Area::load(&data, bytes).unwrap();
            let load_new = t.elapsed().as_millis();
            let r2 = rss();
            let pts = probe_points(&old);
            let t = std::time::Instant::now();
            let n_old: usize = pts.iter().map(|&(x, z)| old.floors(x, z).len()).sum();
            let look_old = t.elapsed().as_nanos() / pts.len().max(1) as u128;
            let t = std::time::Instant::now();
            let n_new: usize = pts.iter().map(|&(x, z)| new.floors(x, z).len()).sum();
            let look_new = t.elapsed().as_nanos() / pts.len().max(1) as u128;
            assert_eq!(n_old, n_new);
            let (b_old, b_new) = (old.heap_bytes(), new.heap_bytes());
            held_old += b_old;
            held_new += b_new;
            println!(
                "{name}: load {load_old} -> {load_new} ms; held {} -> {} MB; RSS +{} / +{} MB; lookup {look_old} -> {look_new} ns",
                b_old / 1_000_000,
                b_new / 1_000_000,
                r1.saturating_sub(r0),
                r2.saturating_sub(r1),
            );
            match keep.as_str() {
                "old" => kept_old.push(old),
                "new" => kept_new.push(new),
                _ => {}
            }
        }
        println!(
            "all areas: held {} -> {} MB; RSS now {} MB (KEEP={keep})",
            held_old / 1_000_000,
            held_new / 1_000_000,
            rss()
        );
    }

    /// Needs the 1.23b install: `XIV_CLIENT=... cargo test terrain -- --ignored`.
    /// Heights from `tools/terrain/xivterrain.py` for the same points.
    #[test]
    #[ignore]
    fn matches_the_python_tool_in_lower_la_noscea() {
        let dir = std::env::var_os("XIV_CLIENT").expect("XIV_CLIENT");
        let data = PathBuf::from(dir).join("data");
        let t = Terrain {
            data: data.clone(),
            layouts: OnceLock::new(),
            areas: Mutex::new(HashMap::new()),
        };
        let path = t.layouts().get("sea_s0_fld01").expect("layout").clone();
        let area = Area::load(&data, &std::fs::read(path).unwrap()).expect("area");
        for (x, z, want) in [
            (151.635, 59.928, vec![45.399]),
            (100.0, 100.0, vec![43.115]),
            (-50.5, 210.25, vec![0.0]),
            (15.51, 84.32, vec![43.045]),
            (200.0, -300.0, vec![]),
            (0.0, 0.0, vec![46.5]),
        ] {
            let got = area.floors(x, z);
            assert_eq!(got.len(), want.len(), "({x}, {z}): {got:?} vs {want:?}");
            for (g, w) in got.iter().zip(&want) {
                assert!((g - w).abs() < 0.01, "({x}, {z}): {got:?} vs {want:?}");
            }
        }
    }
}
