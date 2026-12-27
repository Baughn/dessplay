//! 4-stage algorithmic factory layout engine (zero hardcoded blueprints).
//!
//! - **Stage 1:** Production DAG scoping, static SU pre-check, and `<= 55%`
//!   buildable area budget.
//! - **Stage 2:** Proportional macro-zones (`LivingZone`, `WestFrontier`,
//!   `PowerSpine`, `EastDock`, `ProductionFloor`) + Sugiyama-style layering +
//!   heavy `existing_machine_reuse_bonus`.
//! - **Stage 3:** Negotiated-congestion A* surface belt router (`<= 8` rip-up
//!   passes, `0.2` same-item tap, underground tunnels) + orthogonal underfloor
//!   `KineticTile` shaft routing (`0%` belt conflict).
//! - **Stage 4:** World-owned machine-first `GhostOp` diff (`Generator+Shafts`
//!   -> `Machines` -> `Belts/Tunnels`), `chalk_revealed` cursor, and resize
//!   immunity (transient shrinks clip viewport only; sustained >30s shrinks
//!   soft-repack with 100% refund).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use rustc_hash::FxHashMap;

use crate::factory::catalog::{
    Catalog, Dir, GridScale, ItemId, MachineBehavior, MachineId, PortIo, RecipeId,
};
use crate::factory::world::{
    Cell, GhostOp, KineticTile, Pos, Rect, SurfaceTile, TunnelRole, World,
};

/// One desired machine node fed into the layout planner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedNode {
    /// Machine archetype.
    pub kind: MachineId,
    /// Optional configured recipe (for `Processor`).
    pub recipe: Option<RecipeId>,
    /// Optional targeted ore (for `ChatMiner`).
    pub target_ore: Option<ItemId>,
    /// Topological layer (`0` = upstream mining/smelting, higher = downstream).
    pub layer: u8,
}

/// Directed item flow edge between two [`PlannedNode`] indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedNet {
    /// Index of upstream producer node.
    pub src: usize,
    /// Index of downstream consumer node.
    pub dst: usize,
    /// Single item flowing along this net.
    pub item: ItemId,
}

/// Summary metrics emitted after running [`plan_blueprint`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutReport {
    /// Total machines placed or reused in the blueprint.
    pub machines_planned: usize,
    /// Number of surface nets routed cleanly with 0 conflicts.
    pub nets_routed: usize,
    /// Number of surface nets skipped/deferred (remain in gofer mode).
    pub nets_deferred: usize,
    /// Total new ghosts emitted into `world.ghosts`.
    pub ghosts_emitted: usize,
}

/// Handle a terminal viewport resize with resize immunity:
/// - Grows expand the logical canvas immediately without moving any machines.
/// - Transient shrinks update `world.viewport` (clipping only, zero teardown).
/// - Sustained major shrinks (`>= 120` ticks = 30s) emit `DeconstructSurface`
///   ghosts only for out-of-bounds entities (100% refunded on dismantle).
pub fn handle_resize(catalog: &Catalog, world: &mut World, new_w: u16, new_h: u16) {
    let vw = new_w.max(20);
    let vh = new_h.max(12);
    world.viewport = (vw, vh);

    // Grow logical canvas immediately if viewport expanded past it.
    if vw > world.width || vh > world.height {
        let target_w = world.width.max(vw);
        let target_h = world.height.max(vh);
        let mut next_cells = vec![Cell::default(); usize::from(target_w) * usize::from(target_h)];
        for y in 0..world.height {
            for x in 0..world.width {
                let old_i = usize::from(y) * usize::from(world.width) + usize::from(x);
                let new_i = usize::from(y) * usize::from(target_w) + usize::from(x);
                next_cells[new_i] = world.cells[old_i];
            }
        }
        world.width = target_w;
        world.height = target_h;
        world.cells = next_cells;
        let (eff_w, eff_h) = world.active_bounds();
        world.zones = world.fitted_zones(catalog);
        world.try_switch_scale_if_empty(catalog, GridScale::for_size(eff_w, eff_h));
        world.relocate_workbench_into_living(catalog);
        world.prune_invalid_ghosts(catalog);
        world.update_terrain_after_grow(catalog);
        world.shrink_ticks = 0;
        return;
    }

    // If the workshop hasn't built anything beyond its starter workbench yet,
    // immediately match the real viewport scale (e.g. initial small terminal < 56x24).
    world.try_switch_scale_if_empty(catalog, GridScale::for_size(vw, vh));

    // Reconcile `world.zones` strictly against the live viewport so
    // any steady viewport reaches an exact fixed point in <= 1 transition and NEVER bounces!
    let wb = catalog.starter_kit.workbench_machine;
    let next_zones = world.fitted_zones(catalog);
    if world.zones != next_zones {
        let living_hits_machine = world.machines.values().any(|m| {
            if m.kind == wb {
                return false;
            }
            let sz = catalog.machine(m.kind).effective_size(world.scale);
            let mr = Rect::new(m.pos.x, m.pos.y, u16::from(sz.0), u16::from(sz.1));
            rects_overlap(mr, next_zones.living)
        });
        if !living_hits_machine {
            world.zones = next_zones;
            world.relocate_workbench_into_living(catalog);
            world.prune_invalid_ghosts(catalog);
        } else {
            world.shrink_ticks = world.shrink_ticks.saturating_add(1);
            if world.shrink_ticks >= 8 {
                let mut to_evac: Vec<Pos> = Vec::new();
                for m in world.machines.values() {
                    if m.kind == wb {
                        continue;
                    }
                    let sz = catalog.machine(m.kind).effective_size(world.scale);
                    let mr = Rect::new(m.pos.x, m.pos.y, u16::from(sz.0), u16::from(sz.1));
                    if rects_overlap(mr, next_zones.living)
                        || m.pos.x + u16::from(sz.0) > vw
                        || m.pos.y + u16::from(sz.1) > vh
                    {
                        to_evac.push(m.pos);
                    }
                }
                for p in to_evac {
                    world.ghosts.insert(p, GhostOp::DeconstructSurface);
                    world.record_ghost_pos(p);
                }
                world.zones = next_zones;
                world.relocate_workbench_into_living(catalog);
                world.prune_invalid_ghosts(catalog);
                world.shrink_ticks = 0;
                return;
            }
        }
    } else {
        // Ensure workbench stays strictly inside `zones.living` even after a scale flip.
        world.relocate_workbench_into_living(catalog);
    }

    // Check if any placed non-workbench entity falls outside the shrunk viewport.
    let clipped = world.machines.values().any(|m| {
        if m.kind == wb {
            return false;
        }
        let sz = catalog.machine(m.kind).effective_size(world.scale);
        m.pos.x + u16::from(sz.0) > vw || m.pos.y + u16::from(sz.1) > vh
    });

    if clipped && vw >= 32 && vh >= 16 {
        world.shrink_ticks = world.shrink_ticks.saturating_add(1);
        if world.shrink_ticks >= 120 {
            // Soft-repack: mark only clipped machines/belts for lossless dismantle.
            let mut to_evac: Vec<Pos> = Vec::new();
            for m in world.machines.values() {
                if m.kind == wb {
                    continue;
                }
                let sz = catalog.machine(m.kind).effective_size(world.scale);
                if m.pos.x + u16::from(sz.0) > vw || m.pos.y + u16::from(sz.1) > vh {
                    to_evac.push(m.pos);
                }
            }
            for p in to_evac {
                world.ghosts.insert(p, GhostOp::DeconstructSurface);
                world.record_ghost_pos(p);
            }
            world.shrink_ticks = 0;
        }
    } else {
        world.shrink_ticks = 0;
    }
}

/// Run the full 4-stage algorithmic layout pipeline and merge the resulting
/// machine-first [`GhostOp`]s into `world.ghosts`.
pub fn plan_blueprint(
    catalog: &Catalog,
    world: &mut World,
    mut nodes: Vec<PlannedNode>,
    nets: &[PlannedNet],
    belt_item: ItemId,
) -> LayoutReport {
    // NEVER overwrite `world.zones` with stale `(world.width, world.height)`!
    // Always respect the live viewport-synced `world.zones` (only initializing if unset).
    if world.zones.living.w == 0 {
        world.zones = world.fitted_zones(catalog);
        world.relocate_workbench_into_living(catalog);
    }
    world.prune_invalid_ghosts(catalog);

    // Stage 1: Static SU pre-check + <=55% buildable area budget.
    enforce_su_and_area_budget(catalog, world, &mut nodes);

    // Stage 2: Reuse existing anchored machines & place remaining nodes by zone/layer.
    let placements = place_nodes(catalog, world, &nodes);

    // Build occupancy grid for Stage 3 routing.
    let w = world.width;
    let h = world.height;
    let (eff_w, eff_h) = world.active_bounds();
    let mut blocked = vec![false; usize::from(w) * usize::from(h)];
    // Mark HUD header row 0, LivingZone, Timber Grove, bottom-right HUD, out-of-viewport
    // strips, and existing machines blocked for surface belts.
    mark_rect(&mut blocked, w, h, Rect::new(0, 0, w, 1));
    if eff_w < w {
        mark_rect(&mut blocked, w, h, Rect::new(eff_w, 0, w - eff_w, h));
    }
    if eff_h < h {
        mark_rect(&mut blocked, w, h, Rect::new(0, eff_h, w, h - eff_h));
    }
    mark_rect(&mut blocked, w, h, world.zones.living);
    mark_rect(&mut blocked, w, h, world.zones.grove);
    if let Some(bl) = world.zones.hud {
        mark_rect(&mut blocked, w, h, bl);
    }
    // Natural unbuildable surface obstacles (river water, rocks, bridges, flowerbed) block surface belts.
    for y in 0..h {
        for x in 0..w {
            if let Some(cell) = world.cell(Pos::new(x, y))
                && (cell.ground == crate::factory::terrain::GroundTile::Flowerbed
                    || matches!(
                        cell.surface,
                        SurfaceTile::Water
                            | SurfaceTile::Pond { .. }
                            | SurfaceTile::Rock { .. }
                            | SurfaceTile::Bench { .. }
                            | SurfaceTile::Bridge { .. }
                            | SurfaceTile::Flower { .. }
                    ))
            {
                blocked[usize::from(y) * usize::from(w) + usize::from(x)] = true;
            }
        }
    }
    for m in world.machines.values() {
        let sz = catalog.machine(m.kind).effective_size(world.scale);
        mark_rect(
            &mut blocked,
            w,
            h,
            Rect::new(m.pos.x, m.pos.y, u16::from(sz.0), u16::from(sz.1)),
        );
    }
    for (idx, pos_opt) in placements.iter().enumerate() {
        if let Some(pos) = *pos_opt {
            let sz = catalog.machine(nodes[idx].kind).effective_size(world.scale);
            mark_rect(
                &mut blocked,
                w,
                h,
                Rect::new(pos.x, pos.y, u16::from(sz.0), u16::from(sz.1)),
            );
        }
    }

    // Stage 3A: Negotiated-congestion A* surface belt router.
    let (belt_ghosts, nets_routed, nets_deferred) = route_surface_nets(
        catalog,
        world,
        &nodes,
        &placements,
        nets,
        &blocked,
        belt_item,
    );

    // Stage 3B: Orthogonal underfloor kinetic shaft pass (0% belt conflict!).
    let (shaft_ghosts, drive_cells) = route_kinetic_shafts(catalog, world, &nodes, &placements);

    // Stage 4: Diff into world-owned ghosts in upstream->downstream order,
    // clamping `chalk_revealed` to pre-existing ghosts so newly queued tiles
    // NEVER snap onto screen instantaneously (strictly +1 tile/tick reveal!).
    world.prune_ghost_order();
    let prev_existing = world.total_ghosts();
    world.chalk_revealed = world.chalk_revealed.min(prev_existing as u16);

    let mut emitted = 0usize;
    // 4a. Generators first.
    for (idx, pos_opt) in placements.iter().enumerate() {
        let Some(pos) = *pos_opt else { continue };
        let node = &nodes[idx];
        if !matches!(
            catalog.machine(node.kind).behavior,
            MachineBehavior::Generator { .. }
        ) {
            continue;
        }
        let already_there = world
            .machines
            .values()
            .any(|m| m.pos == pos && m.kind == node.kind)
            || world.ghosts.get(&pos).is_some_and(
                |g| matches!(g, GhostOp::BuildMachine { kind, .. } if *kind == node.kind),
            );
        if !already_there
            && world.can_place_machine(catalog, node.kind, pos)
            && !machine_footprint_hits_ghosts_or_zones(catalog, world, node.kind, pos)
        {
            world.ghosts.insert(
                pos,
                GhostOp::BuildMachine {
                    kind: node.kind,
                    recipe: node.recipe,
                    target_ore: node.target_ore,
                },
            );
            world.record_ghost_pos(pos);
            emitted += 1;
        }
    }

    // 4b. Underfloor kinetic shafts in routed path order.
    emitted += emit_kinetic_shaft_ghosts(world, shaft_ghosts, &drive_cells);

    // 4c. Remaining processors, storage, and miners.
    for (idx, pos_opt) in placements.iter().enumerate() {
        let Some(pos) = *pos_opt else { continue };
        let node = &nodes[idx];
        if matches!(
            catalog.machine(node.kind).behavior,
            MachineBehavior::Generator { .. }
        ) {
            continue;
        }
        let already_there = world
            .machines
            .values()
            .any(|m| m.pos == pos && m.kind == node.kind)
            || world.ghosts.get(&pos).is_some_and(
                |g| matches!(g, GhostOp::BuildMachine { kind, .. } if *kind == node.kind),
            );
        if !already_there
            && world.can_place_machine(catalog, node.kind, pos)
            && !machine_footprint_hits_ghosts_or_zones(catalog, world, node.kind, pos)
        {
            world.ghosts.insert(
                pos,
                GhostOp::BuildMachine {
                    kind: node.kind,
                    recipe: node.recipe,
                    target_ore: node.target_ore,
                },
            );
            world.record_ghost_pos(pos);
            emitted += 1;
        }
    }

    // 4d. Surface belts & tunnels in exact upstream->downstream A* path order!
    for (pos, ghost) in belt_ghosts {
        let already_belt = matches!(
            world.cell(pos).map(|c| c.surface),
            Some(
                SurfaceTile::Belt { .. }
                    | SurfaceTile::Tunnel { .. }
                    | SurfaceTile::Splitter { .. }
            )
        );
        if !already_belt && world.is_open(pos) && !world.ghosts.contains_key(&pos) {
            world.ghosts.insert(pos, ghost);
            world.record_ghost_pos(pos);
            emitted += 1;
        }
    }

    LayoutReport {
        machines_planned: placements.iter().filter(|p| p.is_some()).count(),
        nets_routed,
        nets_deferred,
        ghosts_emitted: emitted,
    }
}

/// Stage 1: Append generators if planned SU demand exceeds supply, and cap
/// node footprint area to `<= 55%` of the non-living buildable floor.
fn enforce_su_and_area_budget(catalog: &Catalog, world: &World, nodes: &mut Vec<PlannedNode>) {
    let mut demand_su: u32 = 0;
    let mut supply_su: u32 = 0;
    for n in nodes.iter() {
        let def = catalog.machine(n.kind);
        demand_su = demand_su.saturating_add(def.power_draw_su);
        if let MachineBehavior::Generator { supply_su: s, .. } = def.behavior {
            supply_su = supply_su.saturating_add(s);
        }
    }

    // Pick best unlocked generator (prefer passive windmill first for anti-deadlock baseline).
    let gen_kind = best_generator(catalog, world, supply_su == 0);
    if let Some(gk) = gen_kind {
        let gen_su = match catalog.machine(gk).behavior {
            MachineBehavior::Generator { supply_su: s, .. } => s.max(1),
            _ => 48,
        };
        let target_su = (demand_su.saturating_mul(115)) / 100;
        let mut added = 0u8;
        while supply_su < target_su && added < 4 {
            nodes.push(PlannedNode {
                kind: gk,
                recipe: None,
                target_ore: None,
                layer: 0,
            });
            supply_su = supply_su.saturating_add(gen_su);
            added += 1;
        }
    }

    // Enforce <= 55% buildable area budget (counting 1-cell port clearance halo).
    let (eff_w, eff_h) = world.active_bounds();
    let total_area = u32::from(eff_w) * u32::from(eff_h);
    let living_area = u32::from(world.zones.living.w) * u32::from(world.zones.living.h);
    let hud_area = world
        .zones
        .hud
        .map_or(0, |r| u32::from(r.w) * u32::from(r.h));
    let max_cells = (total_area
        .saturating_sub(living_area)
        .saturating_sub(hud_area)
        * 55)
        / 100;
    let mut used = 0u32;
    let mut keep = Vec::with_capacity(nodes.len());
    for n in nodes.drain(..) {
        let sz = catalog.machine(n.kind).effective_size(world.scale);
        let footprint_with_halo = u32::from(sz.0 + 2) * u32::from(sz.1 + 2);
        if used + footprint_with_halo <= max_cells || keep.len() < 4 {
            used += footprint_with_halo;
            keep.push(n);
        }
    }
    *nodes = keep;
}

fn best_generator(catalog: &Catalog, world: &World, prefer_passive: bool) -> Option<MachineId> {
    if prefer_passive
        && let Some(w) = catalog.machines.iter().find(|m| {
            world.unlocked_machines.contains(&m.id)
                && matches!(m.behavior, MachineBehavior::Generator { fueled: false, .. })
        })
    {
        return Some(w.id);
    }
    catalog
        .machines
        .iter()
        .filter(|m| {
            world.unlocked_machines.contains(&m.id)
                && matches!(m.behavior, MachineBehavior::Generator { .. })
        })
        .max_by_key(|m| match m.behavior {
            MachineBehavior::Generator { supply_su, .. } => supply_su,
            _ => 0,
        })
        .map(|m| m.id)
}

/// Stage 2: Reuse existing anchored machines & pending machine ghosts, then place
/// remaining nodes inside their proportional zone/layer bands within `active_bounds()`.
fn place_nodes(catalog: &Catalog, world: &World, nodes: &[PlannedNode]) -> Vec<Option<Pos>> {
    let (eff_w, eff_h) = world.active_bounds();
    let mut result: Vec<Option<Pos>> = vec![None; nodes.len()];
    let mut claimed_existing: Vec<u32> = Vec::new();
    let mut claimed_ghosts: Vec<Pos> = Vec::new();
    let mut occupied_rects: Vec<Rect> = vec![world.zones.living, world.zones.grove];
    if let Some(bl) = world.zones.hud {
        occupied_rects.push(bl);
    }

    // Anchor existing workbench, placed machines, AND pending BuildMachine ghosts first
    // so we NEVER emit duplicate or overlapping machine ghosts!
    for m in world.machines.values() {
        let sz = catalog.machine(m.kind).effective_size(world.scale);
        occupied_rects.push(Rect::new(
            m.pos.x,
            m.pos.y,
            u16::from(sz.0),
            u16::from(sz.1),
        ));
    }
    for (&gpos, g) in &world.ghosts {
        if let GhostOp::BuildMachine { kind, .. } = g {
            let sz = catalog.machine(*kind).effective_size(world.scale);
            occupied_rects.push(Rect::new(gpos.x, gpos.y, u16::from(sz.0), u16::from(sz.1)));
        }
    }

    // Pass 1: Huge existing_machine_reuse_bonus — match existing built machines & ghosts 1:1.
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(m) = world.machines.values().find(|m| {
            m.kind == node.kind
                && !claimed_existing.contains(&m.uid)
                && (node.recipe.is_none() || m.recipe == node.recipe || m.recipe.is_none())
        }) {
            claimed_existing.push(m.uid);
            result[idx] = Some(m.pos);
        } else if let Some(&gpos) = world.ghosts.iter().find_map(|(pos, g)| match g {
            GhostOp::BuildMachine { kind, recipe, .. }
                if *kind == node.kind
                    && !claimed_ghosts.contains(pos)
                    && (node.recipe.is_none() || *recipe == node.recipe || recipe.is_none()) =>
            {
                Some(pos)
            }
            _ => None,
        }) {
            claimed_ghosts.push(gpos);
            result[idx] = Some(gpos);
        }
    }

    let max_layer = nodes.iter().map(|n| n.layer).max().unwrap_or(1).max(1);

    // Pass 2: Place new nodes into their proportional macro-zone & topological layer.
    for (idx, node) in nodes.iter().enumerate() {
        if result[idx].is_some() {
            continue;
        }
        let def = catalog.machine(node.kind);
        let sz = def.effective_size(world.scale);
        let fw = u16::from(sz.0);
        let fh = u16::from(sz.1);
        let zone = match def.behavior {
            MachineBehavior::Generator { .. } => world.zones.power_spine,
            MachineBehavior::ChatMiner { .. } => world.zones.west_frontier,
            MachineBehavior::DepotPort { .. } => {
                if world.zones.east_dock.h >= fh && world.zones.east_dock.w >= fw {
                    world.zones.east_dock
                } else {
                    world.zones.production
                }
            }
            MachineBehavior::Storage { .. } => {
                if node.layer == 1 {
                    world.zones.production
                } else if world.zones.east_dock.h >= fh && world.zones.east_dock.w >= fw {
                    world.zones.east_dock
                } else {
                    world.zones.production
                }
            }
            MachineBehavior::Processor { .. } | MachineBehavior::Utility { .. } => {
                world.zones.production
            }
        };

        // Preferred X column: pack compactly left-to-right from the West Chat Seam & Power Spine
        // (stride ~8-9 cols per topological layer) so starter shafts & belts stay short and tidy
        // instead of stretching 50 tiles across an empty canvas!
        let layer_stride: u16 = if world.scale == GridScale::Spacious {
            9
        } else {
            8
        };
        let (pref_x, pref_y) =
            if matches!(def.behavior, MachineBehavior::Storage { .. }) && node.layer == 1 {
                // Place workshop floor boxes right beside the Assembler (or placed processors)
                // so Isako and Mojos don't trek across the map for ingredients.
                let anchor = catalog
                    .machine_id("deployer_assembler")
                    .and_then(|aid| world.machines.values().find(|m| m.kind == aid))
                    .or_else(|| {
                        world.machines.values().find(|m| {
                            matches!(
                                catalog.machine(m.kind).behavior,
                                MachineBehavior::Processor { .. }
                            )
                        })
                    })
                    .map(|m| m.pos);
                if let Some(ap) = anchor {
                    (
                        ap.x.saturating_add(6)
                            .min(zone.right().saturating_sub(fw + 1).max(zone.x)),
                        ap.y.max(zone.y + 1),
                    )
                } else {
                    (zone.x.saturating_add(layer_stride), zone.y + 1)
                }
            } else if matches!(def.behavior, MachineBehavior::Processor { .. }) {
                let max_x = zone.right().saturating_sub(fw + 1).max(zone.x);
                (
                    zone.x
                        .saturating_add(1)
                        .saturating_add(u16::from(node.layer.saturating_sub(1)) * layer_stride)
                        .min(max_x),
                    zone.y + 1,
                )
            } else {
                (zone.x, zone.y + 1)
            };
        let _ = max_layer;

        let cut_off = world.cut_off();
        let mut best: Option<(u32, Pos)> = None;
        let x_start = zone.x.min(eff_w.saturating_sub(fw));
        let x_end = zone.right().min(eff_w).saturating_sub(fw);
        let y_start = zone.y.max(1).min(eff_h.saturating_sub(fh));
        let y_end = zone.bottom().min(eff_h).saturating_sub(fh);
        let lane_mod = fh.saturating_add(2);

        for y in y_start..=y_end {
            for x in x_start..=x_end {
                // Maintain 2-cell horizontal clearance (so West/East port tiles of neighboring
                // machines never collide on the same cell!) and 1-cell vertical clearance.
                let halo = Rect::new(x.saturating_sub(2), y.saturating_sub(1), fw + 4, fh + 2);
                if occupied_rects.iter().any(|r| rects_overlap(*r, halo)) {
                    continue;
                }
                // Never place a machine on top of existing belts or colliding with an existing belt at its ports.
                let cand_pos = Pos::new(x, y);
                if cut_off.contains(cand_pos)
                    || !world.can_place_machine(catalog, node.kind, cand_pos)
                {
                    continue;
                }
                let port_hits_belt = def.effective_ports(world.scale).iter().any(|p| {
                    let pcell = Pos::new(x + u16::from(p.rel.0), y + u16::from(p.rel.1));
                    pcell
                        .step(p.dir, world.width, world.height)
                        .and_then(|ext| world.cell(ext))
                        .is_some_and(|c| !c.surface.is_open())
                });
                if port_hits_belt {
                    continue;
                }
                let dist = u32::from(x.abs_diff(pref_x)) * 3 + u32::from(y.abs_diff(pref_y)) * 2;
                // Row-snapping bonus makes factories align into tidy horizontal lanes.
                let align_penalty = if y % lane_mod == 1 { 0 } else { 4 };
                let score = dist + align_penalty;
                if best.is_none_or(|(bs, _)| score < bs) {
                    best = Some((score, cand_pos));
                }
            }
        }

        // Dock full (the HUD column takes much of the right edge): stand as close to it
        // as the production floor allows, not in some far corner.
        if best.is_none() && zone == world.zones.east_dock {
            let prod = world.zones.production;
            let spots = (prod.y..prod.bottom().min(eff_h).saturating_sub(fh))
                .flat_map(|y| (prod.x..prod.right().min(eff_w)).map(move |x| Pos::new(x, y)));
            best = spots
                .filter(|&p| {
                    let halo =
                        Rect::new(p.x.saturating_sub(2), p.y.saturating_sub(1), fw + 4, fh + 2);
                    !occupied_rects.iter().any(|r| rects_overlap(*r, halo))
                        && !cut_off.contains(p)
                        && world.can_place_machine(catalog, node.kind, p)
                })
                .map(|p| (u32::from(p.manhattan(Pos::new(zone.x, zone.y))), p))
                .min();
        }

        // Fallback anywhere on active floor if zone was tight (e.g. 44x24).
        if best.is_none() {
            'outer: for y in 1..=eff_h.saturating_sub(fh) {
                for x in 1..=eff_w.saturating_sub(fw) {
                    let cand = Rect::new(x, y, fw, fh);
                    let cand_pos = Pos::new(x, y);
                    if !occupied_rects.iter().any(|r| rects_overlap(*r, cand))
                        && !cut_off.contains(cand_pos)
                        && world.can_place_machine(catalog, node.kind, cand_pos)
                    {
                        best = Some((0, cand_pos));
                        break 'outer;
                    }
                }
            }
        }

        if let Some((_, pos)) = best {
            occupied_rects.push(Rect::new(pos.x, pos.y, fw, fh));
            result[idx] = Some(pos);
        }
    }

    result
}

#[derive(Clone, Copy)]
struct NetEndpoint {
    start: Pos,
    src_dir: Dir,
    goal: Pos,
    dst_dir: Dir,
    item: ItemId,
}

/// Stage 3A: Negotiated-congestion A* belt router (Pathfinder Lite, `<= 8` rip-up passes).
fn route_surface_nets(
    catalog: &Catalog,
    world: &World,
    nodes: &[PlannedNode],
    placements: &[Option<Pos>],
    nets: &[PlannedNet],
    blocked: &[bool],
    belt_item: ItemId,
) -> (Vec<(Pos, GhostOp)>, usize, usize) {
    let w = world.width;
    let h = world.height;
    let n_cells = usize::from(w) * usize::from(h);
    let mut history_cost = vec![0u32; n_cells];
    let mut routes: Vec<Option<Vec<(Pos, Dir, bool)>>> = vec![None; nets.len()];
    let mut endpoints: Vec<Option<NetEndpoint>> = Vec::with_capacity(nets.len());

    for net in nets {
        let (Some(sp), Some(dp)) = (
            placements.get(net.src).and_then(|p| *p),
            placements.get(net.dst).and_then(|p| *p),
        ) else {
            endpoints.push(None);
            continue;
        };
        let src_out = find_port_tile(
            catalog,
            nodes[net.src].kind,
            world.scale,
            sp,
            PortIo::Out,
            w,
            h,
        );
        let dst_in = find_port_tile(
            catalog,
            nodes[net.dst].kind,
            world.scale,
            dp,
            PortIo::In,
            w,
            h,
        );
        match (src_out, dst_in) {
            (Some((start, src_dir)), Some((goal, dst_dir))) => endpoints.push(Some(NetEndpoint {
                start,
                src_dir,
                goal,
                dst_dir,
                item: net.item,
            })),
            _ => endpoints.push(None),
        }
    }

    let belt_tier = match catalog.item(belt_item).placeable {
        Some(crate::factory::catalog::PlaceableKind::Belt(t)) => t,
        _ => 1,
    };

    // Up to 8 negotiated-congestion rip-up/reroute iterations.
    for _iter in 0..8 {
        let mut usage: FxHashMap<Pos, Vec<(usize, ItemId)>> = FxHashMap::default();
        for (ni, route_opt) in routes.iter().enumerate() {
            if let (Some(path), Some(ep)) = (route_opt, endpoints[ni]) {
                for &(p, _, is_tunnel_span) in path {
                    if !is_tunnel_span {
                        usage.entry(p).or_default().push((ni, ep.item));
                    }
                }
            }
        }

        let mut any_conflict = false;
        let mut to_reroute = Vec::new();
        for (ni, ep_opt) in endpoints.iter().enumerate() {
            if ep_opt.is_none() {
                continue;
            }
            let needs_route = match &routes[ni] {
                None => true,
                Some(path) => path.iter().any(|&(p, _, span)| {
                    !span
                        && usage.get(&p).is_some_and(|users| {
                            let my_item = ep_opt.map(|e| e.item);
                            users
                                .iter()
                                .any(|&(other, oit)| other != ni && Some(oit) != my_item)
                        })
                }),
            };
            if needs_route {
                to_reroute.push(ni);
            }
        }

        if to_reroute.is_empty() {
            break;
        }

        for (&pos, users) in &usage {
            let distinct_items = users.iter().map(|&(_, it)| it).collect::<Vec<_>>();
            if distinct_items.len() > 1
                && distinct_items.iter().any(|&it| it != distinct_items[0])
                && let Some(idx) = world.idx(pos)
            {
                history_cost[idx] = history_cost[idx].saturating_add(30);
                any_conflict = true;
            }
        }

        for ni in to_reroute {
            let Some(ep) = endpoints[ni] else {
                continue;
            };
            routes[ni] = astar_belt(
                w,
                h,
                ep.start,
                ep.src_dir,
                ep.goal,
                ep.dst_dir,
                ep.item,
                blocked,
                &history_cost,
                &usage,
                ni,
            );
        }

        if !any_conflict
            && routes
                .iter()
                .enumerate()
                .all(|(i, r)| endpoints[i].is_none() || r.is_some())
        {
            break;
        }
    }

    // Materialize conflict-free belt & tunnel ghosts in exact upstream->downstream path order.
    let mut ghosts: Vec<(Pos, GhostOp)> = Vec::new();
    let mut seen: std::collections::BTreeSet<Pos> = std::collections::BTreeSet::new();
    let mut routed = 0usize;
    let mut deferred = 0usize;

    for (ni, route_opt) in routes.iter().enumerate() {
        if endpoints[ni].is_none() {
            deferred += 1;
            continue;
        }
        let Some(path) = route_opt else {
            deferred += 1;
            continue;
        };
        routed += 1;
        let mut i = 0usize;
        while i < path.len() {
            let (pos, dir, is_span) = path[i];
            if is_span {
                i += 1;
                continue;
            }
            // Check if next step enters an underground tunnel span.
            if i + 2 < path.len() && path[i + 1].2 {
                let mut exit_i = i + 1;
                while exit_i < path.len() && path[exit_i].2 {
                    exit_i += 1;
                }
                if exit_i < path.len() {
                    let span = pos.manhattan(path[exit_i].0).min(6) as u8;
                    if seen.insert(pos) {
                        ghosts.push((
                            pos,
                            GhostOp::BuildTunnel {
                                dir,
                                role: TunnelRole::Entry,
                                span,
                            },
                        ));
                    }
                    if seen.insert(path[exit_i].0) {
                        ghosts.push((
                            path[exit_i].0,
                            GhostOp::BuildTunnel {
                                dir,
                                role: TunnelRole::Exit,
                                span,
                            },
                        ));
                    }
                    i = exit_i + 1;
                    continue;
                }
            }
            if seen.insert(pos) {
                ghosts.push((
                    pos,
                    GhostOp::BuildBelt {
                        dir,
                        tier: belt_tier,
                        backing_item: belt_item,
                    },
                ));
            }
            i += 1;
        }
    }

    (ghosts, routed, deferred)
}

#[allow(clippy::too_many_arguments)]
fn astar_belt(
    w: u16,
    h: u16,
    start: Pos,
    src_dir: Dir,
    goal: Pos,
    dst_dir: Dir,
    item: ItemId,
    blocked: &[bool],
    history_cost: &[u32],
    usage: &FxHashMap<Pos, Vec<(usize, ItemId)>>,
    net_idx: usize,
) -> Option<Vec<(Pos, Dir, bool)>> {
    let idx_of = |p: Pos| usize::from(p.y) * usize::from(w) + usize::from(p.x);
    if blocked.get(idx_of(start)).copied().unwrap_or(true)
        || blocked.get(idx_of(goal)).copied().unwrap_or(true)
    {
        return None;
    }

    let mut heap: BinaryHeap<Reverse<(u32, Pos, Dir)>> = BinaryHeap::new();
    let mut g_score: FxHashMap<(Pos, Dir), u32> = FxHashMap::default();
    let mut came_from: FxHashMap<(Pos, Dir), ((Pos, Dir), bool)> = FxHashMap::default();

    // Start tile must never point back into the upstream machine's Out port!
    let forbidden_start = src_dir.opposite();
    let required_goal_dir = dst_dir.opposite();

    for d in Dir::ALL {
        if d == forbidden_start {
            continue;
        }
        let h_est = u32::from(start.manhattan(goal)) * 10;
        g_score.insert((start, d), 0);
        heap.push(Reverse((h_est, start, d)));
    }

    let mut expansions = 0u32;
    let mut goal_state: Option<(Pos, Dir)> = None;

    while let Some(Reverse((_, cur, cur_dir))) = heap.pop() {
        if cur == goal {
            // Re-orient the final tile strictly into `required_goal_dir` so items
            // always enter the consumer's In port cleanly!
            goal_state = Some((cur, cur_dir));
            break;
        }
        expansions += 1;
        if expansions > 4_000 {
            break;
        }
        let cur_g = g_score.get(&(cur, cur_dir)).copied().unwrap_or(u32::MAX);

        for ndir in Dir::ALL {
            if ndir == cur_dir.opposite() {
                continue;
            }
            let Some(np) = cur.step(ndir, w, h) else {
                continue;
            };
            let nidx = idx_of(np);
            let turn_cost = if ndir == cur_dir { 10 } else { 16 };

            if !blocked[nidx] {
                let mut step_cost = turn_cost + history_cost[nidx];
                if let Some(users) = usage.get(&np) {
                    let same_item = users.iter().any(|&(o, it)| o != net_idx && it == item);
                    let diff_item = users.iter().any(|&(o, it)| o != net_idx && it != item);
                    if same_item && !diff_item {
                        step_cost = 2; // emergent main-bus tap!
                    } else if diff_item {
                        step_cost += 40;
                    }
                }
                let cand_g = cur_g.saturating_add(step_cost);
                if cand_g < g_score.get(&(np, ndir)).copied().unwrap_or(u32::MAX) {
                    g_score.insert((np, ndir), cand_g);
                    came_from.insert((np, ndir), ((cur, cur_dir), false));
                    let f = cand_g + u32::from(np.manhattan(goal)) * 10;
                    heap.push(Reverse((f, np, ndir)));
                }
            } else if ndir == cur_dir {
                // Attempt underground tunnel hop of span 2..=6 over blocked obstacles.
                let mut probe = np;
                for span in 2u8..=6 {
                    let Some(land) = probe.step(ndir, w, h) else {
                        break;
                    };
                    probe = land;
                    let lidx = idx_of(land);
                    if !blocked[lidx] {
                        let hop_cost = 40 + u32::from(span) * 5 + history_cost[lidx];
                        let cand_g = cur_g.saturating_add(hop_cost);
                        if cand_g < g_score.get(&(land, ndir)).copied().unwrap_or(u32::MAX) {
                            g_score.insert((land, ndir), cand_g);
                            came_from.insert((land, ndir), ((cur, cur_dir), true));
                            let f = cand_g + u32::from(land.manhattan(goal)) * 10;
                            heap.push(Reverse((f, land, ndir)));
                        }
                        break;
                    }
                }
            }
        }
    }

    let mut cur = goal_state?;
    // Final belt tile at `goal` ALWAYS points into the destination In port (`required_goal_dir`).
    let mut rev_path: Vec<(Pos, Dir, bool)> = vec![(cur.0, required_goal_dir, false)];
    while cur.0 != start {
        let &(prev, was_tunnel) = came_from.get(&cur)?;
        if was_tunnel {
            // Insert intermediate underground span markers so materializer emits Entry/Exit.
            let mut p = prev.0;
            let mut spans = Vec::new();
            while let Some(step) = p.step(cur.1, w, h) {
                if step == cur.0 {
                    break;
                }
                spans.push((step, cur.1, true));
                p = step;
            }
            for s in spans.into_iter().rev() {
                rev_path.push(s);
            }
        }
        let step_dir = if prev.0 == start && cur.1 == forbidden_start {
            src_dir
        } else {
            cur.1
        };
        rev_path.push((prev.0, step_dir, false));
        cur = prev;
    }
    rev_path.reverse();
    Some(rev_path)
}

/// Re-route underfloor kinetic shafts for all currently placed machines (used by
/// `Director` self-healing if a kinetic machine ever becomes disconnected from generators).
pub fn repair_disconnected_kinetics(catalog: &Catalog, world: &mut World) -> usize {
    let mut nodes = Vec::new();
    let mut placements = Vec::new();
    for m in world.machines.values() {
        let def = catalog.machine(m.kind);
        if def.power_draw_su > 0 || matches!(def.behavior, MachineBehavior::Generator { .. }) {
            nodes.push(PlannedNode {
                kind: m.kind,
                recipe: m.recipe,
                target_ore: m.target_ore,
                layer: 0,
            });
            placements.push(Some(m.pos));
        }
    }
    world.prune_ghost_order();
    let prev_existing = world.total_ghosts();
    world.chalk_revealed = world.chalk_revealed.min(prev_existing as u16);
    let (shafts, drives) = route_kinetic_shafts(catalog, world, &nodes, &placements);
    emit_kinetic_shaft_ghosts(world, shafts, &drives)
}

fn emit_kinetic_shaft_ghosts(
    world: &mut World,
    shaft_ghosts: Vec<(Pos, (bool, bool))>,
    drive_cells: &std::collections::BTreeSet<Pos>,
) -> usize {
    let mut emitted = 0usize;
    for (pos, (horiz, vert)) in shaft_ghosts {
        if shaft_cell_forbidden(world, pos) || drive_cells.contains(&pos) {
            continue;
        }
        match world.cell_mut(pos).map(|c| &mut c.kinetic) {
            Some(KineticTile::Shaft {
                horiz: eh,
                vert: ev,
                ..
            }) => {
                // Merge axes on existing shaft junctions in-place (zero extra item!).
                *eh |= horiz;
                *ev |= vert;
            }
            Some(KineticTile::None) => {
                if let Some(GhostOp::BuildShaft {
                    horiz: gh,
                    vert: gv,
                }) = world.kinetic_ghosts.get_mut(&pos)
                {
                    *gh |= horiz;
                    *gv |= vert;
                } else {
                    world
                        .kinetic_ghosts
                        .insert(pos, GhostOp::BuildShaft { horiz, vert });
                    world.record_ghost_pos(pos);
                    emitted += 1;
                }
            }
            _ => {}
        }
    }
    emitted
}

fn shaft_cell_forbidden(world: &World, p: Pos) -> bool {
    let (eff_w, eff_h) = world.active_bounds();
    p.y == 0
        || p.x >= eff_w
        || p.y >= eff_h
        || world.zones.living.contains(p)
        || world.zones.hud.is_some_and(|bl| bl.contains(p))
        || matches!(world.cell(p).map(|c| c.surface), Some(SurfaceTile::Water))
}

fn machine_footprint_hits_ghosts_or_zones(
    catalog: &Catalog,
    world: &World,
    kind: MachineId,
    pos: Pos,
) -> bool {
    let sz = catalog.machine(kind).effective_size(world.scale);
    let cand = Rect::new(pos.x, pos.y, u16::from(sz.0), u16::from(sz.1));
    let (eff_w, eff_h) = world.active_bounds();
    if cand.right() > eff_w || cand.bottom() > eff_h {
        return true;
    }
    if rects_overlap(cand, world.zones.living)
        || rects_overlap(cand, world.zones.grove)
        || world.zones.hud.is_some_and(|bl| rects_overlap(cand, bl))
    {
        return true;
    }
    world.ghosts.iter().any(|(&gp, g)| match g {
        GhostOp::BuildMachine { kind: gk, .. } => {
            let gsz = catalog.machine(*gk).effective_size(world.scale);
            rects_overlap(
                cand,
                Rect::new(gp.x, gp.y, u16::from(gsz.0), u16::from(gsz.1)),
            )
        }
        _ => false,
    })
}

type ShaftPlan = (Vec<(Pos, (bool, bool))>, std::collections::BTreeSet<Pos>);

/// Stage 3B (~65 LOC): Route underfloor `KineticTile` shafts connecting every
/// kinetic machine's exact declared `kinetic_port` (`rel`, `dir`) to the nearest
/// `Generator` `kinetic_port` (0% belt conflict, 0 off-by-one corner stubs!).
fn route_kinetic_shafts(
    catalog: &Catalog,
    world: &World,
    nodes: &[PlannedNode],
    placements: &[Option<Pos>],
) -> ShaftPlan {
    let mut shafts: BTreeMap<Pos, (bool, bool)> = BTreeMap::new();
    let mut order: Vec<Pos> = Vec::new();
    let mut push_shaft = |map: &mut BTreeMap<Pos, (bool, bool)>, p: Pos, h: bool, v: bool| {
        if !map.contains_key(&p) {
            order.push(p);
        }
        let e = map.entry(p).or_insert((false, false));
        e.0 |= h;
        e.1 |= v;
    };
    let mut drive_cells: std::collections::BTreeSet<Pos> = std::collections::BTreeSet::new();
    let mut gen_ports: Vec<(Pos, Dir)> = Vec::new();
    let mut cons_ports: Vec<(Pos, Dir)> = Vec::new();

    for (idx, pos_opt) in placements.iter().enumerate() {
        let Some(pos) = *pos_opt else { continue };
        let def = catalog.machine(nodes[idx].kind);
        let is_gen = matches!(def.behavior, MachineBehavior::Generator { .. });
        if is_gen || def.power_draw_su > 0 {
            let sz = def.effective_size(world.scale);
            for dy in 0..sz.1 {
                for dx in 0..sz.0 {
                    drive_cells.insert(Pos::new(pos.x + u16::from(dx), pos.y + u16::from(dy)));
                }
            }
            if let Some(kp) = def.effective_kinetic_port(world.scale) {
                let pcell = Pos::new(
                    pos.x.saturating_add(u16::from(kp.rel.0)),
                    pos.y.saturating_add(u16::from(kp.rel.1)),
                );
                if let Some(ext) = pcell.step(kp.dir, world.width, world.height) {
                    if is_gen {
                        gen_ports.push((ext, kp.dir));
                    } else {
                        cons_ports.push((ext, kp.dir));
                    }
                }
            }
        }
    }
    if gen_ports.is_empty() || cons_ports.is_empty() {
        return (Vec::new(), drive_cells);
    }

    // Seed targets ONLY with each generator's exact kinetic exit cell (never arbitrary corners!)
    // plus any already-built shaft cells on the floor.
    let mut targets: Vec<Pos> = Vec::new();
    for &(gext, gdir) in &gen_ports {
        if !shaft_cell_forbidden(world, gext) {
            let (h, v) = match gdir {
                Dir::North | Dir::South => (false, true),
                Dir::East | Dir::West => (true, false),
            };
            push_shaft(&mut shafts, gext, h, v);
            targets.push(gext);
        }
    }
    for y in 0..world.height {
        for x in 0..world.width {
            let p = Pos::new(x, y);
            if !shaft_cell_forbidden(world, p)
                && matches!(
                    world.cell(p).map(|c| c.kinetic),
                    Some(KineticTile::Shaft { .. })
                )
            {
                targets.push(p);
            }
        }
    }

    for (cext, cdir) in cons_ports {
        if shaft_cell_forbidden(world, cext) {
            continue;
        }
        // Stamp the consumer's exact entry tile with the axis connecting into its kinetic port!
        let (ch, cv) = match cdir {
            Dir::North | Dir::South => (false, true),
            Dir::East | Dir::West => (true, false),
        };
        push_shaft(&mut shafts, cext, ch, cv);
        let nearest = targets
            .iter()
            .copied()
            .min_by_key(|&t| t.manhattan(cext))
            .unwrap_or(cext);
        let will_move_x = cext.x != nearest.x;
        let will_move_y = cext.y != nearest.y;

        // Prefer horizontal-first L-bend unless it would pass through living / hud,
        // in which case route vertical-first around the obstacle.
        let horiz_first_hits_forbidden = {
            let mut hit = false;
            let mut p = cext;
            while p.x != nearest.x {
                p.x = if p.x < nearest.x { p.x + 1 } else { p.x - 1 };
                if shaft_cell_forbidden(world, p) {
                    hit = true;
                    break;
                }
            }
            while !hit && p.y != nearest.y {
                p.y = if p.y < nearest.y { p.y + 1 } else { p.y - 1 };
                if shaft_cell_forbidden(world, p) {
                    hit = true;
                    break;
                }
            }
            hit
        };

        let mut cur = cext;
        if !horiz_first_hits_forbidden {
            if will_move_x {
                push_shaft(&mut shafts, cur, true, false);
            }
            while cur.x != nearest.x {
                let next_x = if cur.x < nearest.x {
                    cur.x + 1
                } else {
                    cur.x - 1
                };
                cur = Pos::new(next_x, cur.y);
                if !shaft_cell_forbidden(world, cur) {
                    push_shaft(&mut shafts, cur, true, false);
                    targets.push(cur);
                }
            }
            if will_move_x && will_move_y && !shaft_cell_forbidden(world, cur) {
                push_shaft(&mut shafts, cur, true, true);
            }
            if will_move_y {
                push_shaft(&mut shafts, cur, false, true);
            }
            while cur.y != nearest.y {
                let next_y = if cur.y < nearest.y {
                    cur.y + 1
                } else {
                    cur.y - 1
                };
                cur = Pos::new(cur.x, next_y);
                if !shaft_cell_forbidden(world, cur) {
                    push_shaft(&mut shafts, cur, false, true);
                    targets.push(cur);
                }
            }
            if !drive_cells.contains(&nearest)
                && !shaft_cell_forbidden(world, nearest)
                && (will_move_x || will_move_y)
            {
                push_shaft(&mut shafts, nearest, !will_move_y, will_move_y);
            }
        } else {
            if will_move_y {
                push_shaft(&mut shafts, cur, false, true);
            }
            while cur.y != nearest.y {
                let next_y = if cur.y < nearest.y {
                    cur.y + 1
                } else {
                    cur.y - 1
                };
                cur = Pos::new(cur.x, next_y);
                if !shaft_cell_forbidden(world, cur) {
                    push_shaft(&mut shafts, cur, false, true);
                    targets.push(cur);
                }
            }
            if will_move_x && will_move_y && !shaft_cell_forbidden(world, cur) {
                push_shaft(&mut shafts, cur, true, true);
            }
            if will_move_x {
                push_shaft(&mut shafts, cur, true, false);
            }
            while cur.x != nearest.x {
                let next_x = if cur.x < nearest.x {
                    cur.x + 1
                } else {
                    cur.x - 1
                };
                cur = Pos::new(next_x, cur.y);
                if !shaft_cell_forbidden(world, cur) {
                    push_shaft(&mut shafts, cur, true, false);
                    targets.push(cur);
                }
            }
            if !drive_cells.contains(&nearest)
                && !shaft_cell_forbidden(world, nearest)
                && (will_move_x || will_move_y)
            {
                push_shaft(&mut shafts, nearest, will_move_x, !will_move_x);
            }
        }
        targets.push(cext);
    }

    let ordered: Vec<(Pos, (bool, bool))> = order
        .into_iter()
        .filter_map(|p| shafts.get(&p).copied().map(|axes| (p, axes)))
        .collect();
    (ordered, drive_cells)
}

fn find_port_tile(
    catalog: &Catalog,
    kind: MachineId,
    scale: GridScale,
    pos: Pos,
    want_io: PortIo,
    w: u16,
    h: u16,
) -> Option<(Pos, Dir)> {
    let def = catalog.machine(kind);
    def.effective_ports(scale)
        .iter()
        .find(|p| p.io == want_io || p.io == PortIo::Bidir)
        .and_then(|p| {
            let cell = Pos::new(
                pos.x.saturating_add(u16::from(p.rel.0)),
                pos.y.saturating_add(u16::from(p.rel.1)),
            );
            cell.step(p.dir, w, h).map(|ext| (ext, p.dir))
        })
}

fn mark_rect(grid: &mut [bool], w: u16, h: u16, r: Rect) {
    let x1 = r.right().min(w);
    let y1 = r.bottom().min(h);
    for y in r.y..y1 {
        for x in r.x..x1 {
            let idx = usize::from(y) * usize::from(w) + usize::from(x);
            if let Some(cell) = grid.get_mut(idx) {
                *cell = true;
            }
        }
    }
}

const fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}
