//! Where a battle leve's center and targets stand (#836, #840).
//!
//! The rules:
//! - Nothing a player fights at stands within an open-world monster's
//!   detection range ([`HOSTILE_CLEARANCE`]) of a spawn point of an
//!   aggressive open-world monster. Open-world monsters are left alone,
//!   because other players may be using them. The leve keeps away from them.
//! - Targets stand apart, center to center, so a soloist can pull them
//!   one at a time: [`SIGHT_SPACING`] for aggressive ones, which see a
//!   player they face from the detection range, and [`TARGET_SPACING`] for
//!   the rest, which only come at the leve's 12-yalm notice range. When
//!   there isn't room for all of them, the spacing is the widest (in
//!   [`SPACING_STEP`]s) that fits them all.
//! - Spots stay at least the camp distance from the camp.
//! - Where no spawn point qualifies, a spot is moved off the nearest one
//!   onto walkable ground (a floor within [`MAX_GROUND_STEP`] of it).
//!
//! The functions take `floors_at(x, z)`: the floor heights there (empty
//! for no floor), or `None` when the terrain is unknown, in which case the
//! spot keeps its height.

use std::f32::consts::TAU;

type P = (f32, f32, f32);

/// An open-world monster notices a player this far away (yalms, flat):
/// its detection range, [`crate::battle::controller::MAX_DETECT_DISTANCE`].
pub const HOSTILE_CLEARANCE: f32 = crate::battle::controller::MAX_DETECT_DISTANCE;
/// Leve targets that aren't aggressive stand this far apart (yalms, center
/// to center): a melee player on one is outside the 12-yalm notice range
/// of the next.
pub const TARGET_SPACING: f32 = 15.0;
/// Aggressive leve targets stand this far apart: past the detection range
/// they see a player they face from (#840).
pub const SIGHT_SPACING: f32 = HOSTILE_CLEARANCE + 1.0;
/// When not every target fits at the spacing asked for, narrower ones are
/// tried this much apart, down to 0 (targets share spots).
pub const SPACING_STEP: f32 = 0.5;
/// How far a spot may step up or down from where it was moved off.
pub const MAX_GROUND_STEP: f32 = 6.0;
/// Searching for a clear spot: rings this far apart, out to this far,
/// with this many points on each.
const SEARCH_STEP: f32 = 4.0;
const SEARCH_MAX: f32 = 60.0;
const SEARCH_ANGLES: usize = 16;
/// Extra candidate spots for targets: rings at these distances from the
/// center, with this many points on each.
const TARGET_RINGS: [f32; 7] = [8.0, 15.0, 22.0, 29.0, 36.0, 43.0, 50.0];
const TARGET_RING_ANGLES: usize = 24;

fn flat(a: P, b: P) -> f32 {
    ((a.0 - b.0).powi(2) + (a.2 - b.2).powi(2)).sqrt()
}

/// No aggressive open-world spawn point is within [`HOSTILE_CLEARANCE`].
pub fn clear(p: P, hostile: &[P]) -> bool {
    hostile.iter().all(|h| flat(p, *h) >= HOSTILE_CLEARANCE)
}

/// The walkable ground at (`x`, `z`) nearest height `y`: the floor within
/// [`MAX_GROUND_STEP`] of it, `y` itself when the terrain is unknown, and
/// `None` when there is no floor or every floor is too far up or down.
fn ground(
    x: f32,
    z: f32,
    y: f32,
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> Option<f32> {
    match floors_at(x, z) {
        None => Some(y),
        Some(floors) => floors
            .into_iter()
            .min_by(|a, b| (a - y).abs().total_cmp(&(b - y).abs()))
            .filter(|g| (g - y).abs() <= MAX_GROUND_STEP),
    }
}

/// How far the ground may rise or drop between neighboring cells of the
/// walk grid (yalms per [`WALK_STEP`]): about a 50-degree slope.
pub const WALK_RISE: f32 = 2.5;
/// The walk grid's cell size (yalms).
const WALK_STEP: f32 = 2.0;
/// The walk grid reaches this far from where it starts (yalms): around a
/// leve center, and around the camp when picking the center.
const WALK_RANGE: f32 = 64.0;
pub const CAMP_WALK_RANGE: f32 = 200.0;
/// A player uses a camp's aetheryte from anywhere this close to it, in
/// yalms across and up or down: the Treespeak gate stands on a small ledge
/// of a slope 5 yalms above the path, and is used from the path (#847).
pub const CAMP_STAND: f32 = 6.0;

/// The ground a player reaches on foot from a start: a flood fill over a
/// [`WALK_STEP`] grid, stepping to a neighbor whose floor nearest the
/// current height is within [`WALK_RISE`]. Empty (`known` false) when the
/// terrain is unknown at the start, and then everything counts as reached.
pub struct Reach {
    origin: (f32, f32),
    known: bool,
    cells: std::collections::HashMap<(i32, i32), f32>,
}

impl Reach {
    pub fn from(start: P, floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>) -> Self {
        Self::within(start, WALK_RANGE, floors_at)
    }

    pub fn within(start: P, range: f32, floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>) -> Self {
        Self::flood(start, range, 0.0, floors_at)
    }

    /// The ground a player reaches on foot from a camp: as [`Reach::within`],
    /// starting from every floor within [`CAMP_STAND`] of the aetheryte
    /// (where a player stands to use it), not only the one under it.
    pub fn from_camp(
        camp: P,
        range: f32,
        floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
    ) -> Self {
        Self::flood(camp, range, CAMP_STAND, floors_at)
    }

    fn flood(
        start: P,
        range: f32,
        stand: f32,
        floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
    ) -> Self {
        let mut reach = Reach {
            origin: (start.0, start.2),
            known: floors_at(start.0, start.2).is_some(),
            cells: Default::default(),
        };
        if !reach.known {
            return reach;
        }
        // start on the floor under the start (an aetheryte stands on a
        // platform, a spawn point a little off the ground)
        let y0 = floors_at(start.0, start.2)
            .unwrap_or_default()
            .into_iter()
            .min_by(|a, b| (a - start.1).abs().total_cmp(&(b - start.1).abs()))
            .unwrap_or(start.1);
        let max = (range / WALK_STEP) as i32;
        let mut queue = std::collections::VecDeque::from([((0, 0), y0)]);
        reach.cells.insert((0, 0), y0);
        // and every floor around it a player stands on to use it
        let n = (stand / WALK_STEP).ceil() as i32;
        for i in -n..=n {
            for j in -n..=n {
                let c = (i, j);
                let (x, z) = reach.at(c);
                if c == (0, 0) || (x - start.0).hypot(z - start.2) > stand {
                    continue;
                }
                if let Some(g) = floors_at(x, z)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|g| (g - y0).abs() <= stand)
                    .min_by(|a, b| (a - y0).abs().total_cmp(&(b - y0).abs()))
                {
                    reach.cells.insert(c, g);
                    queue.push_back((c, g));
                }
            }
        }
        while let Some(((i, j), y)) = queue.pop_front() {
            for (di, dj) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let c: (i32, i32) = (i + di, j + dj);
                if c.0.abs() > max || c.1.abs() > max || reach.cells.contains_key(&c) {
                    continue;
                }
                let (x, z) = reach.at(c);
                let Some(floors) = floors_at(x, z) else {
                    continue;
                };
                if let Some(g) = floors
                    .into_iter()
                    .min_by(|a, b| (a - y).abs().total_cmp(&(b - y).abs()))
                    .filter(|g| (g - y).abs() <= WALK_RISE)
                {
                    reach.cells.insert(c, g);
                    queue.push_back((c, g));
                }
            }
        }
        reach
    }

    fn at(&self, (i, j): (i32, i32)) -> (f32, f32) {
        (
            self.origin.0 + i as f32 * WALK_STEP,
            self.origin.1 + j as f32 * WALK_STEP,
        )
    }

    /// Every point the flood reached, with its floor height; nothing when
    /// the terrain is unknown.
    pub fn ground(&self) -> impl Iterator<Item = P> + '_ {
        self.cells.iter().map(|(&c, &y)| {
            let (x, z) = self.at(c);
            (x, y, z)
        })
    }

    /// How many reached points stand within `r` of `p` (flat), on its
    /// floor (within [`WALK_RISE`] of its height).
    pub fn around(&self, p: P, r: f32) -> usize {
        let (ci, cj) = (
            ((p.0 - self.origin.0) / WALK_STEP).round() as i32,
            ((p.2 - self.origin.1) / WALK_STEP).round() as i32,
        );
        let n = (r / WALK_STEP).ceil() as i32;
        let mut count = 0;
        for i in ci - n..=ci + n {
            for j in cj - n..=cj + n {
                if let Some(&y) = self.cells.get(&(i, j)) {
                    let (x, z) = self.at((i, j));
                    if (x - p.0).hypot(z - p.2) <= r && (y - p.1).abs() <= WALK_RISE {
                        count += 1;
                    }
                }
            }
        }
        count
    }

    /// Whether a player reaches `p` on foot: a reached cell next to it
    /// whose ground is within [`WALK_RISE`] of `p`'s height. True when the
    /// terrain is unknown.
    pub fn reaches(&self, p: P) -> bool {
        if !self.known {
            return true;
        }
        let (fi, fj) = (
            (p.0 - self.origin.0) / WALK_STEP,
            (p.2 - self.origin.1) / WALK_STEP,
        );
        [
            (fi.floor(), fj.floor()),
            (fi.ceil(), fj.floor()),
            (fi.floor(), fj.ceil()),
            (fi.ceil(), fj.ceil()),
        ]
        .iter()
        .any(|&(i, j)| {
            self.cells
                .get(&(i as i32, j as i32))
                .is_some_and(|g| (g - p.1).abs() <= WALK_RISE)
        })
    }
}

/// The nearest walkable spot to `from` that is clear of `hostile` and at
/// least `min_camp` from the camp: `from` itself when it is. `None` when
/// nothing within [`SEARCH_MAX`] is.
pub fn clear_spot_near(
    from: P,
    camp: P,
    min_camp: f32,
    hostile: &[P],
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> Option<P> {
    if clear(from, hostile) && flat(from, camp) >= min_camp {
        return Some(from);
    }
    let reach = Reach::from(from, floors_at);
    let rings = (SEARCH_MAX / SEARCH_STEP) as usize;
    for k in 1..=rings {
        let r = k as f32 * SEARCH_STEP;
        for a in 0..SEARCH_ANGLES {
            let angle = a as f32 * TAU / SEARCH_ANGLES as f32;
            let (x, z) = (from.0 + r * angle.sin(), from.2 + r * angle.cos());
            let q = (x, from.1, z);
            if flat(q, camp) < min_camp || !clear(q, hostile) {
                continue;
            }
            if let Some(y) = ground(x, z, from.1, floors_at)
                && reach.reaches((x, y, z))
            {
                return Some((x, y, z));
            }
        }
    }
    None
}

/// How a leve center was found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CenterFrom {
    /// A spawn point clear of aggressive open-world monsters.
    SpawnPoint,
    /// Moved off the nearest spawn point onto clear ground.
    Moved,
    /// Nothing clear nearby: the nearest spawn point, as before.
    Blocked,
}

/// How far above or below the camp a center may be and still count as on
/// the camp's level (yalms): a cave below or a ledge above can look close
/// on the map and be a long way round on foot.
pub const CAMP_LEVEL: f32 = 10.0;

/// The leve center, the first of:
/// 1. the spawn point nearest the camp that is at least `min_camp` from
///    it, clear of `hostile`, reached on foot from the camp and on the
///    camp's level ([`CAMP_LEVEL`]);
/// 2. a clear spot moved off the nearest such point that isn't clear;
/// 3. the same two off the camp's level;
/// 4. the nearest spawn point, as before (`Blocked`).
pub fn pick_center(
    points: &[P],
    camp: P,
    min_camp: f32,
    hostile: &[P],
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> (P, CenterFrom) {
    let by_camp = |a: &P, b: &P| flat(*a, camp).total_cmp(&flat(*b, camp));
    let from_camp = Reach::from_camp(camp, CAMP_WALK_RANGE, floors_at);
    let all_off: Vec<P> = points
        .iter()
        .copied()
        .filter(|p| flat(*p, camp) >= min_camp)
        .collect();
    // (the flood's grid is square: it reaches farther on the diagonals)
    let walked: Vec<P> = all_off
        .iter()
        .copied()
        .filter(|p| flat(*p, camp) <= CAMP_WALK_RANGE && from_camp.reaches(*p))
        .collect();
    let level: Vec<P> = walked
        .iter()
        .copied()
        .filter(|p| (p.1 - camp.1).abs() <= CAMP_LEVEL)
        .collect();
    for set in [&level, &walked] {
        if let Some(p) = set
            .iter()
            .copied()
            .filter(|p| clear(*p, hostile))
            .min_by(by_camp)
        {
            return (p, CenterFrom::SpawnPoint);
        }
        if let Some(base) = set.iter().copied().min_by(by_camp)
            && let Some(p) = clear_spot_near(base, camp, min_camp, hostile, floors_at)
        {
            return (p, CenterFrom::Moved);
        }
    }
    // no spawn point a player walks to: clear ground they do, about as
    // far out as a camp's nearest spawn points, on the camp's level (#850)
    if let Some(p) = open_ground(&from_camp, camp, min_camp, hostile) {
        return (p, CenterFrom::Moved);
    }
    let base =
        all_off
            .iter()
            .copied()
            .min_by(by_camp)
            .unwrap_or((camp.0 + min_camp, camp.1, camp.2));
    match clear_spot_near(base, camp, min_camp, hostile, floors_at) {
        Some(p) => (p, CenterFrom::Moved),
        None => (base, CenterFrom::Blocked),
    }
}

/// A leve center on ground walked to from a camp with no spawn point near:
/// how far out it goes from the camp (yalms, flat), past `min_camp`.
pub const OPEN_GROUND_OUT: f32 = 15.0;

/// Ground `from_camp` reaches, clear of `hostile`, about
/// [`OPEN_GROUND_OUT`] past `min_camp` from the camp: on the camp's level
/// ([`CAMP_LEVEL`]) if there is any, with the most walked ground around it
/// (room for the targets), ties to the nearer.
fn open_ground(from_camp: &Reach, camp: P, min_camp: f32, hostile: &[P]) -> Option<P> {
    let want = min_camp + OPEN_GROUND_OUT;
    let near: Vec<P> = from_camp
        .ground()
        .filter(|p| (flat(*p, camp) - want).abs() <= OPEN_GROUND_OUT && clear(*p, hostile))
        .collect();
    let room = |p: &P| from_camp.around(*p, 15.0);
    let level: Vec<P> = near
        .iter()
        .copied()
        .filter(|p| (p.1 - camp.1).abs() <= CAMP_LEVEL)
        .collect();
    let set = if level.is_empty() { near } else { level };
    set.into_iter()
        .map(|p| (room(&p), -(flat(p, camp) - want).abs(), p))
        .max_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|(_, _, p)| p)
}

/// Where `count` targets stand around `center`, and the spacing they got.
#[derive(Debug, Clone, PartialEq)]
pub struct Spots {
    pub spots: Vec<P>,
    pub spacing: f32,
}

/// Spots for `count` targets around `center`: the center, the spawn points
/// within `max_range` of it and rings of ground a player walks to from it,
/// keeping the ones clear of `hostile` and at least `min_camp` from the
/// camp. The widest spacing (from `widest` down, in [`SPACING_STEP`]s) at
/// which `count` of them stand that far apart, nearest the center first.
#[allow(clippy::too_many_arguments)]
pub fn target_spots(
    center: P,
    points: &[P],
    camp: P,
    min_camp: f32,
    max_range: f32,
    hostile: &[P],
    count: usize,
    widest: f32,
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> Spots {
    let pool = spot_pool(
        center, points, camp, min_camp, max_range, hostile, floors_at,
    );
    widest_fit(&pool, count.max(1), widest)
}

/// How many targets fit around `center` at `spacing` (at least 1), on the
/// spots [`target_spots`] picks from.
#[allow(clippy::too_many_arguments)]
pub fn fit_at(
    center: P,
    points: &[P],
    camp: P,
    min_camp: f32,
    max_range: f32,
    hostile: &[P],
    spacing: f32,
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> usize {
    let pool = spot_pool(
        center, points, camp, min_camp, max_range, hostile, floors_at,
    );
    spaced(&pool, &distances(&pool), spacing).len().max(1)
}

/// The spots targets may stand on, nearest `center` first.
fn spot_pool(
    center: P,
    points: &[P],
    camp: P,
    min_camp: f32,
    max_range: f32,
    hostile: &[P],
    floors_at: &impl Fn(f32, f32) -> Option<Vec<f32>>,
) -> Vec<P> {
    let reach = Reach::from(center, floors_at);
    let mut candidates = vec![center];
    candidates.extend(
        points
            .iter()
            .copied()
            .filter(|p| flat(*p, center) <= max_range),
    );
    for (i, &r) in TARGET_RINGS.iter().enumerate() {
        for a in 0..TARGET_RING_ANGLES {
            // each ring turned a little, so the rings' points don't line up
            let angle = (a as f32 + i as f32 * 0.5) * TAU / TARGET_RING_ANGLES as f32;
            let (x, z) = (center.0 + r * angle.sin(), center.2 + r * angle.cos());
            // on ground a player walks to from the center
            if let Some(y) = ground(x, z, center.1, floors_at)
                && reach.reaches((x, y, z))
            {
                candidates.push((x, y, z));
            }
        }
    }
    let off_camp: Vec<P> = candidates
        .iter()
        .copied()
        .filter(|p| flat(*p, camp) >= min_camp)
        .collect();
    let ok: Vec<P> = off_camp
        .iter()
        .copied()
        .filter(|p| clear(*p, hostile))
        .collect();
    // nothing clear of the aggressive monsters: still spaced, on the
    // ground there is, rather than all on one spot
    let mut pool = if !ok.is_empty() {
        ok
    } else if !off_camp.is_empty() {
        off_camp
    } else {
        vec![center]
    };
    pool.sort_by(|a, b| flat(*a, center).total_cmp(&flat(*b, center)));
    pool
}

fn distances(pool: &[P]) -> Vec<Vec<f32>> {
    pool.iter()
        .map(|a| pool.iter().map(|b| flat(*a, *b)).collect())
        .collect()
}

/// The widest spacing from `widest` down at which `count` spots of `pool`
/// (nearest the center first) stand apart; at 0 they share spots.
fn widest_fit(pool: &[P], count: usize, widest: f32) -> Spots {
    let d = distances(pool);
    let mut best = Spots {
        spots: vec![pool[0]],
        spacing: 0.0,
    };
    let steps = (widest / SPACING_STEP).round() as i32;
    for k in (0..=steps).rev() {
        let spacing = if k == steps {
            widest
        } else {
            k as f32 * SPACING_STEP
        };
        let mut picked = spaced(pool, &d, spacing);
        if picked.len() >= count {
            picked.truncate(count);
            return Spots {
                spots: picked,
                spacing,
            };
        }
        if picked.len() > best.spots.len() {
            best = Spots {
                spots: picked,
                spacing,
            };
        }
    }
    best
}

/// As many spots of `pool` as stand `spacing` apart, in the pool's order
/// (nearest the center first): the larger of two picks, nearest the
/// center first (compact) and fewest crowded neighbors first (fits more
/// where spots are tight).
fn spaced(pool: &[P], d: &[Vec<f32>], spacing: f32) -> Vec<P> {
    let n = pool.len();
    let near = |i: usize, j: usize| i != j && d[i][j] < spacing;
    // nearest the center first (the pool is in that order)
    let mut first: Vec<usize> = Vec::new();
    for i in 0..n {
        if first.iter().all(|&j| !near(i, j)) {
            first.push(i);
        }
    }
    // fewest neighbors first, ties to the nearer one
    let mut alive = vec![true; n];
    let mut degree: Vec<usize> = (0..n)
        .map(|i| (0..n).filter(|&j| near(i, j)).count())
        .collect();
    let mut fewest: Vec<usize> = Vec::new();
    while let Some(i) = (0..n).filter(|&i| alive[i]).min_by_key(|&i| (degree[i], i)) {
        fewest.push(i);
        alive[i] = false;
        for j in 0..n {
            if alive[j] && near(i, j) {
                alive[j] = false;
                for k in 0..n {
                    if alive[k] && near(j, k) {
                        degree[k] -= 1;
                    }
                }
            }
        }
    }
    let mut pick = if fewest.len() > first.len() {
        fewest
    } else {
        first
    };
    pick.sort_unstable();
    pick.into_iter().map(|i| pool[i]).collect()
}

/// The `k`th hold monster's spot on a ring of `radius` around `center`:
/// the first point from its usual angle on that is clear of `hostile`,
/// else the usual one.
pub fn ring_spot(center: P, radius: f32, k: usize, hostile: &[P]) -> P {
    let base = k as f32 * 2.4;
    let at = |angle: f32| {
        (
            center.0 + radius * angle.sin(),
            center.1,
            center.2 + radius * angle.cos(),
        )
    };
    (0..SEARCH_ANGLES)
        .map(|j| at(base + j as f32 * TAU / SEARCH_ANGLES as f32))
        .find(|p| clear(*p, hostile))
        .unwrap_or_else(|| at(base))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_camp_on_a_ledge_reaches_the_path_below() {
        // the aetheryte on a 2-yalm-wide ledge at y 40, the path at y 35
        // around it: a 5-yalm drop the flood won't step down
        let floors = |x: f32, z: f32| {
            Some(vec![if x.abs() <= 1.0 && z.abs() <= 1.0 {
                40.0
            } else {
                35.0
            }])
        };
        let camp = (0.0, 40.0, 0.0);
        let path = (30.0, 35.0, 0.0);
        assert!(!Reach::within(camp, 64.0, &floors).reaches(path));
        assert!(Reach::from_camp(camp, 64.0, &floors).reaches(path));
    }

    fn flat_ground(_: f32, _: f32) -> Option<Vec<f32>> {
        Some(vec![10.0])
    }
    fn no_terrain(_: f32, _: f32) -> Option<Vec<f32>> {
        None
    }

    const CAMP: P = (0.0, 10.0, 0.0);

    #[test]
    fn targets_stand_fifteen_apart() {
        let points: Vec<P> = (0..10).map(|i| (40.0 + i as f32, 10.0, 0.0)).collect();
        let s = target_spots(
            points[0],
            &points,
            CAMP,
            30.0,
            50.0,
            &[],
            6,
            TARGET_SPACING,
            &flat_ground,
        );
        assert_eq!(s.spots.len(), 6);
        assert_eq!(s.spacing, TARGET_SPACING);
        for (i, a) in s.spots.iter().enumerate() {
            for b in &s.spots[i + 1..] {
                assert!(flat(*a, *b) >= TARGET_SPACING, "{a:?} {b:?}");
            }
            assert!(flat(*a, CAMP) >= 30.0, "{a:?} near the camp");
        }
    }

    #[test]
    fn aggressive_targets_stand_past_sight_range() {
        let points: Vec<P> = (0..10).map(|i| (40.0 + i as f32, 10.0, 0.0)).collect();
        let s = target_spots(
            points[0],
            &points,
            CAMP,
            30.0,
            50.0,
            &[],
            6,
            SIGHT_SPACING,
            &flat_ground,
        );
        assert_eq!(s.spots.len(), 6);
        assert_eq!(s.spacing, SIGHT_SPACING);
        const { assert!(SIGHT_SPACING > HOSTILE_CLEARANCE) };
        for (i, a) in s.spots.iter().enumerate() {
            for b in &s.spots[i + 1..] {
                assert!(flat(*a, *b) >= SIGHT_SPACING, "{a:?} {b:?}");
            }
        }
        // ones that aren't aggressive never get the wider spacing
        let s = target_spots(
            points[0],
            &points,
            CAMP,
            30.0,
            50.0,
            &[],
            6,
            TARGET_SPACING,
            &flat_ground,
        );
        assert_eq!(s.spacing, TARGET_SPACING);
    }

    #[test]
    fn ring_spots_need_a_walk_from_the_center() {
        // a cliff 20 yalms east of the center: ground beyond it 5 up, which
        // is within a spot's step but no walk gets there
        let cliff = |x: f32, _z: f32| Some(vec![if x > 70.0 { 15.0 } else { 10.0 }]);
        let center = (50.0, 10.0, 0.0);
        let s = target_spots(
            center,
            &[center],
            CAMP,
            30.0,
            50.0,
            &[],
            6,
            TARGET_SPACING,
            &cliff,
        );
        assert!(s.spots.iter().all(|p| p.0 <= 70.0), "{:?}", s.spots);
        assert!(!Reach::from(center, &cliff).reaches((90.0, 15.0, 0.0)));
        // a gentle slope is fine, and so is a way round a rock
        let slope = |x: f32, _z: f32| Some(vec![10.0 + (x - 50.0) * 0.3]);
        assert!(Reach::from(center, &slope).reaches((80.0, 19.0, 0.0)));
        let rock = |x: f32, z: f32| {
            Some(vec![if (x - 60.0).abs() < 3.0 && z.abs() < 5.0 {
                20.0
            } else {
                10.0
            }])
        };
        assert!(Reach::from(center, &rock).reaches((70.0, 10.0, 0.0)));
    }

    #[test]
    fn center_is_one_a_player_walks_to_from_the_camp() {
        // 11425: the nearest spawn point is in a cave 25 below the camp,
        // with no way down nearby; the next one is on the camp's level
        let cave = (0.0, -15.0, 35.0);
        let level = (45.0, 10.0, 0.0);
        let floors = |x: f32, z: f32| {
            if z > 25.0 {
                Some(vec![-15.0])
            } else if x.abs() < 100.0 {
                Some(vec![10.0])
            } else {
                Some(vec![])
            }
        };
        let (c, from) = pick_center(&[cave, level], CAMP, 30.0, &[], &floors);
        assert_eq!((c, from), (level, CenterFrom::SpawnPoint));
        // a way down into the cave doesn't make it a center while there is
        // ground on the camp's level: 11425's Orobon spot is moved off
        let ramp = |_x: f32, z: f32| {
            if z > 25.0 {
                Some(vec![-15.0, 10.0 - (z - 25.0).min(25.0)])
            } else {
                Some(vec![10.0])
            }
        };
        let orobon = (0.0, 10.0, 32.0);
        let (c, from) = pick_center(&[cave, orobon], CAMP, 30.0, &[orobon], &ramp);
        assert_eq!(from, CenterFrom::Moved, "{c:?}");
        assert!((c.1 - 10.0).abs() <= CAMP_LEVEL, "{c:?}");
        // nothing else walked to: ground on the camp's level, not the cave
        // with no way down (#850)
        let (c, from) = pick_center(&[cave], CAMP, 30.0, &[], &floors);
        assert_eq!(from, CenterFrom::Moved);
        assert_eq!(c.1, 10.0, "{c:?}");
    }

    #[test]
    fn targets_still_spread_when_nothing_is_clear() {
        let center = (60.0, 10.0, 0.0);
        let hostile: Vec<P> = (0..12)
            .map(|i| {
                let a = i as f32 * TAU / 12.0;
                (60.0 + 25.0 * a.sin(), 10.0, 25.0 * a.cos())
            })
            .chain([center])
            .collect();
        let s = target_spots(
            center,
            &[center],
            CAMP,
            30.0,
            50.0,
            &hostile,
            6,
            TARGET_SPACING,
            &flat_ground,
        );
        assert_eq!(s.spots.len(), 6);
        assert_eq!(s.spacing, TARGET_SPACING);
    }

    #[test]
    fn a_pair_on_one_spot_is_split() {
        // the 11425 stage-1 pair stood 1.4 yalms apart on one spawn point
        let points = vec![(1325.0, -54.9, -812.0)];
        let camp = (1343.5, -54.4, -870.8);
        let s = target_spots(
            points[0],
            &points,
            camp,
            30.0,
            50.0,
            &[],
            2,
            TARGET_SPACING,
            &no_terrain,
        );
        assert_eq!(s.spots.len(), 2);
        assert!(flat(s.spots[0], s.spots[1]) >= TARGET_SPACING);
    }

    #[test]
    fn spacing_narrows_only_when_it_must() {
        // ground only within 10 yalms of the center: 8 targets can't be 15 apart
        let tight = |x: f32, z: f32| {
            if (x - 50.0).hypot(z) <= 10.0 {
                Some(vec![10.0])
            } else {
                Some(vec![])
            }
        };
        let center = (50.0, 10.0, 0.0);
        let s = target_spots(
            center,
            &[center],
            CAMP,
            30.0,
            50.0,
            &[],
            8,
            SIGHT_SPACING,
            &tight,
        );
        assert!(s.spacing < TARGET_SPACING);
        assert!(s.spots.len() >= 2);
        for (i, a) in s.spots.iter().enumerate() {
            for b in &s.spots[i + 1..] {
                assert!(flat(*a, *b) >= s.spacing);
            }
        }
    }

    #[test]
    fn packing_takes_the_widest_spacing_that_fits() {
        // the center crowds both neighbors: nearest-first fits only it at 9,
        // the two outer spots stand 10 apart
        let pool = vec![(0.0, 0.0, 0.0), (5.0, 0.0, 0.0), (-5.0, 0.0, 0.0)];
        let s = widest_fit(&pool, 2, TARGET_SPACING);
        assert_eq!(s.spots.len(), 2);
        assert_eq!(s.spacing, 10.0);
        assert!(!s.spots.contains(&(0.0, 0.0, 0.0)));
        // all three only by sharing
        assert_eq!(widest_fit(&pool, 3, TARGET_SPACING).spacing, 5.0);
    }

    #[test]
    fn fit_at_counts_what_stands_apart() {
        let tight = |x: f32, z: f32| {
            if (x - 50.0).hypot(z) <= 10.0 {
                Some(vec![10.0])
            } else {
                Some(vec![])
            }
        };
        let center = (50.0, 10.0, 0.0);
        let n = fit_at(
            center,
            &[center],
            CAMP,
            30.0,
            50.0,
            &[],
            TARGET_SPACING,
            &tight,
        );
        assert!((1..=2).contains(&n), "{n}");
        assert!(
            fit_at(
                center,
                &[center],
                CAMP,
                30.0,
                50.0,
                &[],
                TARGET_SPACING,
                &flat_ground
            ) >= 8
        );
    }

    #[test]
    fn center_keeps_off_aggressive_spawns() {
        // the nearest spawn point is an aggressive monster's: the next one is used
        let points = vec![(35.0, 10.0, 0.0), (0.0, 10.0, 80.0)];
        let hostile = vec![(35.0, 10.0, 0.0)];
        let (c, from) = pick_center(&points, CAMP, 30.0, &hostile, &flat_ground);
        assert_eq!(from, CenterFrom::SpawnPoint);
        assert_eq!(c, (0.0, 10.0, 80.0));
    }

    #[test]
    fn a_camp_without_spawn_points_near_gets_open_ground() {
        // the only spawn point is 600 yalms off: the center goes on ground
        // walked to from the camp instead, clear of the aggressive monster
        let points = vec![(600.0, 10.0, 0.0)];
        let hostile = vec![(0.0, 10.0, 45.0)];
        let (c, from) = pick_center(&points, CAMP, 30.0, &hostile, &flat_ground);
        assert_eq!(from, CenterFrom::Moved);
        let d = flat(c, CAMP);
        assert!((30.0..=60.0).contains(&d), "{c:?} {d}");
        assert!(clear(c, &hostile));
        assert_eq!(c.1, 10.0);
        // unknown terrain: the old fallback
        let (c, _) = pick_center(&points, CAMP, 30.0, &[], &no_terrain);
        assert_eq!(c, (600.0, 10.0, 0.0));
    }

    #[test]
    fn center_moves_off_when_no_spawn_point_is_clear() {
        // the only spawn point is an aggressive monster's
        let points = vec![(40.0, 10.0, 0.0)];
        let hostile = vec![(40.0, 10.0, 0.0)];
        let (c, from) = pick_center(&points, CAMP, 30.0, &hostile, &flat_ground);
        assert_eq!(from, CenterFrom::Moved);
        assert!(clear(c, &hostile));
        assert!(flat(c, CAMP) >= 30.0);
        assert_eq!(c.1, 10.0, "stands on the ground");
    }

    #[test]
    fn a_moved_spot_needs_walkable_ground() {
        // a ridge north from the spot, everything else far below
        let ridge = |x: f32, z: f32| {
            if (x - 40.0).abs() < 2.0 && (-2.0..40.0).contains(&z) {
                Some(vec![12.0])
            } else {
                Some(vec![-40.0])
            }
        };
        let hostile = vec![(40.0, 10.0, 0.0)];
        let p = clear_spot_near((40.0, 10.0, 0.0), CAMP, 30.0, &hostile, &ridge).expect("a spot");
        assert!((p.0 - 40.0).abs() < 2.0 && p.2 >= 20.0, "{p:?}");
        assert_eq!(p.1, 12.0);
        // a ledge at the right height with no way up to it is no good
        let ledge = |x: f32, z: f32| {
            if (x - 40.0).abs() < 1.0 && (z - 24.0).abs() < 1.0 {
                Some(vec![12.0])
            } else {
                Some(vec![-40.0])
            }
        };
        assert_eq!(
            clear_spot_near((40.0, 10.0, 0.0), CAMP, 30.0, &hostile, &ledge),
            None
        );
        let none = clear_spot_near((40.0, 10.0, 0.0), CAMP, 30.0, &hostile, &|_, _| {
            Some(vec![])
        });
        assert_eq!(none, None);
    }

    #[test]
    fn center_stays_when_nothing_is_clear() {
        let points = vec![(40.0, 10.0, 0.0)];
        let (c, from) = pick_center(&points, CAMP, 30.0, &points, &|_, _| Some(vec![]));
        assert_eq!(from, CenterFrom::Blocked);
        assert_eq!(c, points[0]);
    }

    #[test]
    fn targets_keep_off_aggressive_spawns() {
        let center = (60.0, 10.0, 0.0);
        let hostile = vec![(75.0, 10.0, 0.0), (60.0, 10.0, 30.0)];
        let s = target_spots(
            center,
            &[],
            CAMP,
            30.0,
            50.0,
            &hostile,
            4,
            SIGHT_SPACING,
            &flat_ground,
        );
        assert_eq!(s.spots.len(), 4);
        for p in &s.spots {
            assert!(clear(*p, &hostile), "{p:?}");
        }
    }

    #[test]
    fn hold_ring_keeps_off_aggressive_spawns() {
        let center = (0.0, 0.0, 0.0);
        let hostile = vec![(0.0, 0.0, 26.0)];
        for k in 0..8 {
            let p = ring_spot(center, 8.0, k, &hostile);
            assert!((flat(p, center) - 8.0).abs() < 0.01);
            assert!(clear(p, &hostile), "{k}: {p:?}");
        }
    }
}
