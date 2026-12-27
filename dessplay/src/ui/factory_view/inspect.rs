//! Mouse-hover map inspection for Houseguest v2 ("Isako's Workshop").
//!
//! Pure, read-only hit-tester turning any terminal cell inside the workshop
//! canvas into a rich [`InspectCard`] (status, recipe, inventory, or flavor
//! note) for every worker, machine, Living Space prop, blueprint ghost, belt,
//! shaft, tree, pond, river, bench, rock, bush, and ground tile.

use std::collections::BTreeMap;

use tuirealm::ratatui::layout::{Position, Rect};

use crate::factory::brain::{POCKET_ITEMS, POCKET_KINDS, Pastime, Task, Worker, WorkerKind};
use crate::factory::catalog::{
    Catalog, Dir, GridScale, ItemId, LivingSlot, MachineBehavior, MojoTier,
};
use crate::factory::world::{
    BENCH_WIDTH, GhostOp, GroundTile, KineticTile, MachineInstance, Pos, SurfaceTile, TunnelRole,
};
use crate::factory::{FactorySim, SimOutput};

/// Structured hover tooltip content for one inspected map object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InspectCard {
    /// Short bold header (e.g. `"Burner Smelter"`, `"Timber Tree"`, `"Isako"`).
    pub title: String,
    /// Optional compact status badge on the title line (e.g. `"CRAFTING"`, `"MATURE"`).
    pub badge: Option<String>,
    /// Concise detail / inventory / flavor lines (plain single-width text).
    pub lines: Vec<String>,
    /// Hovered screen cell `(col, row)` used to position the floating card cleanly.
    pub anchor: (u16, u16),
    /// True if hovering inside the Living Space (when pixel Kitty graphics are active,
    /// the renderer places the card outside the Kitty image rect so it stays crisp).
    pub in_living: bool,
}

/// Inspect whatever is visible at terminal screen coordinate `(sx, sy)` inside `canvas`.
///
/// Returns `None` when outside `canvas`, inside a focused punch-through pane, or
/// over the HUD / footer bars.
pub(crate) fn inspect_at(
    sim: &FactorySim,
    out: &SimOutput,
    screen_pos: (u16, u16),
    canvas: Rect,
    focus_punch: Option<Rect>,
    footer_h: u16,
    pixel_living_active: bool,
) -> Option<InspectCard> {
    let (sx, sy) = screen_pos;
    if !canvas.contains(Position::new(sx, sy)) {
        return None;
    }
    if let Some(punch) = focus_punch
        && punch.contains(Position::new(sx, sy))
    {
        return None;
    }

    let lx = sx.saturating_sub(canvas.left());
    let ly = sy.saturating_sub(canvas.top());
    let p = Pos::new(lx, ly);

    // 1. Header bar (`row 0`): show full macro project BOM & workshop overview.
    if ly == 0 {
        return Some(inspect_header(sim, out, screen_pos));
    }

    // Never cover the bottom bark/action/comms footer or bottom-right HUD panels.
    let map_bottom = canvas.height.saturating_sub(footer_h);
    if ly >= map_bottom {
        return None;
    }
    if out.zones.hud.is_some_and(|hud| hud.contains(p)) {
        return None;
    }

    let in_living = out.zones.living.contains(p);

    // 2. Workers (Isako first, then Mojos).
    if let Some(card) = hit_worker(sim, out, p, screen_pos, in_living, pixel_living_active) {
        return Some(card);
    }

    // 3. Living Space (hatch, props, workbench, floorboards / dirt floor).
    if in_living {
        return Some(inspect_living(sim, out, p, screen_pos, pixel_living_active));
    }

    // 4. Placed machines (full footprint).
    if let Some(SurfaceTile::MachinePart { machine_uid, .. }) = sim.world.cell(p).map(|c| c.surface)
        && let Some(machine) = sim.world.machines.get(&machine_uid)
    {
        return Some(inspect_machine(sim, machine, screen_pos, false));
    }

    // 5. Revealed chalk blueprint ghosts (including multi-tile footprints).
    if let Some(card) = hit_ghost(sim, p, screen_pos) {
        return Some(card);
    }

    // 6. Surface logistics, piles, and trees (including overhanging Spacious canopy!).
    if let Some(cell) = sim.world.cell(p) {
        match cell.surface {
            SurfaceTile::Belt {
                dir, tier, item, ..
            } => {
                let name = if tier >= 3 {
                    "Express Belt"
                } else {
                    "Andesite Belt"
                };
                let arrow = dir_label(dir);
                let carry = match item {
                    Some((id, _)) => format!("Carrying: {}", sim.catalog.item(id).name),
                    None => "Empty".to_string(),
                };
                return Some(InspectCard {
                    title: name.to_string(),
                    badge: Some(arrow.to_string()),
                    lines: vec![
                        carry,
                        "Moves items automatically so Isako doesn't have to.".to_string(),
                    ],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Splitter {
                dir, filter, item, ..
            } => {
                let mode = match filter {
                    Some(id) => format!("Filter: {}", sim.catalog.item(id).name),
                    None => "Mode: round-robin split".to_string(),
                };
                let carry = match item {
                    Some((id, _)) => format!("Carrying: {}", sim.catalog.item(id).name),
                    None => "Empty".to_string(),
                };
                return Some(InspectCard {
                    title: "Splitter".to_string(),
                    badge: Some(dir_label(dir).to_string()),
                    lines: vec![mode, carry],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Tunnel {
                dir,
                role,
                span,
                item,
                ..
            } => {
                let kind = match role {
                    TunnelRole::Entry => "Entry",
                    TunnelRole::Exit => "Exit",
                };
                let carry = match item {
                    Some((id, _)) => format!("Carrying: {}", sim.catalog.item(id).name),
                    None => "Empty".to_string(),
                };
                return Some(InspectCard {
                    title: format!("Belt Tunnel ({kind})"),
                    badge: Some(format!("{} · {span}t", dir_label(dir))),
                    lines: vec![carry, "Ducks belt cargo under crossing lines.".to_string()],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::FloorPile { item, count } => {
                let def = sim.catalog.item(item);
                let is_heap = sim.world.coal_heap == Some(p);
                let title = if is_heap {
                    "Coal Heap".to_string()
                } else {
                    format!("Floor Pile: {}", def.name)
                };
                let note = if is_heap {
                    "Left by the chat for the Mojos to stoke furnaces."
                } else {
                    "Temporary overflow stash waiting to be tidied away."
                };
                return Some(InspectCard {
                    title,
                    badge: Some(format!("{count}/32")),
                    lines: vec![format!("Contains: {} x{count}", def.name), note.to_string()],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Tree { stage, .. } => {
                return Some(inspect_tree(sim, p, stage, screen_pos));
            }
            SurfaceTile::Pond { fish } => {
                return Some(InspectCard {
                    title: "Quiet Pond".to_string(),
                    badge: fish.then(|| "FISH".to_string()),
                    lines: vec![
                        "Calm water ringed with reeds. Fish dart beneath the ripples.".to_string(),
                        "Isako casts a line here on breaks (catch and release).".to_string(),
                    ],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Water => {
                return Some(InspectCard {
                    title: "Workshop River".to_string(),
                    badge: None,
                    lines: vec![
                        "Cold flowing water. Blocks foot traffic until bridged.".to_string(),
                        "Good for a refreshing swim when the belts are humming.".to_string(),
                    ],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Bridge { .. } => {
                return Some(InspectCard {
                    title: "Wooden Bridge".to_string(),
                    badge: None,
                    lines: vec![
                        "Sturdy plank crossing over the river.".to_string(),
                        "Opens up the quiet far bank for trees and a bench.".to_string(),
                    ],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Bench { .. } => {
                return Some(InspectCard {
                    title: "Riverside Bench".to_string(),
                    badge: None,
                    lines: vec![
                        "A quiet wooden bench across the river.".to_string(),
                        "For reading books or staring into space.".to_string(),
                    ],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Flower { species, stage, .. } => {
                let stage_badge = match stage {
                    0 => "SPROUT",
                    1 => "BUD",
                    _ => "BLOOMING",
                };
                let summary = sim.world.flowerbed_summary();
                let mut lines = Vec::new();
                if cell.ground == GroundTile::Flowerbed {
                    lines.push(format!(
                        "Tended flowerbed · beauty {}% ({} varieties).",
                        summary.beauty, summary.species_count
                    ));
                } else {
                    lines.push("Stray bloom -- escaped outside the flowerbed.".to_string());
                }
                if summary.overcrowded {
                    lines.push("Needs thinning: one variety is crowding the others.".to_string());
                } else if summary.strays > 0 {
                    lines.push(format!(
                        "{} stray {} creeping into the grass.",
                        summary.strays,
                        if summary.strays == 1 {
                            "bloom"
                        } else {
                            "blooms"
                        }
                    ));
                } else {
                    lines.push("Being beside a tidy bed soothes Isako's beauty drive.".to_string());
                }
                return Some(InspectCard {
                    title: species.name().to_string(),
                    badge: Some(stage_badge.to_string()),
                    lines,
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Path => {
                return Some(InspectCard {
                    title: "Trodden Path".to_string(),
                    badge: None,
                    lines: vec![
                        "Worn dirt trail leading off the bridge.".to_string(),
                        "Open ground; machines or belts can build over it.".to_string(),
                    ],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Rock { boulder } => {
                let (title, yields) = if boulder {
                    (
                        "Iron-Bearing Boulder",
                        "Yields 8 Andesite + 2 Iron Ore when cleared.",
                    )
                } else {
                    ("Stone Outcrop", "Yields 3 Andesite when cleared.")
                };
                return Some(InspectCard {
                    title: title.to_string(),
                    badge: None,
                    lines: vec![yields.to_string()],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Bush => {
                return Some(InspectCard {
                    title: "Meadow Bush".to_string(),
                    badge: None,
                    lines: vec![
                        "Wild greenery along the workshop floor.".to_string(),
                        "Clears away cleanly if a machine needs the spot.".to_string(),
                    ],
                    anchor: screen_pos,
                    in_living: false,
                });
            }
            SurfaceTile::Empty | SurfaceTile::Grass | SurfaceTile::MachinePart { .. } => {}
        }

        // 7. Overhanging Spacious tree canopy (row `y + 1`, cols `x-1..=x+1`).
        if sim.grid_scale() == GridScale::Spacious
            && let Some(trunk_y) = p.y.checked_add(1)
        {
            for dx in [-1i32, 0, 1] {
                let Ok(tx) = u16::try_from(i32::from(p.x) + dx) else {
                    continue;
                };
                let tp = Pos::new(tx, trunk_y);
                if let Some(SurfaceTile::Tree { stage, .. }) = sim.world.cell(tp).map(|c| c.surface)
                    && ((stage >= 2) || (stage == 1 && dx == 0))
                {
                    return Some(inspect_tree(sim, tp, stage, screen_pos));
                }
            }
        }

        // 8. Underfloor kinetic shaft on open cell.
        if let KineticTile::Shaft { horiz, vert, .. } = cell.kinetic {
            let max_rpm = sim
                .world
                .networks
                .iter()
                .filter(|n| n.supply_su > 0 && !n.overstressed)
                .map(|n| n.rpm_tier)
                .max()
                .unwrap_or(0);
            let axis = match (horiz, vert) {
                (true, true) => "Cross-junction",
                (true, false) => "East-West",
                (false, true) => "North-South",
                (false, false) => "Coupling",
            };
            let badge = if max_rpm > 0 {
                format!("RPM {max_rpm}")
            } else {
                "IDLE".to_string()
            };
            return Some(InspectCard {
                title: "Underfloor Kinetic Shaft".to_string(),
                badge: Some(badge),
                lines: vec![
                    format!("Axis: {axis}"),
                    "Carries torque under belts with zero tangles.".to_string(),
                ],
                anchor: screen_pos,
                in_living: false,
            });
        }

        // 9. Background ground cover everywhere on the outdoor pane.
        if cell.ground == GroundTile::Flowerbed {
            let summary = sim.world.flowerbed_summary();
            let badge = if summary.planted == 0 {
                "BARE".to_string()
            } else if sim.world.flowerbed_work().is_some() {
                format!("{}% · NEEDS CARE", summary.beauty)
            } else {
                format!("{}% · IN ORDER", summary.beauty)
            };
            return Some(InspectCard {
                title: "Flowerbed".to_string(),
                badge: Some(badge),
                lines: vec![
                    format!(
                        "Tilled soil on the southwest bank ({}/{} planted, {} varieties).",
                        summary.planted, summary.bed_tiles, summary.species_count
                    ),
                    "Sown with cheap flower seeds; blooms slowly spread if left untended."
                        .to_string(),
                ],
                anchor: screen_pos,
                in_living: false,
            });
        }
        let (title, desc) = match cell.ground {
            GroundTile::Wildflower => (
                "Wildflowers",
                "Small blossoms in the grass. Clears cleanly when built on.",
            ),
            GroundTile::Reed => (
                "Waterfront Reeds",
                "Tall rushes swaying along the water's edge.",
            ),
            GroundTile::Meadow => (
                "Meadow Turf",
                "Soft grass around the workshop. Open ground for building.",
            ),
            GroundTile::Moss => (
                "Mossy Ground",
                "Damp mossy earth near the water and timber grove.",
            ),
            GroundTile::Pebble => (
                "Gravelly Earth",
                "Loose pebbles along the workshop floor. Open ground.",
            ),
            GroundTile::Dirt | GroundTile::Flowerbed => (
                "Workshop Earth",
                "Open ground ready for machines, belts, or trees.",
            ),
        };
        return Some(InspectCard {
            title: title.to_string(),
            badge: None,
            lines: vec![desc.to_string()],
            anchor: screen_pos,
            in_living: false,
        });
    }

    None
}

fn inspect_header(sim: &FactorySim, out: &SimOutput, anchor: (u16, u16)) -> InspectCard {
    let mut lines = Vec::new();
    let badge = if out.telemetry.any_overstressed {
        Some("OVERSTRESSED".to_string())
    } else if out.telemetry.total_supply_su > 0 {
        Some(format!(
            "{}/{} SU",
            out.telemetry.total_demand_su, out.telemetry.total_supply_su
        ))
    } else {
        Some("NO POWER".to_string())
    };
    if let Some(escrow) = &sim.world.macro_project {
        let ms = sim.catalog.milestone(escrow.milestone);
        let pct = escrow.progress_bps() / 100;
        lines.push(format!("Project: {} ({pct}%)", ms.name));
        for (&id, &req) in &escrow.required {
            let done = escrow.delivered.get(&id).copied().unwrap_or(0);
            lines.push(format!("  {}: {done}/{req}", sim.catalog.item(id).name));
        }
    } else {
        lines.push(format!("Goal: {}", out.telemetry.goal));
    }
    let room_name = sim
        .catalog
        .room_tiers
        .iter()
        .find(|r| r.tier == out.telemetry.room_tier)
        .map_or("Alcove", |r| r.name.as_str());
    let buff = sim
        .world
        .active_provision_name
        .as_deref()
        .map(|n| format!(" · {n}"))
        .unwrap_or_default();
    lines.push(format!(
        "{room_name} · Mojos: {:?}{buff}",
        out.telemetry.mojo_tier
    ));
    InspectCard {
        title: "Isako's Workshop".to_string(),
        badge,
        lines,
        anchor,
        in_living: false,
    }
}

fn inspect_tree(sim: &FactorySim, trunk: Pos, stage: u8, anchor: (u16, u16)) -> InspectCard {
    let (title, badge, line1, line2) = match stage {
        0 => (
            "Tree Sprout",
            Some("SPROUT".to_string()),
            "Planted from a chat period ('.').",
            Some("Give it a moment to grow."),
        ),
        1 => (
            "Young Sapling",
            Some("GROWING".to_string()),
            "Almost tall enough for timber.",
            None,
        ),
        _ => (
            "Timber Tree",
            Some("MATURE".to_string()),
            "Planks-to-be. Also good for reading.",
            if sim.world.shade == Some(trunk) {
                Some("Occupied: Isako is relaxing in its shade.")
            } else {
                Some("Yields 4 Timber Logs + 2 Tree Seeds when felled.")
            },
        ),
    };
    let mut lines = vec![line1.to_string()];
    if let Some(extra) = line2 {
        lines.push(extra.to_string());
    }
    InspectCard {
        title: title.to_string(),
        badge,
        lines,
        anchor,
        in_living: false,
    }
}

fn hit_worker(
    sim: &FactorySim,
    out: &SimOutput,
    p: Pos,
    anchor: (u16, u16),
    in_living: bool,
    pixel_living_active: bool,
) -> Option<InspectCard> {
    let l = out.zones.living;
    // Check Isako first (2×2 on workshop floor, or normalized proximity inside pixel Living Space).
    if let Some(wv) = out.workers.iter().find(|w| w.kind == WorkerKind::Isako)
        && let Some(worker) = sim.brain.workers.first()
    {
        let hit = if pixel_living_active && in_living && wv.in_living {
            let rx = p.x.saturating_sub(l.x);
            let ry = p.y.saturating_sub(l.y);
            let wx = wv.pos.x.saturating_sub(l.x);
            let wy = wv.pos.y.saturating_sub(l.y);
            rx.abs_diff(wx) <= 2 && ry.abs_diff(wy) <= 1
        } else if !wv.in_living || !pixel_living_active {
            p.x >= wv.pos.x
                && p.x <= wv.pos.x.saturating_add(1)
                && p.y >= wv.pos.y
                && p.y <= wv.pos.y.saturating_add(1)
        } else {
            false
        };
        if hit {
            return Some(inspect_isako(sim, out, worker, wv, anchor, in_living));
        }
    }

    // Check Mojos (1×1 on floor, or proximity inside pixel Living Space).
    for (idx, wv) in out
        .workers
        .iter()
        .filter(|w| w.kind == WorkerKind::Mojo)
        .enumerate()
    {
        let hit = if pixel_living_active && in_living && wv.in_living {
            p.x.abs_diff(wv.pos.x) <= 1 && p.y.abs_diff(wv.pos.y) <= 1
        } else {
            p == wv.pos
        };
        if hit && let Some(worker) = sim.brain.workers.get(usize::from(wv.id)) {
            return Some(inspect_mojo(sim, idx + 1, worker, anchor, in_living));
        }
    }
    None
}

fn inspect_isako(
    sim: &FactorySim,
    out: &SimOutput,
    worker: &Worker,
    wv: &crate::factory::WorkerView,
    anchor: (u16, u16),
    in_living: bool,
) -> InspectCard {
    let badge = if wv.fishing.is_some() {
        Some("FISHING".to_string())
    } else if wv.swimming {
        Some("SWIMMING".to_string())
    } else if let Some(pastime) = wv.lazing {
        Some(match pastime {
            Pastime::Read => "READING".to_string(),
            Pastime::SpaceOut => "DAYDREAMING".to_string(),
            Pastime::Nap => "NAPPING".to_string(),
        })
    } else {
        sim.world.active_provision_name.clone()
    };

    let mut lines = Vec::new();
    let doing = if out.action_chain.is_empty() {
        "Thinking...".to_string()
    } else {
        out.action_chain.clone()
    };
    lines.push(format!("Doing: {doing}"));

    if let Some(tool) = worker.equipped_tool {
        lines.push(format!("Tool: {}", sim.catalog.item(tool).name));
    }

    let pockets: Vec<(ItemId, u32)> = worker.pockets(&sim.catalog).collect();
    let total: u32 = pockets.iter().map(|&(_, q)| q).sum();
    let kinds = pockets.len();
    let scrip = worker.count(sim.catalog.credit_item);
    if pockets.is_empty() {
        lines.push(format!("Pockets: empty (0/{POCKET_ITEMS}) · {scrip}c"));
    } else {
        let summary = format_item_list(&sim.catalog, &pockets, 4);
        lines.push(format!(
            "Pockets ({total}/{POCKET_ITEMS}, {kinds}/{POCKET_KINDS}): {summary}"
        ));
        if scrip > 0 {
            lines.push(format!("Wallet: {scrip} Slipstream Scrip"));
        }
    }

    let beauty_pct = sim.brain.whims.beauty_satisfaction_pct();
    let spot_beauty = sim.world.beauty_at(&sim.catalog, wv.pos);
    let beauty_mood = if beauty_pct >= 75 {
        "content"
    } else if beauty_pct >= 40 {
        "restless"
    } else {
        "craving beauty"
    };
    if spot_beauty >= 20 {
        lines.push(format!(
            "Beauty: {beauty_mood} ({beauty_pct}% · spot {spot_beauty}%)"
        ));
    } else {
        lines.push(format!("Beauty: {beauty_mood} ({beauty_pct}%)"));
    }

    let quip = if wv.fishing.is_some() {
        "Catch and release. Good for thinking."
    } else if wv.swimming {
        "Cold water beats warm iron."
    } else if wv.lazing == Some(Pastime::Read) {
        "Paper. No battery, no signal."
    } else if wv.lazing == Some(Pastime::Nap) {
        "Do not wake the chief engineer."
    } else if in_living {
        "Home base. All the real planning happens here."
    } else {
        "Twelve years old, running an industrial plant."
    };
    lines.push(quip.to_string());

    InspectCard {
        title: "Isako".to_string(),
        badge,
        lines,
        anchor,
        in_living,
    }
}

fn inspect_mojo(
    sim: &FactorySim,
    num: usize,
    worker: &Worker,
    anchor: (u16, u16),
    in_living: bool,
) -> InspectCard {
    let tier = sim.world.mojo_tier;
    let badge = match tier {
        MojoTier::Dumb => "Dumb",
        MojoTier::Hauler => "Hauler",
        MojoTier::Builder => "Builder",
    };
    let task_desc = match worker.stack.last() {
        Some(Task::Transfer {
            item,
            delta,
            as_fuel: true,
            ..
        }) if *delta > 0 => format!("Stoking furnace with {}", sim.catalog.item(*item).name),
        Some(Task::Transfer { item, delta, .. }) if *delta > 0 => {
            format!("Delivering {}", sim.catalog.item(*item).name)
        }
        Some(Task::Transfer { item, .. }) => format!("Fetching {}", sim.catalog.item(*item).name),
        Some(Task::PlaceGhost { .. }) => "Building blueprint".to_string(),
        Some(Task::Rest { .. }) => "Taking a breather".to_string(),
        Some(Task::MoveTo(_)) => "Waddling to a job".to_string(),
        _ => "Bouncing around".to_string(),
    };
    let carried: Vec<(ItemId, u32)> = worker
        .inventory
        .iter()
        .filter(|&(_, &q)| q > 0)
        .map(|(&id, &q)| (id, q))
        .collect();
    let carry_line = if carried.is_empty() {
        "Carrying: nothing".to_string()
    } else {
        format!("Carrying: {}", format_item_list(&sim.catalog, &carried, 3))
    };
    let flavor = match tier {
        MojoTier::Dumb => "Tries its best. Sometimes feeds rocks to furnaces.",
        MojoTier::Hauler => "Upgraded firmware. Reliable hauler, zero rock-bonks.",
        MojoTier::Builder => "Kira kernel online. Builds belts and shafts alongside Isako.",
    };
    InspectCard {
        title: format!("Mojo #{num}"),
        badge: Some(badge.to_string()),
        lines: vec![format!("Task: {task_desc}"), carry_line, flavor.to_string()],
        anchor,
        in_living,
    }
}

fn inspect_living(
    sim: &FactorySim,
    out: &SimOutput,
    p: Pos,
    anchor: (u16, u16),
    pixel_living_active: bool,
) -> InspectCard {
    // 1. Airlock hatch.
    if out.zones.hatch() == Some(p) {
        return InspectCard {
            title: "Alcove Airlock".to_string(),
            badge: None,
            lines: vec![
                "The only way in or out of Isako's alcove.".to_string(),
                "Her cyber-visor flips down on crossing.".to_string(),
            ],
            anchor,
            in_living: true,
        };
    }

    let inner = sim.world.living_inner_rect();

    // 2. Installed Living Space props (Unicode exact 3×2 footprint, or pixel-space hit box).
    if inner.contains(p) {
        if pixel_living_active {
            // Map cursor inside `living_inner` to normalized `(xp, yp)` in `0..=100`
            // matching `living_gfx::compose_living_rgba`.
            let rx = p.x.saturating_sub(inner.x);
            let ry = p.y.saturating_sub(inner.y);
            let cx = ((u32::from(rx) * 2 + 1) * 50 / u32::from(inner.w.max(1))) as i32;
            let cy = ((u32::from(ry) * 2 + 1) * 50 / u32::from(inner.h.max(1))) as i32;

            // Check workbench sprite at left floor `(13, 76)`.
            let wb_kind = sim.catalog.starter_kit.workbench_machine;
            if let Some(wb) = sim.world.machines.values().find(|m| m.kind == wb_kind)
                && (cx - 13).abs() <= 10
                && (cy - 76).abs() <= 18
            {
                return inspect_machine(sim, wb, anchor, true);
            }

            // Check closest prop sprite hit.
            let mut best_prop: Option<(i32, LivingSlot, crate::factory::catalog::PropId)> = None;
            for (&slot, &pid) in &out.living_props {
                let (px, py) = prop_pixel_center_pct(sim, slot, inner);
                let dx = (cx - px).abs();
                let dy = (cy - py).abs();
                if dx <= 12 && dy <= 18 {
                    let dist = dx * dx + dy * dy;
                    if best_prop.is_none_or(|(bd, _, _)| dist < bd) {
                        best_prop = Some((dist, slot, pid));
                    }
                }
            }
            if let Some((_, _, pid)) = best_prop {
                return inspect_prop(sim, pid, anchor);
            }
        } else {
            // Unicode mode: exact 3×2 prop footprints + workbench footprint.
            for (&slot, &pid) in &out.living_props {
                if let Some(&pos) = sim.world.living_prop_pos.get(&slot)
                    && p.x >= pos.x
                    && p.x < pos.x.saturating_add(3)
                    && p.y >= pos.y
                    && p.y < pos.y.saturating_add(2)
                {
                    return inspect_prop(sim, pid, anchor);
                }
            }
            if let Some(SurfaceTile::MachinePart { machine_uid, .. }) =
                sim.world.cell(p).map(|c| c.surface)
                && let Some(machine) = sim.world.machines.get(&machine_uid)
            {
                return inspect_machine(sim, machine, anchor, true);
            }
        }
    }

    // 3. Living Space floor (planked vs bare dirt) or enclosure wall.
    let room_name = sim
        .catalog
        .room_tiers
        .iter()
        .find(|r| r.tier == out.telemetry.room_tier)
        .map_or("Mezzanine Alcove", |r| r.name.as_str());
    let total_tiles = usize::from(inner.w) * usize::from(inner.h);
    let planked = sim.world.living_planks.len();
    let living_beauty = sim.world.living_beauty(&sim.catalog);
    let needs_rearrange = sim.world.find_prop_to_rearrange(&sim.catalog).is_some();
    if inner.contains(p) {
        if sim.world.living_planks.contains_key(&p) {
            InspectCard {
                title: "Wooden Floorboards".to_string(),
                badge: Some(format!("{planked}/{total_tiles} · {living_beauty}%")),
                lines: vec![
                    "Warm cedar planks laid by Isako.".to_string(),
                    format!("{room_name} · Much nicer than bare dirt."),
                ],
                anchor,
                in_living: true,
            }
        } else {
            InspectCard {
                title: "Alcove Dirt Floor".to_string(),
                badge: Some(format!("{planked}/{total_tiles} planked")),
                lines: vec![
                    format!("Bare earth floor inside her alcove (room beauty {living_beauty}%)."),
                    "She'll replace it with wooden planks as her beauty drive nudges her."
                        .to_string(),
                ],
                anchor,
                in_living: true,
            }
        }
    } else {
        let state = if needs_rearrange {
            "messy · needs rearranging"
        } else if planked < total_tiles {
            "unfinished floor"
        } else {
            "in order"
        };
        InspectCard {
            title: room_name.to_string(),
            badge: Some(format!("T{} · {living_beauty}%", out.telemetry.room_tier)),
            lines: vec![
                format!(
                    "Props: {} installed · Floor: {planked}/{total_tiles} ({state})",
                    out.living_props.len()
                ),
                "Isako's private corner above the workshop floor.".to_string(),
            ],
            anchor,
            in_living: true,
        }
    }
}

fn prop_pixel_center_pct(
    sim: &FactorySim,
    slot: LivingSlot,
    inner: crate::factory::world::Rect,
) -> (i32, i32) {
    let (xp, yp) = if let Some(&pos) = sim.world.living_prop_pos.get(&slot)
        && inner.w > 0
        && inner.h > 0
    {
        let rx = pos.x.saturating_sub(inner.x);
        let ry = pos.y.saturating_sub(inner.y);
        let cx2 = u32::from(rx) * 2 + 3;
        let cy2 = u32::from(ry) * 2 + 2;
        (
            ((cx2 * 50) / u32::from(inner.w)).min(100) as i32,
            ((cy2 * 50) / u32::from(inner.h)).min(100) as i32,
        )
    } else {
        match slot {
            LivingSlot::Light => (50, 0),
            LivingSlot::Wall => (28, 0),
            LivingSlot::Books => (63, 0),
            LivingSlot::Media => (80, 0),
            LivingSlot::Desk => (36, 55),
            LivingSlot::Bed => (65, 72),
            LivingSlot::Pantry => (90, 62),
            LivingSlot::Pet => (20, 92),
        }
    };
    let cy = match slot {
        LivingSlot::Light => 22,
        LivingSlot::Wall | LivingSlot::Books | LivingSlot::Media => 46,
        LivingSlot::Desk | LivingSlot::Bed | LivingSlot::Pantry | LivingSlot::Pet => {
            70 + (yp * 22) / 100
        }
    };
    (xp, cy)
}

fn inspect_prop(
    sim: &FactorySim,
    pid: crate::factory::catalog::PropId,
    anchor: (u16, u16),
) -> InspectCard {
    let prop = sim.catalog.prop(pid);
    let item = sim.catalog.item(prop.item);
    let mut lines = Vec::new();
    if prop.books > 0 {
        lines.push(format!(
            "Books: {} / {} read and shelved.",
            sim.world.shelved_books, prop.books
        ));
    }
    let desc = match prop.slug.as_str() {
        "crate_planning_table" => "Makeshift crate table for chalk plans and blueprints.",
        "iron_drafting_desk" => "Proper iron drafting desk beside her workbench.",
        "triple_crt_rack" => "Full Slipstream encoder console with triple monitors.",
        "bedroll_pallet" => "Simple pallet tucked into the corner for quick naps.",
        "camp_cot" => "Iron-framed camp cot—off the cold floor at last.",
        "sage_sofa_futon" => "Cozy sage sofa futon for tea breaks and lounging.",
        "coal_oil_lamp" => "Warm flickering oil lamp casting an amber glow.",
        "amber_work_lamp" => "Brass work lamp with a bright kira halo.",
        "electric_strip_light" => "Clean factory-built overhead strip light—zero coal.",
        "corner_provision_stack" => "Cardboard boxes and cans stacked neatly in the corner.",
        "brass_kettle_bar" => "Hot water on tap—unlocks Pour-Over Tea and Cup Ramen.",
        "mini_fridge" => "Factory-built copper & brass fridge for cold drinks.",
        "chalk_wallboard" => "Chalk notes, throughput ratios, and Slipstream claims.",
        "plank_bookshelf" => "Planks on stone blocks holding her paperbacks.",
        "pointless_bookshelf" => "Hardcover library—decorative, mostly, with AR glasses.",
        "relay_globe" => "Daikoku Relay holographic trophy.",
        "handheld_monitor" => "Compact diagnostic screen watching the belts.",
        "retro_crt_tv" => "Warm CRT television flickering along with what's playing.",
        "folded_rag" => "Warm folded rag where tired Mojos curl up.",
        "mojo_basket" => "Proper woven basket for off-duty Mojos.",
        "mojo_cushion" => "Plush cushion & kirabug treat dish—unlocks Kirabug Treats.",
        _ => "A homely piece in Isako's alcove.",
    };
    lines.push(desc.to_string());
    InspectCard {
        title: item.name.clone(),
        badge: Some(format!("Comfort +{}", prop.comfort_pts)),
        lines,
        anchor,
        in_living: true,
    }
}

fn inspect_machine(
    sim: &FactorySim,
    m: &MachineInstance,
    anchor: (u16, u16),
    in_living: bool,
) -> InspectCard {
    let def = sim.catalog.machine(m.kind);
    let item = sim.catalog.item(def.item);
    let net = sim.world.networks.get(usize::from(m.network_id));
    let mut lines = Vec::new();

    let badge = match def.behavior {
        MachineBehavior::Utility { .. } => {
            let total: u32 = m.inputs.values().sum();
            Some(format!("{total} stored"))
        }
        MachineBehavior::Storage { slots, stack_limit } => {
            let used = m.inputs.values().filter(|&&q| q > 0).count();
            let total: u32 = m.inputs.values().sum();
            lines.push(format!(
                "Capacity: {used}/{slots} slots ({total} items, max {stack_limit}/stack)"
            ));
            let stored = sorted_items(&m.inputs);
            if stored.is_empty() {
                lines.push("Empty — waiting for surplus stock.".to_string());
            } else {
                for chunk in stored.chunks(2).take(3) {
                    lines.push(format!("  {}", format_item_list(&sim.catalog, chunk, 2)));
                }
            }
            Some(format!("{used}/{slots} slots"))
        }
        MachineBehavior::DepotPort { .. } => {
            let stored = sorted_items(&m.inputs);
            if !stored.is_empty() {
                lines.push(format!(
                    "Queued: {}",
                    format_item_list(&sim.catalog, &stored, 3)
                ));
            }
            if def.slug == "trade_post" {
                lines.push("Sells surplus for Scrip; imports leather, cloth & books.".to_string());
            } else {
                lines.push("Links with friends' Slipstream Depots & vault cargo.".to_string());
            }
            Some("TRADE".to_string())
        }
        MachineBehavior::Generator {
            supply_su,
            rpm_tier,
            fueled,
        } => {
            if let Some(n) = net {
                lines.push(format!(
                    "Grid: {}/{} SU · RPM {}",
                    n.demand_su, n.supply_su, n.rpm_tier
                ));
            }
            if fueled {
                lines.push(format!(
                    "Fuel: {} ({}t burning)",
                    m.fuel_qty, m.fuel_ticks_left
                ));
            }
            lines.push("Drives underfloor shafts across the workshop.".to_string());
            if net.is_some_and(|n| n.overstressed) {
                Some("OVERSTRESSED".to_string())
            } else if fueled && m.fuel_qty == 0 && m.fuel_ticks_left == 0 {
                Some("NEEDS COAL".to_string())
            } else {
                Some(format!("+{supply_su} SU · RPM {rpm_tier}"))
            }
        }
        MachineBehavior::ChatMiner { vein_mult, .. } => {
            let ore = m
                .target_ore
                .map_or("Any ore", |id| sim.catalog.item(id).name.as_str());
            lines.push(format!("Target: {ore} ({vein_mult}x chat vein yield)"));
            let outs = sorted_items(&m.outputs);
            if !outs.is_empty() {
                lines.push(format!("Out: {}", format_item_list(&sim.catalog, &outs, 3)));
            }
            lines.push("Mines ore straight out of upper-third chat.".to_string());
            if m.disabled || net.is_some_and(|n| n.overstressed) {
                Some("OVERSTRESSED".to_string())
            } else if def.power_draw_su > 0 && net.is_none_or(|n| n.supply_su == 0) {
                Some("NO POWER".to_string())
            } else {
                Some(format!("-{} SU", def.power_draw_su))
            }
        }
        MachineBehavior::Processor { .. } => {
            if let Some(rid) = m.recipe {
                let r = sim.catalog.recipe(rid);
                let ins: Vec<String> = r
                    .inputs
                    .iter()
                    .map(|&(id, q)| format!("{q} {}", sim.catalog.item(id).name))
                    .collect();
                let outs: Vec<String> = r
                    .outputs
                    .iter()
                    .map(|&(id, q)| format!("{q} {}", sim.catalog.item(id).name))
                    .collect();
                lines.push(format!(
                    "Recipe: {} -> {}",
                    ins.join(" + "),
                    outs.join(" + ")
                ));
            } else {
                lines.push("Recipe: waiting for assignment".to_string());
            }
            if def.fuel_tag {
                let state = if m.fuel_ticks_left > 0 {
                    format!("lit {}t", m.fuel_ticks_left)
                } else {
                    "cold".to_string()
                };
                lines.push(format!("Fuel: {} coal ({state})", m.fuel_qty));
            }
            if def.power_draw_su > 0 {
                let rpm = net.map_or(0, |n| if n.supply_su > 0 { n.rpm_tier } else { 0 });
                lines.push(format!("Power: -{} SU (RPM {rpm})", def.power_draw_su));
            }
            let ins = sorted_items(&m.inputs);
            let outs = sorted_items(&m.outputs);
            let in_s = if ins.is_empty() {
                "none".to_string()
            } else {
                format_item_list(&sim.catalog, &ins, 2)
            };
            let out_s = if outs.is_empty() {
                "none".to_string()
            } else {
                format_item_list(&sim.catalog, &outs, 2)
            };
            lines.push(format!("In: {in_s} | Out: {out_s}"));

            if m.disabled || net.is_some_and(|n| n.overstressed) {
                Some("OVERSTRESSED".to_string())
            } else if def.power_draw_su > 0 && net.is_none_or(|n| n.supply_su == 0) {
                Some("NO POWER".to_string())
            } else if m.active_craft.is_some() {
                Some("CRAFTING".to_string())
            } else if m.blocked_ticks > 0 {
                Some("OUTPUT FULL".to_string())
            } else if def.fuel_tag && m.fuel_qty == 0 && m.fuel_ticks_left == 0 {
                Some("COLD".to_string())
            } else if m.starved_ticks > 0 {
                Some("STARVED".to_string())
            } else {
                Some("IDLE".to_string())
            }
        }
    };

    if matches!(def.behavior, MachineBehavior::Utility { .. }) {
        let stored = sorted_items(&m.inputs);
        if stored.is_empty() {
            lines.push("Alcove storage is empty.".to_string());
        } else {
            for chunk in stored.chunks(2).take(3) {
                lines.push(format!("  {}", format_item_list(&sim.catalog, chunk, 2)));
            }
            if stored.len() > 6 {
                lines.push(format!("  (+{} more kinds)", stored.len() - 6));
            }
        }
        lines.push("Hand-craft bench & unlimited alcove storage.".to_string());
    }

    InspectCard {
        title: if matches!(def.behavior, MachineBehavior::Utility { .. }) {
            "Alcove Workbench & Storage".to_string()
        } else {
            item.name.clone()
        },
        badge,
        lines,
        anchor,
        in_living,
    }
}

fn hit_ghost(sim: &FactorySim, p: Pos, anchor: (u16, u16)) -> Option<InspectCard> {
    let scale = sim.grid_scale();
    for (gpos, ghost) in sim.revealed_ghosts() {
        let covers = match ghost {
            GhostOp::BuildMachine { kind, .. } | GhostOp::UpgradeMachine { kind } => {
                let (mw, mh) = sim.catalog.machine(*kind).effective_size(scale);
                p.x >= gpos.x
                    && p.x < gpos.x.saturating_add(u16::from(mw))
                    && p.y >= gpos.y
                    && p.y < gpos.y.saturating_add(u16::from(mh))
            }
            GhostOp::BuildBench { .. } => {
                p.y == gpos.y && p.x >= gpos.x && p.x < gpos.x.saturating_add(BENCH_WIDTH)
            }
            _ => p == gpos,
        };
        if !covers {
            continue;
        }
        let what = match ghost {
            GhostOp::BuildMachine { kind, .. } => {
                let item = sim.catalog.machine(*kind).item;
                format!("Blueprint: {}", sim.catalog.item(item).name)
            }
            GhostOp::UpgradeMachine { kind } => {
                let item = sim.catalog.machine(*kind).item;
                format!("Upgrade: {}", sim.catalog.item(item).name)
            }
            GhostOp::BuildBelt { tier, .. } => {
                if *tier >= 3 {
                    "Blueprint: Express Belt".to_string()
                } else {
                    "Blueprint: Andesite Belt".to_string()
                }
            }
            GhostOp::UpgradeBelt { .. } => "Upgrade: Express Belt".to_string(),
            GhostOp::BuildShaft { .. } => "Blueprint: Kinetic Shaft".to_string(),
            GhostOp::BuildTunnel { .. } => "Blueprint: Belt Tunnel".to_string(),
            GhostOp::BuildSplitter { .. } => "Blueprint: Splitter".to_string(),
            GhostOp::BuildBridge { .. } => "Blueprint: Wooden Bridge".to_string(),
            GhostOp::BuildBench { .. } => "Blueprint: Riverside Bench".to_string(),
            GhostOp::DeconstructSurface => "Dismantle".to_string(),
        };
        let mut lines = Vec::new();
        if let Some(req) = ghost.required_item(&sim.catalog) {
            lines.push(format!("Needs: 1 {}", sim.catalog.item(req).name));
        }
        lines.push("Chalked out by Isako — waiting to be built.".to_string());
        return Some(InspectCard {
            title: what,
            badge: Some("PLANNED".to_string()),
            lines,
            anchor,
            in_living: false,
        });
    }
    None
}

fn sorted_items(map: &BTreeMap<ItemId, u32>) -> Vec<(ItemId, u32)> {
    let mut items: Vec<(ItemId, u32)> = map
        .iter()
        .filter(|&(_, &q)| q > 0)
        .map(|(&id, &q)| (id, q))
        .collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    items
}

fn format_item_list(catalog: &Catalog, items: &[(ItemId, u32)], max: usize) -> String {
    let mut parts: Vec<String> = items
        .iter()
        .take(max)
        .map(|&(id, q)| format!("{} x{q}", catalog.item(id).name))
        .collect();
    if items.len() > max {
        parts.push(format!("+{}", items.len() - max));
    }
    parts.join(", ")
}

const fn dir_label(dir: Dir) -> &'static str {
    match dir {
        Dir::North => "North",
        Dir::East => "East",
        Dir::South => "South",
        Dir::West => "West",
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::factory::world::{MachineInstance, Rect as WorldRect};

    fn test_canvas() -> Rect {
        Rect::new(20, 0, 72, 32)
    }

    fn screen(canvas: Rect, p: Pos) -> (u16, u16) {
        (canvas.left() + p.x, canvas.top() + p.y)
    }

    #[test]
    fn inspects_mature_tree_trunk_and_spacious_canopy() {
        let mut sim = FactorySim::new(11, 72, 32).expect("catalog");
        let canvas = test_canvas();
        let trunk = Pos::new(22, 22);
        if let Some(c) = sim.world.cell_mut(trunk) {
            c.surface = SurfaceTile::Tree {
                stage: 2,
                grow_ticks: 0,
            };
        }
        // Clear canopy cells so the Spacious 3×2 canopy overhangs cleanly.
        for dx in -1..=1i32 {
            let cx = (i32::from(trunk.x) + dx) as u16;
            if let Some(c) = sim.world.cell_mut(Pos::new(cx, trunk.y - 1)) {
                c.surface = SurfaceTile::Empty;
            }
        }
        let out = sim.snapshot_view();

        for hit in [
            trunk,
            Pos::new(trunk.x - 1, trunk.y - 1),
            Pos::new(trunk.x, trunk.y - 1),
            Pos::new(trunk.x + 1, trunk.y - 1),
        ] {
            let card = inspect_at(&sim, &out, screen(canvas, hit), canvas, None, 2, false)
                .expect("tree trunk and canopy must inspect");
            assert_eq!(card.title, "Timber Tree");
            assert_eq!(card.badge.as_deref(), Some("MATURE"));
            assert!(
                card.lines
                    .iter()
                    .any(|l| l.contains("Planks-to-be. Also good for reading.")),
                "expected reading quip on {hit:?}: {:?}",
                card.lines
            );
        }
    }

    #[test]
    fn inspects_workers_machines_crates_and_alcove_inventory() {
        let mut sim = FactorySim::new(19, 72, 32).expect("catalog");
        let canvas = test_canvas();
        let iron_ore = sim.catalog.item_id("iron_ore").unwrap();
        let iron_ingot = sim.catalog.item_id("iron_ingot").unwrap();
        let coal = sim.catalog.item_id("coal").unwrap();
        let plank = sim.catalog.item_id("wood_plank").unwrap();

        // Give Isako items in her pockets and move her onto open floor.
        let isako_pos = Pos::new(30, 14);
        if let Some(isako) = sim.brain.workers.first_mut() {
            isako.pos = isako_pos;
            isako.inventory.insert(iron_ore, 5);
        }

        // Stock the alcove workbench so its hover card acts as an inventory viewer.
        let wb_kind = sim.catalog.starter_kit.workbench_machine;
        let wb_pos = {
            let wb = sim
                .world
                .machines
                .values_mut()
                .find(|m| m.kind == wb_kind)
                .expect("workbench exists");
            wb.inputs.insert(plank, 14);
            wb.inputs.insert(iron_ingot, 6);
            wb.pos
        };

        // Place a Storage Crate and a Burner Smelter on the floor.
        let crate_kind = sim.catalog.machine_id("storage_crate").unwrap();
        let smelter_kind = sim.catalog.machine_id("burner_smelter").unwrap();
        let crate_uid = 9001;
        let crate_pos = Pos::new(36, 14);
        let mut crate_inputs = BTreeMap::new();
        crate_inputs.insert(iron_ingot, 9);
        let crate_inst = MachineInstance {
            uid: crate_uid,
            kind: crate_kind,
            pos: crate_pos,
            recipe: None,
            target_ore: None,
            inputs: crate_inputs,
            outputs: BTreeMap::new(),
            fuel_item: None,
            fuel_qty: 0,
            fuel_ticks_left: 0,
            active_craft: None,
            disabled: false,
            network_id: 0,
            miner_cooldown: 0,
            starved_ticks: 0,
            blocked_ticks: 0,
        };
        let (cw, ch) = sim
            .catalog
            .machine(crate_kind)
            .effective_size(sim.grid_scale());
        for dy in 0..u16::from(ch) {
            for dx in 0..u16::from(cw) {
                if let Some(c) = sim
                    .world
                    .cell_mut(Pos::new(crate_pos.x + dx, crate_pos.y + dy))
                {
                    c.surface = SurfaceTile::MachinePart {
                        machine_uid: crate_uid,
                        rel_x: dx as u8,
                        rel_y: dy as u8,
                    };
                }
            }
        }
        sim.world.machines.insert(crate_uid, crate_inst);

        let smelter_uid = 9002;
        let smelter_pos = Pos::new(42, 14);
        let mut smelter_inputs = BTreeMap::new();
        smelter_inputs.insert(iron_ore, 4);
        let smelt_iron = sim
            .catalog
            .recipes
            .iter()
            .find(|r| r.slug == "smelt_iron")
            .map(|r| r.id);
        let smelter = MachineInstance {
            uid: smelter_uid,
            kind: smelter_kind,
            pos: smelter_pos,
            recipe: smelt_iron,
            target_ore: None,
            inputs: smelter_inputs,
            outputs: BTreeMap::new(),
            fuel_item: Some(coal),
            fuel_qty: 3,
            fuel_ticks_left: 0,
            active_craft: None,
            disabled: false,
            network_id: 0,
            miner_cooldown: 0,
            starved_ticks: 0,
            blocked_ticks: 0,
        };
        let (sw, sh) = sim
            .catalog
            .machine(smelter_kind)
            .effective_size(sim.grid_scale());
        for dy in 0..u16::from(sh) {
            for dx in 0..u16::from(sw) {
                if let Some(c) = sim
                    .world
                    .cell_mut(Pos::new(smelter_pos.x + dx, smelter_pos.y + dy))
                {
                    c.surface = SurfaceTile::MachinePart {
                        machine_uid: smelter_uid,
                        rel_x: dx as u8,
                        rel_y: dy as u8,
                    };
                }
            }
        }
        sim.world.machines.insert(smelter_uid, smelter);

        // Place a Coal Heap on the floor.
        let heap_pos = Pos::new(18, 12);
        sim.world.coal_heap = Some(heap_pos);
        if let Some(c) = sim.world.cell_mut(heap_pos) {
            c.surface = SurfaceTile::FloorPile {
                item: coal,
                count: 11,
            };
        }

        let out = sim.snapshot_view();

        // 1. Isako hover shows pockets.
        let isako_card = inspect_at(
            &sim,
            &out,
            screen(canvas, isako_pos),
            canvas,
            None,
            2,
            false,
        )
        .expect("Isako card");
        assert_eq!(isako_card.title, "Isako");
        assert!(
            isako_card.lines.iter().any(|l| l.contains("Iron Ore x5")),
            "Isako card must list carried items: {:?}",
            isako_card.lines
        );

        // 2. Alcove Workbench hover shows stored alcove inventory.
        let wb_card = inspect_at(&sim, &out, screen(canvas, wb_pos), canvas, None, 2, false)
            .expect("workbench card");
        assert!(wb_card.in_living);
        assert!(
            wb_card.lines.iter().any(|l| l.contains("Plank x14")),
            "workbench card must show alcove stock: {:?}",
            wb_card.lines
        );

        // 3. Storage Crate hover shows capacity and contents.
        let crate_card = inspect_at(
            &sim,
            &out,
            screen(canvas, Pos::new(crate_pos.x + 1, crate_pos.y + 1)),
            canvas,
            None,
            2,
            false,
        )
        .expect("crate card");
        assert!(crate_card.title.contains("Crate"));
        assert!(
            crate_card.lines.iter().any(|l| l.contains("Iron Ingot x9")),
            "crate card must show stored items: {:?}",
            crate_card.lines
        );

        // 4. Burner Smelter hover shows recipe, fuel, and input buffer.
        let smelter_card = inspect_at(
            &sim,
            &out,
            screen(canvas, Pos::new(smelter_pos.x + 2, smelter_pos.y + 1)),
            canvas,
            None,
            2,
            false,
        )
        .expect("smelter card");
        assert!(smelter_card.title.contains("Smelter"));
        assert!(
            smelter_card.lines.iter().any(|l| l.contains("Recipe:")),
            "smelter card must show recipe: {:?}",
            smelter_card.lines
        );
        assert!(
            smelter_card.lines.iter().any(|l| l.contains("Fuel: 3")),
            "smelter card must show fuel: {:?}",
            smelter_card.lines
        );

        // 5. Coal Heap hover uses dedicated title.
        let heap_card = inspect_at(&sim, &out, screen(canvas, heap_pos), canvas, None, 2, false)
            .expect("coal heap card");
        assert_eq!(heap_card.title, "Coal Heap");
        assert_eq!(heap_card.badge.as_deref(), Some("11/32"));
    }

    #[test]
    fn inspects_terrain_logistics_living_and_respects_exclusions() {
        let mut sim = FactorySim::new(23, 72, 32).expect("catalog");
        let canvas = test_canvas();
        let iron_ore = sim.catalog.item_id("iron_ore").unwrap();
        let plank = sim.catalog.item_id("wood_plank").unwrap();

        // Stamp pond, water, bridge, bench, bush, rock, belt, shaft, and wildflower ground.
        let samples: &[(Pos, SurfaceTile, &str)] = &[
            (
                Pos::new(14, 14),
                SurfaceTile::Pond { fish: true },
                "Quiet Pond",
            ),
            (Pos::new(15, 14), SurfaceTile::Water, "Workshop River"),
            (
                Pos::new(16, 14),
                SurfaceTile::Bridge {
                    backing_item: sim.catalog.bridge_item,
                },
                "Wooden Bridge",
            ),
            (
                Pos::new(17, 14),
                SurfaceTile::Bench {
                    part: 0,
                    backing_item: sim.catalog.bench_item,
                },
                "Riverside Bench",
            ),
            (Pos::new(18, 14), SurfaceTile::Bush, "Meadow Bush"),
            (
                Pos::new(19, 14),
                SurfaceTile::Rock { boulder: false },
                "Stone Outcrop",
            ),
            (
                Pos::new(20, 14),
                SurfaceTile::Rock { boulder: true },
                "Iron-Bearing Boulder",
            ),
            (
                Pos::new(21, 14),
                SurfaceTile::Belt {
                    dir: Dir::East,
                    tier: 1,
                    item: Some((iron_ore, 0)),
                    backing_item: sim.catalog.belt_t1_item,
                },
                "Belt",
            ),
        ];
        for &(pos, tile, _) in samples {
            if let Some(c) = sim.world.cell_mut(pos) {
                c.surface = tile;
            }
        }
        let shaft_pos = Pos::new(22, 14);
        if let Some(c) = sim.world.cell_mut(shaft_pos) {
            c.surface = SurfaceTile::Empty;
            c.kinetic = KineticTile::Shaft {
                horiz: true,
                vert: false,
                backing_item: sim.catalog.shaft_item,
            };
        }
        let flower_pos = Pos::new(23, 14);
        if let Some(c) = sim.world.cell_mut(flower_pos) {
            c.surface = SurfaceTile::Empty;
            c.kinetic = KineticTile::None;
            c.ground = GroundTile::Wildflower;
        }

        // Plank one tile of the alcove floor and check bare dirt vs planked floor inspection.
        let inner = sim.world.living_inner_rect();
        let dirt_pos = Pos::new(
            inner.x + inner.w.saturating_sub(2),
            inner.y + inner.h.saturating_sub(1),
        );
        let plank_pos = Pos::new(
            inner.x + inner.w.saturating_sub(3),
            inner.y + inner.h.saturating_sub(1),
        );
        sim.world.living_planks.insert(plank_pos, plank);
        // Move workers away from test cells so they don't shadow floor tiles.
        for w in &mut sim.brain.workers {
            w.pos = Pos::new(2, 2);
        }

        let out = sim.snapshot_view();

        for &(pos, _, expected_title) in samples {
            let card = inspect_at(&sim, &out, screen(canvas, pos), canvas, None, 2, false)
                .unwrap_or_else(|| panic!("expected card for {expected_title}"));
            assert!(
                card.title.contains(expected_title),
                "expected title containing {expected_title:?}, got {:?}",
                card.title
            );
        }

        let shaft_card = inspect_at(
            &sim,
            &out,
            screen(canvas, shaft_pos),
            canvas,
            None,
            2,
            false,
        )
        .expect("shaft card");
        assert_eq!(shaft_card.title, "Underfloor Kinetic Shaft");

        let flower_card = inspect_at(
            &sim,
            &out,
            screen(canvas, flower_pos),
            canvas,
            None,
            2,
            false,
        )
        .expect("wildflower card");
        assert_eq!(flower_card.title, "Wildflowers");

        // Flowerbed soil, cultivated bloom, stray bloom, and Isako's beauty readout.
        let bed_soil = Pos::new(14, 15);
        let bed_bloom = Pos::new(15, 15);
        let stray_bloom = Pos::new(16, 15);
        if let Some(c) = sim.world.cell_mut(bed_soil) {
            c.ground = GroundTile::Flowerbed;
            c.surface = SurfaceTile::Empty;
        }
        if let Some(c) = sim.world.cell_mut(bed_bloom) {
            c.ground = GroundTile::Flowerbed;
            c.surface = SurfaceTile::Flower {
                species: crate::factory::world::FlowerSpecies::Bellflower,
                stage: 2,
                grow_ticks: 0,
            };
        }
        if let Some(c) = sim.world.cell_mut(stray_bloom) {
            c.ground = GroundTile::Meadow;
            c.surface = SurfaceTile::Flower {
                species: crate::factory::world::FlowerSpecies::Cosmos,
                stage: 2,
                grow_ticks: 0,
            };
        }
        let out_flowers = sim.snapshot_view();
        let soil_card = inspect_at(
            &sim,
            &out_flowers,
            screen(canvas, bed_soil),
            canvas,
            None,
            2,
            false,
        )
        .expect("flowerbed soil card");
        assert_eq!(soil_card.title, "Flowerbed");

        let bloom_card = inspect_at(
            &sim,
            &out_flowers,
            screen(canvas, bed_bloom),
            canvas,
            None,
            2,
            false,
        )
        .expect("bellflower card");
        assert_eq!(bloom_card.title, "Bellflower");
        assert_eq!(bloom_card.badge.as_deref(), Some("BLOOMING"));

        let stray_card = inspect_at(
            &sim,
            &out_flowers,
            screen(canvas, stray_bloom),
            canvas,
            None,
            2,
            false,
        )
        .expect("stray cosmos card");
        assert_eq!(stray_card.title, "Cosmos");
        assert!(
            stray_card.lines.iter().any(|l| l.contains("Stray bloom")),
            "expected stray note in {:?}",
            stray_card.lines
        );

        let isako_card = inspect_at(
            &sim,
            &out_flowers,
            screen(canvas, sim.brain.workers[0].pos),
            canvas,
            None,
            2,
            false,
        )
        .expect("isako card");
        assert!(
            isako_card.lines.iter().any(|l| l.starts_with("Beauty:")),
            "expected Beauty readout on Isako card: {:?}",
            isako_card.lines
        );

        // Header bar (row 0) inspects macro project overview.
        let header_card = inspect_at(
            &sim,
            &out,
            (canvas.left() + 5, canvas.top()),
            canvas,
            None,
            2,
            false,
        )
        .expect("header card");
        assert_eq!(header_card.title, "Isako's Workshop");

        // Living Space hatch + bare dirt vs planked floorboards.
        if let Some(hatch) = out.zones.hatch() {
            let hatch_card = inspect_at(&sim, &out, screen(canvas, hatch), canvas, None, 2, false)
                .expect("hatch card");
            assert_eq!(hatch_card.title, "Alcove Airlock");
        }
        let plank_card = inspect_at(
            &sim,
            &out,
            screen(canvas, plank_pos),
            canvas,
            None,
            2,
            false,
        )
        .expect("planked floor card");
        assert_eq!(plank_card.title, "Wooden Floorboards");
        assert!(
            plank_card
                .badge
                .as_deref()
                .is_some_and(|b| b.starts_with("1/"))
        );

        let dirt_card = inspect_at(&sim, &out, screen(canvas, dirt_pos), canvas, None, 2, false)
            .expect("dirt floor card");
        assert_eq!(dirt_card.title, "Alcove Dirt Floor");

        // Exclusions: outside canvas, inside focus_punch, footer rows, and HUD rect all return None.
        assert!(inspect_at(&sim, &out, (0, 5), canvas, None, 2, false).is_none());
        let punch = Rect::new(canvas.left() + 14, canvas.top() + 14, 6, 4);
        assert!(
            inspect_at(
                &sim,
                &out,
                screen(canvas, Pos::new(14, 14)),
                canvas,
                Some(punch),
                2,
                false
            )
            .is_none()
        );
        assert!(
            inspect_at(
                &sim,
                &out,
                (canvas.left() + 10, canvas.bottom() - 1),
                canvas,
                None,
                2,
                false,
            )
            .is_none()
        );
        if let Some(WorldRect { x, y, .. }) = out.zones.hud {
            assert!(
                inspect_at(
                    &sim,
                    &out,
                    screen(canvas, Pos::new(x + 1, y + 1)),
                    canvas,
                    None,
                    2,
                    false
                )
                .is_none()
            );
        }
    }
}
