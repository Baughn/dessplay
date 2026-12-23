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

use crate::factory::catalog::{Catalog, Dir, ItemId, MachineBehavior, MachineId, PortIo, RecipeId};
use crate::factory::world::{
    Cell, GhostOp, KineticTile, Pos, Rect, SurfaceTile, TunnelRole, World, compute_zones,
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
        world.zones = compute_zones(catalog, target_w, target_h, world.room_tier);
        world.relocate_workbench_into_living(catalog);
        world.shrink_ticks = 0;
        return;
    }

    // Check if any placed non-workbench entity falls outside the shrunk viewport.
    let wb = catalog.starter_kit.workbench_machine;
    let clipped = world.machines.values().any(|m| {
        if m.kind == wb {
            return false;
        }
        let sz = catalog.machine(m.kind).size;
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
                let sz = catalog.machine(m.kind).size;
                if m.pos.x + u16::from(sz.0) > vw || m.pos.y + u16::from(sz.1) > vh {
                    to_evac.push(m.pos);
                }
            }
            for p in to_evac {
                world.ghosts.insert(p, GhostOp::DeconstructSurface);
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
    world.zones = compute_zones(catalog, world.width, world.height, world.room_tier);

    // Stage 1: Static SU pre-check + <=55% buildable area budget.
    enforce_su_and_area_budget(catalog, world, &mut nodes);

    // Stage 2: Reuse existing anchored machines & place remaining nodes by zone/layer.
    let placements = place_nodes(catalog, world, &nodes);

    // Build occupancy grid for Stage 3 routing.
    let w = world.width;
    let h = world.height;
    let mut blocked = vec![false; usize::from(w) * usize::from(h)];
    // Mark LivingZone & existing workbench blocked for surface belts.
    mark_rect(&mut blocked, w, h, world.zones.living);
    for m in world.machines.values() {
        let sz = catalog.machine(m.kind).size;
        mark_rect(
            &mut blocked,
            w,
            h,
            Rect::new(m.pos.x, m.pos.y, u16::from(sz.0), u16::from(sz.1)),
        );
    }
    for (idx, pos_opt) in placements.iter().enumerate() {
        if let Some(pos) = *pos_opt {
            let sz = catalog.machine(nodes[idx].kind).size;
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

    // Stage 4: Diff into world-owned ghosts (preserving already-built machines/tiles).
    let mut emitted = 0usize;
    for (idx, pos_opt) in placements.iter().enumerate() {
        let Some(pos) = *pos_opt else { continue };
        let node = &nodes[idx];
        let already_there = world
            .machines
            .values()
            .any(|m| m.pos == pos && m.kind == node.kind);
        if !already_there && world.can_place_machine(catalog, node.kind, pos) {
            world.ghosts.insert(
                pos,
                GhostOp::BuildMachine {
                    kind: node.kind,
                    recipe: node.recipe,
                    target_ore: node.target_ore,
                },
            );
            emitted += 1;
        }
    }

    for (pos, ghost) in belt_ghosts {
        let already_belt = matches!(
            world.cell(pos).map(|c| c.surface),
            Some(
                SurfaceTile::Belt { .. }
                    | SurfaceTile::Tunnel { .. }
                    | SurfaceTile::Splitter { .. }
            )
        );
        if !already_belt
            && matches!(world.cell(pos).map(|c| c.surface), Some(SurfaceTile::Empty))
            && !world.ghosts.contains_key(&pos)
        {
            world.ghosts.insert(pos, ghost);
            emitted += 1;
        }
    }

    emitted += emit_kinetic_shaft_ghosts(world, shaft_ghosts, &drive_cells);

    if emitted > 0 {
        world.chalk_revealed = world.chalk_revealed.min(world.total_ghosts() as u16);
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
    let total_area = u32::from(world.width) * u32::from(world.height);
    let living_area = u32::from(world.zones.living.w) * u32::from(world.zones.living.h);
    let max_cells = (total_area.saturating_sub(living_area) * 55) / 100;
    let mut used = 0u32;
    let mut keep = Vec::with_capacity(nodes.len());
    for n in nodes.drain(..) {
        let sz = catalog.machine(n.kind).size;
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

/// Stage 2: Reuse existing anchored machines, then place remaining nodes inside
/// their proportional zone/layer bands minimizing distance & alignment cost.
fn place_nodes(catalog: &Catalog, world: &World, nodes: &[PlannedNode]) -> Vec<Option<Pos>> {
    let mut result: Vec<Option<Pos>> = vec![None; nodes.len()];
    let mut claimed_existing: Vec<u32> = Vec::new();
    let mut occupied_rects: Vec<Rect> = vec![world.zones.living];

    // Anchor existing workbench and existing machines first.
    for m in world.machines.values() {
        let sz = catalog.machine(m.kind).size;
        occupied_rects.push(Rect::new(
            m.pos.x,
            m.pos.y,
            u16::from(sz.0),
            u16::from(sz.1),
        ));
    }

    // Pass 1: Huge existing_machine_reuse_bonus — match existing built machines 1:1.
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(m) = world.machines.values().find(|m| {
            m.kind == node.kind
                && !claimed_existing.contains(&m.uid)
                && (node.recipe.is_none() || m.recipe == node.recipe || m.recipe.is_none())
        }) {
            claimed_existing.push(m.uid);
            result[idx] = Some(m.pos);
        }
    }

    let max_layer = nodes.iter().map(|n| n.layer).max().unwrap_or(1).max(1);

    // Pass 2: Place new nodes into their proportional macro-zone & topological layer.
    for (idx, node) in nodes.iter().enumerate() {
        if result[idx].is_some() {
            continue;
        }
        let def = catalog.machine(node.kind);
        let fw = u16::from(def.size.0);
        let fh = u16::from(def.size.1);
        let zone = match def.behavior {
            MachineBehavior::Generator { .. } => world.zones.power_spine,
            MachineBehavior::ChatMiner { .. } => world.zones.west_frontier,
            MachineBehavior::DepotPort { .. } | MachineBehavior::Storage { .. } => {
                if world.zones.east_dock.h >= fh && world.zones.east_dock.w >= fw {
                    world.zones.east_dock
                } else {
                    world.zones.production
                }
            }
            MachineBehavior::Processor { .. } | MachineBehavior::Utility { .. } => {
                world.zones.production
            }
        };

        // Preferred X column from Sugiyama layer fraction across production zone.
        let pref_x = if matches!(def.behavior, MachineBehavior::Processor { .. }) {
            let span = zone.w.saturating_sub(fw + 2);
            zone.x + 1 + (span * u16::from(node.layer)) / u16::from(max_layer)
        } else {
            zone.x
        };
        let pref_y = zone.y + 1;

        let mut best: Option<(u32, Pos)> = None;
        let x_start = zone.x.min(world.width.saturating_sub(fw));
        let x_end = zone.right().min(world.width).saturating_sub(fw);
        let y_start = zone.y.min(world.height.saturating_sub(fh));
        let y_end = zone.bottom().min(world.height).saturating_sub(fh);

        for y in y_start..=y_end {
            for x in x_start..=x_end {
                // Maintain 1-cell clearance halo around processors/machines so belts can turn.
                let halo = Rect::new(x.saturating_sub(1), y.saturating_sub(1), fw + 2, fh + 2);
                if occupied_rects.iter().any(|r| rects_overlap(*r, halo)) {
                    continue;
                }
                let dist = u32::from(x.abs_diff(pref_x)) * 3 + u32::from(y.abs_diff(pref_y)) * 2;
                // Row-snapping bonus makes factories align into tidy horizontal lanes.
                let align_penalty = if y % 3 == 1 { 0 } else { 4 };
                let score = dist + align_penalty;
                if best.is_none_or(|(bs, _)| score < bs) {
                    best = Some((score, Pos::new(x, y)));
                }
            }
        }

        // Fallback anywhere on floor if zone was tight (e.g. 45x24).
        if best.is_none() {
            'outer: for y in 1..world.height.saturating_sub(fh) {
                for x in 1..world.width.saturating_sub(fw) {
                    let cand = Rect::new(x, y, fw, fh);
                    if !occupied_rects.iter().any(|r| rects_overlap(*r, cand)) {
                        best = Some((0, Pos::new(x, y)));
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

/// Stage 3A: Negotiated-congestion A* belt router (Pathfinder Lite, `<= 8` rip-up passes).
fn route_surface_nets(
    catalog: &Catalog,
    world: &World,
    nodes: &[PlannedNode],
    placements: &[Option<Pos>],
    nets: &[PlannedNet],
    blocked: &[bool],
    belt_item: ItemId,
) -> (BTreeMap<Pos, GhostOp>, usize, usize) {
    let w = world.width;
    let h = world.height;
    let n_cells = usize::from(w) * usize::from(h);
    let mut history_cost = vec![0u32; n_cells];
    let mut routes: Vec<Option<Vec<(Pos, Dir, bool)>>> = vec![None; nets.len()];
    let mut endpoints: Vec<Option<(Pos, Pos, ItemId)>> = Vec::with_capacity(nets.len());

    for net in nets {
        let (Some(sp), Some(dp)) = (
            placements.get(net.src).and_then(|p| *p),
            placements.get(net.dst).and_then(|p| *p),
        ) else {
            endpoints.push(None);
            continue;
        };
        let src_out = find_port_tile(catalog, nodes[net.src].kind, sp, PortIo::Out, w, h);
        let dst_in = find_port_tile(catalog, nodes[net.dst].kind, dp, PortIo::In, w, h);
        match (src_out, dst_in) {
            (Some(s), Some(d)) => endpoints.push(Some((s, d, net.item))),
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
            if let (Some(path), Some((_, _, item))) = (route_opt, endpoints[ni]) {
                for &(p, _, is_tunnel_span) in path {
                    if !is_tunnel_span {
                        usage.entry(p).or_default().push((ni, item));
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
                            let my_item = ep_opt.map(|e| e.2);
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
            let Some((start, goal, item)) = endpoints[ni] else {
                continue;
            };
            routes[ni] = astar_belt(w, h, start, goal, item, blocked, &history_cost, &usage, ni);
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

    // Materialize conflict-free belt & tunnel ghosts.
    let mut ghosts: BTreeMap<Pos, GhostOp> = BTreeMap::new();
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
                    ghosts.insert(
                        pos,
                        GhostOp::BuildTunnel {
                            dir,
                            role: TunnelRole::Entry,
                            span,
                        },
                    );
                    ghosts.insert(
                        path[exit_i].0,
                        GhostOp::BuildTunnel {
                            dir,
                            role: TunnelRole::Exit,
                            span,
                        },
                    );
                    i = exit_i + 1;
                    continue;
                }
            }
            ghosts.entry(pos).or_insert(GhostOp::BuildBelt {
                dir,
                tier: belt_tier,
                backing_item: belt_item,
            });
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
    goal: Pos,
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

    for d in Dir::ALL {
        let h_est = u32::from(start.manhattan(goal)) * 10;
        g_score.insert((start, d), 0);
        heap.push(Reverse((h_est, start, d)));
    }

    let mut expansions = 0u32;
    let mut goal_state: Option<(Pos, Dir)> = None;

    while let Some(Reverse((_, cur, cur_dir))) = heap.pop() {
        if cur == goal {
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
    let mut rev_path: Vec<(Pos, Dir, bool)> = vec![(cur.0, cur.1, false)];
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
        rev_path.push((prev.0, cur.1, false));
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
    let (shafts, drives) = route_kinetic_shafts(catalog, world, &nodes, &placements);
    emit_kinetic_shaft_ghosts(world, shafts, &drives)
}

fn emit_kinetic_shaft_ghosts(
    world: &mut World,
    shaft_ghosts: BTreeMap<Pos, (bool, bool)>,
    drive_cells: &std::collections::BTreeSet<Pos>,
) -> usize {
    let mut emitted = 0usize;
    for (pos, (horiz, vert)) in shaft_ghosts {
        if drive_cells.contains(&pos) {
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
                    emitted += 1;
                }
            }
            _ => {}
        }
    }
    emitted
}

/// Stage 3B (~60 LOC): Route underfloor `KineticTile` shafts connecting every
/// kinetic machine to the nearest planned/existing `Generator` (0% belt conflict!),
/// setting both `horiz` and `vert` on L-bend corners and merging into existing shafts.
fn route_kinetic_shafts(
    catalog: &Catalog,
    world: &World,
    nodes: &[PlannedNode],
    placements: &[Option<Pos>],
) -> (BTreeMap<Pos, (bool, bool)>, std::collections::BTreeSet<Pos>) {
    let mut shafts: BTreeMap<Pos, (bool, bool)> = BTreeMap::new();
    let mut drive_cells: std::collections::BTreeSet<Pos> = std::collections::BTreeSet::new();
    let mut generators: Vec<Pos> = Vec::new();
    let mut consumers: Vec<Pos> = Vec::new();

    for (idx, pos_opt) in placements.iter().enumerate() {
        let Some(pos) = *pos_opt else { continue };
        let def = catalog.machine(nodes[idx].kind);
        let is_gen = matches!(def.behavior, MachineBehavior::Generator { .. });
        if is_gen || def.power_draw_su > 0 {
            for dy in 0..def.size.1 {
                for dx in 0..def.size.0 {
                    let p = Pos::new(pos.x + u16::from(dx), pos.y + u16::from(dy));
                    drive_cells.insert(p);
                    if is_gen {
                        generators.push(p);
                    }
                }
            }
            if !is_gen {
                consumers.push(pos);
            }
        }
    }
    if generators.is_empty() || consumers.is_empty() {
        return (shafts, drive_cells);
    }

    // Seed targets with all generator footprint cells plus any existing built shafts
    // already on a powered network so new consumers tap cleanly into the live trunk.
    let mut targets = generators;
    for y in 0..world.height {
        for x in 0..world.width {
            let p = Pos::new(x, y);
            if matches!(
                world.cell(p).map(|c| c.kinetic),
                Some(KineticTile::Shaft { .. })
            ) {
                targets.push(p);
            }
        }
    }

    for cpos in consumers {
        let nearest = targets
            .iter()
            .copied()
            .min_by_key(|&t| t.manhattan(cpos))
            .unwrap_or(cpos);
        let mut cur = cpos;
        let will_move_x = cur.x != nearest.x;
        let will_move_y = cur.y != nearest.y;

        // Walk horizontally first (crossing freely under belts!).
        while cur.x != nearest.x {
            let next_x = if cur.x < nearest.x {
                cur.x + 1
            } else {
                cur.x - 1
            };
            cur = Pos::new(next_x, cur.y);
            if !world.zones.living.contains(cur) {
                let e = shafts.entry(cur).or_insert((false, false));
                e.0 = true;
                targets.push(cur);
            }
        }
        // Mark the L-bend corner with BOTH horiz and vert so it renders cleanly as a junction!
        if will_move_x && will_move_y && !world.zones.living.contains(cur) {
            let e = shafts.entry(cur).or_insert((false, false));
            e.0 = true;
            e.1 = true;
        }
        // Walk vertically to target.
        while cur.y != nearest.y {
            let next_y = if cur.y < nearest.y {
                cur.y + 1
            } else {
                cur.y - 1
            };
            cur = Pos::new(cur.x, next_y);
            if !world.zones.living.contains(cur) {
                let e = shafts.entry(cur).or_insert((false, false));
                e.1 = true;
                targets.push(cur);
            }
        }
        // Also merge incoming axis at the joined `nearest` shaft tile if it's a shaft.
        if !drive_cells.contains(&nearest)
            && !world.zones.living.contains(nearest)
            && (will_move_x || will_move_y)
        {
            let e = shafts.entry(nearest).or_insert((false, false));
            if will_move_y {
                e.1 = true;
            } else {
                e.0 = true;
            }
        }
    }

    (shafts, drive_cells)
}

fn find_port_tile(
    catalog: &Catalog,
    kind: MachineId,
    pos: Pos,
    want_io: PortIo,
    w: u16,
    h: u16,
) -> Option<Pos> {
    let def = catalog.machine(kind);
    def.ports
        .iter()
        .find(|p| p.io == want_io || p.io == PortIo::Bidir)
        .and_then(|p| {
            let cell = Pos::new(
                pos.x.saturating_add(u16::from(p.rel.0)),
                pos.y.saturating_add(u16::from(p.rel.1)),
            );
            cell.step(p.dir, w, h)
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
