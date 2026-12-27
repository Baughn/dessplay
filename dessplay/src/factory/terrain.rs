//! Reusable deterministic landscape feature generators for Isako's Workshop
//! and future Phase 4 destinations.
//!
//! Features are pure, composable stamps over [`World`]'s `ground` and `surface`
//! layers, constrained by [`FeatureBounds`] so they never overwrite placed
//! machines, belts, Living Space, or HUD regions:
//! - [`stamp_ground_biome`]: smooth edge-to-edge ground cover (`Dirt`, `Meadow`,
//!   `Pebble`, `Moss`, `Wildflower`).
//! - [`stamp_river`] / [`extend_river_to_bottom`]: meandering SE river (`Water`)
//!   with wide grassy/reedy banks.
//! - [`stamp_pond`]: calm oval fishing pond (`Pond { fish }`) ringed by `Reed`,
//!   `Meadow`, and `Wildflower`, placed clear of main factory lanes.
//! - [`stamp_shrubs_and_outcrops`]: clearable `Bush` shrubs and harvestable
//!   `Rock` outcrops.

use serde::{Deserialize, Serialize};

use crate::factory::world::{DEFAULT_BUILD_LOG_FOOTER_H, Pos, Rect, SurfaceTile, World};

/// Background ground texture beneath every outdoor workshop cell.
///
/// Always walkable and freely buildable-over (placing a machine, belt, or path
/// tramples decorative ground like `Wildflower` or `Reed` cleanly down to `Dirt`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum GroundTile {
    /// Bare workshop earth / trodden dirt (default for cleared sites & legacy saves).
    #[default]
    Dirt,
    /// Soft meadow grass turf.
    Meadow,
    /// Subtle gravelly earth / tiny pebbles.
    Pebble,
    /// Tiny wildflowers dotted in grass (trampled to `Dirt` when built over).
    Wildflower,
    /// Water's-edge reeds / rushes along rivers and ponds.
    Reed,
    /// Soft mossy ground near water and timber groves.
    Moss,
    /// Tilled dark soil for Isako's riverside flowerbed on the southwest bank.
    Flowerbed,
}

/// Spatial region and exclusion masks for stamping a reusable terrain feature.
#[derive(Clone, Debug)]
pub struct FeatureBounds {
    /// Outer inclusive bounding rectangle where the feature may stamp.
    pub area: Rect,
    /// Protected rectangles (Living Space, HUD, structures) the feature must not enter.
    pub keep_out: Vec<Rect>,
}

impl FeatureBounds {
    /// Whether `p` is inside `area` and clear of every `keep_out` rectangle.
    pub fn allows(&self, p: Pos) -> bool {
        self.area.contains(p) && !self.keep_out.iter().any(|r| r.contains(p))
    }

    /// Standard workshop outdoor bounds (below header, above footer, excluding
    /// Living Space and the bottom-right HUD).
    pub fn workshop(world: &World) -> Self {
        let (eff_w, eff_h) = world.active_bounds();
        let bottom = eff_h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H);
        let area = Rect::new(0, 1, eff_w, bottom.saturating_sub(1));
        let mut keep_out = vec![world.zones.living];
        if let Some(hud) = world.zones.hud {
            keep_out.push(hud);
        }
        Self { area, keep_out }
    }
}

/// Deterministic integer hash in `0..100` for terrain noise.
fn tile_hash(x: u16, y: u16, seed: u64) -> u64 {
    let mut h = seed
        ^ (u64::from(x).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        ^ (u64::from(y).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// Smooth 2D coarse value noise (`0..=100`) using bilinear interpolation over a
/// `6×4` cell lattice so ground patches feel organic rather than noisy confetti.
fn biome_noise(x: u16, y: u16, seed: u64) -> u32 {
    const SCALE_X: u16 = 6;
    const SCALE_Y: u16 = 4;
    let gx = x / SCALE_X;
    let gy = y / SCALE_Y;
    let fx = u32::from(x % SCALE_X);
    let fy = u32::from(y % SCALE_Y);
    let sx = u32::from(SCALE_X);
    let sy = u32::from(SCALE_Y);

    let v00 = (tile_hash(gx, gy, seed) % 101) as u32;
    let v10 = (tile_hash(gx + 1, gy, seed) % 101) as u32;
    let v01 = (tile_hash(gx, gy + 1, seed) % 101) as u32;
    let v11 = (tile_hash(gx + 1, gy + 1, seed) % 101) as u32;

    let top = v00 * (sx - fx) + v10 * fx;
    let bot = v01 * (sx - fx) + v11 * fx;
    (top * (sy - fy) + bot * fy) / (sx * sy)
}

/// Stamp edge-to-edge organic ground textures (`Meadow`, `Dirt`, `Pebble`, `Moss`,
/// `Wildflower`) onto every open outdoor cell inside `bounds` that is currently
/// plain `Dirt`, never disturbing existing water, ponds, machines, or paths.
pub fn stamp_ground_biome(world: &mut World, bounds: &FeatureBounds, seed: u64) {
    let grove = world.zones.grove;
    let power = world.zones.power_spine;
    let west = world.zones.west_frontier;

    for y in bounds.area.y..bounds.area.bottom() {
        for x in bounds.area.x..bounds.area.right() {
            let p = Pos::new(x, y);
            if !bounds.allows(p) {
                continue;
            }
            let Some(cell) = world.cell(p) else {
                continue;
            };
            // Never overwrite already-specialized ground (e.g. Reed/Meadow near water)
            // or tiles with built factory structures.
            if cell.ground != GroundTile::Dirt {
                continue;
            }
            if !matches!(
                cell.surface,
                SurfaceTile::Empty
                    | SurfaceTile::Grass
                    | SurfaceTile::Bush
                    | SurfaceTile::Rock { .. }
                    | SurfaceTile::Tree { .. }
            ) {
                continue;
            }

            let n = biome_noise(x, y, seed ^ 0x51a7);
            let fine = tile_hash(x, y, seed ^ 0x99ef) % 100;

            let ground = if grove.contains(p) || matches!(cell.surface, SurfaceTile::Grass) {
                if fine < 14 {
                    GroundTile::Moss
                } else if fine < 22 && !grove.contains(p) {
                    GroundTile::Wildflower
                } else {
                    GroundTile::Meadow
                }
            } else if west.contains(p) {
                // Rocky quarry edge along the chat border.
                if fine < 32 {
                    GroundTile::Pebble
                } else {
                    GroundTile::Dirt
                }
            } else if power.contains(p) {
                // Higher dry ground along the top power ridge.
                if n >= 58 {
                    GroundTile::Meadow
                } else if fine < 24 {
                    GroundTile::Pebble
                } else {
                    GroundTile::Dirt
                }
            } else if n >= 52 {
                // Rolling grassy clearings with occasional wildflowers.
                if fine < 10 {
                    GroundTile::Wildflower
                } else if fine < 18 {
                    GroundTile::Moss
                } else {
                    GroundTile::Meadow
                }
            } else if n >= 38 {
                if fine < 28 {
                    GroundTile::Moss
                } else if fine < 50 {
                    GroundTile::Pebble
                } else {
                    GroundTile::Dirt
                }
            } else if fine < 34 {
                GroundTile::Pebble
            } else {
                GroundTile::Dirt
            };

            if let Some(c) = world.cell_mut(p) {
                c.ground = ground;
            }
        }
    }
}

/// Stamp the gently meandering south-east river (`SurfaceTile::Water`) + grassy
/// meadow banks (`SurfaceTile::Grass`, `GroundTile::Meadow` / `Reed` / `Wildflower`).
pub fn stamp_river(world: &mut World, bounds: &FeatureBounds) {
    let eff_w = bounds.area.right();
    let bottom = bounds.area.bottom();
    if eff_w < 36 || bottom < 14 {
        return;
    }
    let bottom_y = bottom.saturating_sub(1);
    let span_y = if bottom >= 26 { 8u16 } else { 6u16 };
    let y_start = bottom_y.saturating_sub(span_y).max(bounds.area.y);
    let actual_span = bottom_y.saturating_sub(y_start).max(1);
    let max_end_x = world
        .zones
        .hud
        .map_or(eff_w.saturating_sub(5), |bl| bl.x.saturating_sub(4))
        .min(eff_w.saturating_sub(3));
    let end_x = ((u32::from(eff_w) * 38) / 100)
        .min(u32::from(max_end_x))
        .max(8) as u16;

    // Normalized south-east meander profile (`-\`, `\`, `|`, `\`, `--`, `\`, `\`).
    const PROFILE: [u16; 10] = [0, 14, 22, 26, 30, 44, 66, 80, 90, 100];
    let interp_pct = |i: u16, total: u16| -> u16 {
        let scaled = u32::from(i) * 9;
        let seg = (scaled / u32::from(total)) as usize;
        let rem = scaled % u32::from(total);
        let p0 = u32::from(PROFILE[seg.min(9)]);
        let p1 = u32::from(PROFILE[(seg + 1).min(9)]);
        (p0 + ((p1 - p0) * rem) / u32::from(total)) as u16
    };

    let mut water_cells: Vec<Pos> = Vec::new();
    let mut row_left: Vec<Option<u16>> = vec![None; usize::from(bottom.saturating_add(1))];
    for step in 0..=actual_span {
        let y = y_start.saturating_add(step);
        let x0 = ((u32::from(interp_pct(step, actual_span + 1)) * u32::from(end_x)) / 100) as u16;
        let mut x1 =
            ((u32::from(interp_pct(step + 1, actual_span + 1)) * u32::from(end_x)) / 100) as u16;
        // Keep every row at least 2 tiles wide (and overlapping prior row by >=1 tile
        // so workers can never squeeze diagonally through unbridged water!).
        if x1 < x0.saturating_add(1) {
            x1 = x0.saturating_add(1);
        }
        let x1 = x1.min(max_end_x);
        let x0 = x0.min(x1.saturating_sub(1));
        if let Some(slot) = row_left.get_mut(usize::from(y)) {
            *slot = Some(x0);
        }
        for x in x0..=x1 {
            let p = Pos::new(x, y);
            if !bounds.allows(p) {
                continue;
            }
            if let Some(c) = world.cell_mut(p)
                && matches!(
                    c.surface,
                    SurfaceTile::Empty | SurfaceTile::Grass | SurfaceTile::Bush
                )
            {
                c.surface = SurfaceTile::Water;
                c.ground = GroundTile::Dirt;
                water_cells.push(p);
            }
        }
    }

    // Generous 2–3 tile grassy meadow banks on BOTH sides of the meandering river,
    // plus the cozy inner south-west corner bank, with reeds right at the water's edge.
    let grass_y_lo = y_start.saturating_sub(3).max(bounds.area.y);
    let grass_x_hi = end_x.saturating_add(4).min(eff_w);
    for y in grass_y_lo..bottom {
        for x in 0..grass_x_hi {
            let p = Pos::new(x, y);
            if !bounds.allows(p)
                || !matches!(world.cell(p).map(|c| c.surface), Some(SurfaceTile::Empty))
            {
                continue;
            }
            let min_dist = water_cells
                .iter()
                .map(|w| p.x.abs_diff(w.x) + p.y.abs_diff(w.y))
                .min()
                .unwrap_or(u16::MAX);
            let near_river = water_cells
                .iter()
                .any(|w| p.x.abs_diff(w.x) <= 3 && p.y.abs_diff(w.y) <= 2);
            let in_inner_corner = y >= y_start.saturating_add(1)
                && row_left
                    .get(usize::from(y))
                    .copied()
                    .flatten()
                    .is_some_and(|lx| x < lx);
            if (near_river || in_inner_corner)
                && let Some(c) = world.cell_mut(p)
            {
                c.surface = SurfaceTile::Grass;
                let h = tile_hash(x, y, 0x217e) % 100;
                c.ground = if min_dist == 1 && h < 35 {
                    GroundTile::Reed
                } else if h < 12 {
                    GroundTile::Wildflower
                } else {
                    GroundTile::Meadow
                };
            }
        }
    }
}

/// Extend an existing river's lowest `Water`/`Bridge` row smoothly south-east
/// down to `eff_h - 1 - DEFAULT_BUILD_LOG_FOOTER_H`, bordering with `Grass`
/// and strictly preserving all placed entities.
pub fn extend_river_to_bottom(world: &mut World) {
    let (eff_w, eff_h) = world.active_bounds();
    let bottom = eff_h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H);
    if eff_w < 20 || bottom < 4 {
        return;
    }
    let bottom_y = bottom.saturating_sub(1);

    let mut max_y: Option<u16> = None;
    let mut bottom_xs: Vec<u16> = Vec::new();
    for y in 1..world.height {
        for x in 0..world.width {
            if matches!(
                world.cell(Pos::new(x, y)).map(|c| c.surface),
                Some(SurfaceTile::Water | SurfaceTile::Bridge { .. })
            ) {
                if max_y.is_none_or(|my| y > my) {
                    max_y = Some(y);
                    bottom_xs.clear();
                }
                if max_y == Some(y) {
                    bottom_xs.push(x);
                }
            }
        }
    }
    let Some(start_y) = max_y else {
        return;
    };
    if start_y >= bottom_y || bottom_xs.is_empty() {
        return;
    }
    let mut cur_x = bottom_xs.iter().copied().min().unwrap_or(0);
    let max_river_x = world
        .zones
        .hud
        .map_or(eff_w.saturating_sub(3), |bl| bl.x.saturating_sub(3))
        .min(eff_w.saturating_sub(3));
    let can_carve = |w: &World, p: Pos| {
        !w.zones.living.contains(p)
            && !w.zones.grove.contains(p)
            && w.zones.hud.is_none_or(|bl| !bl.contains(p))
            && !w.ghosts.contains_key(&p)
            && matches!(
                w.cell(p).map(|c| c.surface),
                Some(SurfaceTile::Empty | SurfaceTile::Grass | SurfaceTile::Bush)
            )
    };

    for (step, y) in ((start_y + 1)..=bottom_y).enumerate() {
        let target_x = if step % 2 == 1 {
            cur_x.saturating_add(1).min(max_river_x)
        } else {
            cur_x.min(max_river_x)
        };
        let candidates = [
            target_x,
            target_x.saturating_add(1).min(max_river_x),
            target_x.saturating_sub(1),
            cur_x,
        ];
        let chosen_x = candidates
            .into_iter()
            .find(|&cx| {
                can_carve(world, Pos::new(cx, y))
                    || can_carve(world, Pos::new(cx.saturating_add(1), y))
            })
            .unwrap_or(target_x);

        for dx in 0..=1u16 {
            let p = Pos::new(chosen_x.saturating_add(dx), y);
            if can_carve(world, p)
                && let Some(c) = world.cell_mut(p)
            {
                c.surface = SurfaceTile::Water;
                c.ground = GroundTile::Dirt;
            }
        }
        for bank_x in [chosen_x.saturating_sub(1), chosen_x.saturating_add(2)] {
            let bp = Pos::new(bank_x, y);
            if bank_x < eff_w
                && !world.zones.living.contains(bp)
                && !world.zones.grove.contains(bp)
                && world.zones.hud.is_none_or(|bl| !bl.contains(bp))
                && matches!(world.cell(bp).map(|c| c.surface), Some(SurfaceTile::Empty))
                && let Some(c) = world.cell_mut(bp)
            {
                c.surface = SurfaceTile::Grass;
                c.ground = GroundTile::Meadow;
            }
        }
        cur_x = chosen_x;
    }
}

/// Stamp a calm oval fishing pond (`SurfaceTile::Pond { fish }`) ringed by
/// `GroundTile::Reed`, `Meadow`, and `Wildflower` at `origin` (`w × h`),
/// returning the pond's bounding rectangle if stamped.
///
/// Pure and reusable: works anywhere inside `bounds` (both Isako's workshop
/// edge strip and future Phase 4 destinations).
pub fn stamp_pond_at(
    world: &mut World,
    bounds: &FeatureBounds,
    origin: Pos,
    w: u16,
    h: u16,
    seed: u64,
) -> Option<Rect> {
    if w < 3 || h < 2 {
        return None;
    }
    let rect = Rect::new(origin.x, origin.y, w, h);
    let mut pond_cells = Vec::new();
    for dy in 0..h {
        for dx in 0..w {
            // Round the 4 corners on ponds >= 5×3 so the silhouette reads as a natural pool.
            let is_corner = (dx == 0 || dx + 1 == w) && (dy == 0 || dy + 1 == h);
            if w >= 5 && h >= 3 && is_corner {
                continue;
            }
            let p = Pos::new(origin.x + dx, origin.y + dy);
            if !bounds.allows(p) || world.ghosts.contains_key(&p) {
                return None;
            }
            let cell = world.cell(p)?;
            if !matches!(
                cell.surface,
                SurfaceTile::Empty | SurfaceTile::Grass | SurfaceTile::Bush
            ) {
                return None;
            }
            pond_cells.push((p, dx, dy));
        }
    }
    if pond_cells.len() < 4 {
        return None;
    }

    // Place 2-3 darting fish spots near the interior of the pond.
    for (idx, &(p, dx, dy)) in pond_cells.iter().enumerate() {
        let interior = dx > 0 && dx + 1 < w && (h <= 2 || (dy > 0 && dy + 1 < h));
        let fish = interior && (idx + (seed as usize)).is_multiple_of(2);
        if let Some(c) = world.cell_mut(p) {
            c.surface = SurfaceTile::Pond { fish };
            c.ground = GroundTile::Dirt;
        }
    }

    // Ensure at least one fish tile exists even on compact 3×2 / 4×2 ponds.
    if !pond_cells.iter().any(|&(p, _, _)| {
        matches!(
            world.cell(p).map(|c| c.surface),
            Some(SurfaceTile::Pond { fish: true })
        )
    }) && let Some(&(mid, _, _)) = pond_cells.get(pond_cells.len() / 2)
        && let Some(c) = world.cell_mut(mid)
    {
        c.surface = SurfaceTile::Pond { fish: true };
    }

    // Ring the pond edge with reeds, meadow grass, and wildflowers.
    for y in rect.y.saturating_sub(2)..rect.bottom().saturating_add(2) {
        for x in rect.x.saturating_sub(2)..rect.right().saturating_add(2) {
            let p = Pos::new(x, y);
            if !bounds.allows(p) {
                continue;
            }
            let Some(cell) = world.cell(p) else {
                continue;
            };
            if !matches!(cell.surface, SurfaceTile::Empty | SurfaceTile::Grass) {
                continue;
            }
            let min_d = pond_cells
                .iter()
                .map(|&(q, _, _)| p.manhattan(q))
                .min()
                .unwrap_or(u16::MAX);
            if min_d == 1 {
                let hval = tile_hash(x, y, seed ^ 0x44f0) % 100;
                if let Some(c) = world.cell_mut(p) {
                    c.ground = if hval < 42 {
                        GroundTile::Reed
                    } else if hval < 62 {
                        GroundTile::Wildflower
                    } else {
                        GroundTile::Meadow
                    };
                }
            } else if min_d == 2
                && let Some(c) = world.cell_mut(p)
            {
                let hval = tile_hash(x, y, seed ^ 0x62a1) % 100;
                c.ground = if hval < 20 {
                    GroundTile::Wildflower
                } else {
                    GroundTile::Meadow
                };
            }
        }
    }

    Some(rect)
}

/// Find a quiet edge spot clear of factory lanes, river, grove, and HUD, and
/// stamp Isako's workshop fishing pond there. Returns the pond rect if placed.
pub fn stamp_workshop_pond(world: &mut World, bounds: &FeatureBounds, seed: u64) -> Option<Rect> {
    // Already have a pond? Never stamp a second one.
    if world
        .cells
        .iter()
        .any(|c| matches!(c.surface, SurfaceTile::Pond { .. }))
    {
        return None;
    }

    let eff_w = bounds.area.right();
    let bottom = bounds.area.bottom();
    if eff_w < 46 || bottom < 18 {
        return None;
    }

    // Prefer the quiet bottom strip between the river/grove and the HUD, leaving
    // a 1-tile walkable bank around the pond so Isako can fish from any side.
    let (pw, ph): (u16, u16) = if eff_w >= 64 && bottom >= 26 {
        (6, 3)
    } else {
        (4, 2)
    };
    let hud_left = world
        .zones
        .hud
        .map_or(eff_w.saturating_sub(2), |h| h.x.saturating_sub(2));
    let grove_right = world.zones.grove.right().saturating_add(2);
    let bottom_y = bottom.saturating_sub(ph + 1);

    // Candidate origins along the bottom edge strip, left-to-right from `grove_right`,
    // plus a gentle fallback slightly higher if the river bends further east.
    let mut pond_bounds = bounds.clone();
    pond_bounds.keep_out.push(world.zones.grove);
    pond_bounds.keep_out.push(world.zones.power_spine);
    pond_bounds.keep_out.push(world.zones.west_frontier);
    pond_bounds.keep_out.push(world.zones.east_dock);

    let x_lo = grove_right.max(world.zones.production.x + 2);
    let x_hi = hud_left.saturating_sub(pw);
    if x_lo <= x_hi {
        // Center the pond in the quiet bottom clearing between river/grove and HUD.
        let mid_x = (x_lo + x_hi) / 2;
        let candidates = [
            Pos::new(mid_x, bottom_y),
            Pos::new(x_hi, bottom_y),
            Pos::new(x_lo, bottom_y),
            Pos::new(mid_x, bottom_y.saturating_sub(1)),
            Pos::new(x_hi, bottom_y.saturating_sub(1)),
        ];
        for origin in candidates {
            // Keep at least 2 tiles away from river water so pond and river stay distinct.
            let near_river = (origin.y.saturating_sub(1)..origin.y + ph + 2).any(|y| {
                (origin.x.saturating_sub(2)..origin.x + pw + 2).any(|x| {
                    matches!(
                        world.cell(Pos::new(x, y)).map(|c| c.surface),
                        Some(SurfaceTile::Water | SurfaceTile::Bridge { .. })
                    )
                })
            });
            if near_river {
                continue;
            }
            if let Some(rect) = stamp_pond_at(world, &pond_bounds, origin, pw, ph, seed) {
                return Some(rect);
            }
        }
    }

    None
}

/// Scatter harvestable stone outcrops/boulders and clearable decorative bushes
/// across open ground inside `bounds`, avoiding zones and doorways.
pub fn stamp_shrubs_and_outcrops(world: &mut World, bounds: &FeatureBounds, seed: u64) {
    let eff_w = bounds.area.right();
    let bottom = bounds.area.bottom();
    let prod = world.zones.production;

    // 1. Sparse harvestable rocks (4-5 small outcrops) & boulders (2 large) on open floor.
    if prod.w >= 12 && prod.h >= 8 {
        let candidates: [(u16, u16, bool); 7] = [
            (prod.x + prod.w / 3, prod.y + prod.h / 3, false),
            (prod.x + (prod.w * 2) / 3, prod.y + prod.h / 4, true),
            (prod.x + prod.w / 2, prod.y + (prod.h * 2) / 3, false),
            (prod.x + prod.w / 4, prod.y + (prod.h * 3) / 4, false),
            (prod.x + (prod.w * 3) / 4, prod.y + prod.h / 2, true),
            (prod.x + (prod.w * 2) / 5, prod.y + prod.h / 2, false),
            (prod.x + (prod.w * 4) / 5, prod.y + (prod.h * 2) / 3, false),
        ];
        for (rx, ry, boulder) in candidates {
            let p = Pos::new(
                rx.min(eff_w.saturating_sub(2)),
                ry.min(bottom.saturating_sub(1)),
            );
            if p.y <= 1
                || !bounds.allows(p)
                || world.zones.grove.contains(p)
                || world.zones.power_spine.contains(p)
                || world.zones.west_frontier.contains(p)
                || p.manhattan(world.zones.threshold) <= 2
            {
                continue;
            }
            if let Some(c) = world.cell_mut(p)
                && matches!(c.surface, SurfaceTile::Empty)
            {
                c.surface = SurfaceTile::Rock { boulder };
            }
        }
    }

    // 2. Decorative clearable bushes (`SurfaceTile::Bush`) scattered lightly in
    // grassy clearings and near edges (auto-cleared whenever a machine/belt/tree
    // is built on them — zero factory conflict!).
    let mut bushes = 0usize;
    let max_bushes = if eff_w >= 64 && bottom >= 26 { 9 } else { 5 };
    for y in (bounds.area.y + 1)..bottom.saturating_sub(1) {
        for x in (bounds.area.x + 1)..eff_w.saturating_sub(1) {
            if bushes >= max_bushes {
                break;
            }
            let p = Pos::new(x, y);
            if !bounds.allows(p)
                || world.zones.grove.contains(p)
                || world.zones.west_frontier.contains(p)
                || p.manhattan(world.zones.threshold) <= 3
            {
                continue;
            }
            let Some(cell) = world.cell(p) else {
                continue;
            };
            if !matches!(cell.surface, SurfaceTile::Empty) {
                continue;
            }
            if !matches!(cell.ground, GroundTile::Meadow | GroundTile::Moss) {
                continue;
            }
            // Keep bushes well-spaced so they look like natural accent shrubs.
            let near_other =
                (y.saturating_sub(3)..=(y + 3).min(bottom.saturating_sub(1))).any(|ny| {
                    (x.saturating_sub(5)..=(x + 5).min(eff_w.saturating_sub(1))).any(|nx| {
                        matches!(
                            world.cell(Pos::new(nx, ny)).map(|c| c.surface),
                            Some(SurfaceTile::Bush)
                        )
                    })
                });
            if near_other {
                continue;
            }
            if tile_hash(x, y, seed ^ 0x7b33).is_multiple_of(37)
                && let Some(c) = world.cell_mut(p)
            {
                c.surface = SurfaceTile::Bush;
                bushes += 1;
            }
        }
    }
}
