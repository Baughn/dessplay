//! 3-layer headless test suite for the Houseguest v2 Factory Kernel.
//!
//! - Layer 1: Production `catalog.ron` glyph/footprint/reachability proofs +
//!   analytical `catalog_pacing_in_bounds` (`[50h, 100h]` total, `[10m, 45m]`
//!   Night-1 Smelter+Press).
//! - Layer 2: Unscaled full `1.0h` (`14,400` ticks) Night-1 real-catalog smoke
//!   test + duplicate-line quarry + typed-slot rejection + save/restore +
//!   tier-seeded `proptest` with arbitrary grid sizes, resizes, droughts, and
//!   overstress.
//! - Layer 3: Scaled-quantity E2E `proptest` (`Catalog::scaled_for_e2e_test`)
//!   running Day-1 empty alcove through multi-tier progression verifying exact
//!   per-tick conservation of mass and zero deadlocks.

use dessplay_core::test_support::proptest_cases;
use proptest::prelude::*;

use crate::factory::catalog::{Catalog, ItemId, is_terminal_safe_glyph};
use crate::factory::chat_mine::{ChatQuarry, scan_lines};
use crate::factory::world::{Pos, SurfaceTile};
use crate::factory::{FactorySim, SIM_TICK_MS, SimInput};

const SAMPLE_WATCH_CHAT: &[&str] = &[
    "kim: episode 03 is already so good!!",
    "nero: wait look at the timestamp 12:34 in 1080p",
    "baughn: WHAT!? NO WAY that twist landed",
    "svein: classic frieren pacing, love the OST",
    "kim: lol",
    "nero: iron bolts gears brass steam and coal!",
    "kim: lol",
    "baughn: 99% sure next ep is the exam arc",
];

// --- Layer 1: Analytical & Structural Catalog Gates (< 20 ms) ---

#[test]
fn catalog_validates_glyphs_footprints_and_reachability() {
    let cat = Catalog::load_default();
    assert!(cat.is_ok(), "default catalog must validate: {cat:?}");
    let Ok(cat) = cat else { return };

    // Verify unsafe emoji / wide glyphs are rejected by the allowlist.
    assert!(!is_terminal_safe_glyph('⚡'));
    assert!(!is_terminal_safe_glyph('⚙'));
    assert!(!is_terminal_safe_glyph('⛏'));
    assert!(!is_terminal_safe_glyph('♨'));
    assert!(is_terminal_safe_glyph('╬'));
    assert!(is_terminal_safe_glyph('▒'));
    assert!(is_terminal_safe_glyph('◊'));
    assert!(is_terminal_safe_glyph('⠿'));

    // Verify invalid emoji injection into RON is caught at Catalog::from_ron.
    let bad_ron = crate::factory::catalog::DEFAULT_CATALOG_RON.replace("glyph: '╬'", "glyph: '⚡'");
    assert!(
        Catalog::from_ron(&bad_ron).is_err(),
        "emoji glyph must fail catalog validation"
    );

    // Verify starter kit is strictly minimal.
    assert_eq!(cat.starter_kit.starter_mojos, 2);
}

#[test]
fn catalog_pacing_in_bounds() -> Result<(), String> {
    let cat = Catalog::load_default().map_err(|e| e.to_string())?;
    let est = cat.estimate_pacing_hours();
    assert!(
        (10..=45).contains(&est.night_one_press_minutes),
        "Night-1 Smelter+Press estimate {}m outside [10m, 45m]",
        est.night_one_press_minutes
    );
    assert!(
        (50..=100).contains(&est.total_solo_hours),
        "Solo build-out estimate {}h (ROE={}) outside [50h, 100h]",
        est.total_solo_hours,
        est.total_solo_roe
    );
    assert!(
        (45..=90).contains(&est.total_coop_hours),
        "4-friend co-op estimate {}h outside [45h, 90h]",
        est.total_coop_hours
    );
    Ok(())
}

// --- Layer 2: Unscaled Night-1 1.0h Smoke, Quarry, Slots, Save/Restore & Resizes ---

#[test]
fn night_one_unscaled_one_hour_smoke() -> Result<(), String> {
    let mut sim = FactorySim::new(42, 78, 34).map_err(|e| e.to_string())?;

    // Periodically rotate synthetic watch-party chat lines to mimic 1 hour of watching.
    let mut chat_rows = scan_lines(SAMPLE_WATCH_CHAT);
    sim.quarry.sync_rows(&chat_rows);

    for tick in 0..14_400u64 {
        if tick > 0 && tick % 180 == 0 {
            let line = format!(
                "friend{}: ep {} hype!! iron stone coal copper zinc {}",
                tick % 4,
                (tick / 180) % 24,
                tick
            );
            let mut next_lines: Vec<String> = SAMPLE_WATCH_CHAT
                .iter()
                .skip(1)
                .map(|s| (*s).to_string())
                .collect();
            next_lines.push(line);
            let refs: Vec<&str> = next_lines.iter().map(String::as_str).collect();
            chat_rows = scan_lines(&refs);
            sim.quarry.sync_rows(&chat_rows);
        }
        sim.step_one_tick(&chat_rows);
        if tick % 120 == 0 {
            let check = sim.assert_conservation();
            assert!(
                check.is_ok(),
                "conservation failed at tick {tick}: {check:?}"
            );
        }
    }

    // Final exact mass conservation check.
    let final_check = sim.assert_conservation();
    assert!(
        final_check.is_ok(),
        "final conservation failed: {final_check:?}"
    );

    // Night-1 milestones reached emergently by Pain-ROI Director (zero hardcoded script!).
    let smelter = sim.catalog.machine_id("burner_smelter");
    let windmill = sim.catalog.machine_id("windmill");
    let press = sim.catalog.machine_id("mechanical_press");
    let assembler = sim.catalog.machine_id("deployer_assembler");

    assert!(
        smelter.is_some_and(|id| sim.world.machine_count(id) >= 1),
        "Night 1 must place Burner Smelter (machines={})",
        sim.world.machines.len()
    );
    assert!(
        windmill.is_some_and(|id| sim.world.machine_count(id) >= 1),
        "Night 1 must place Windmill Sail"
    );
    assert!(
        press.is_some_and(|id| sim.world.machine_count(id) >= 1),
        "Night 1 must place Mechanical Press"
    );
    assert!(
        sim.world.belt_count() >= 1,
        "Night 1 must lay live conveyor belts (belts={})",
        sim.world.belt_count()
    );
    assert!(
        assembler.is_some_and(|id| sim.world.machine_count(id) >= 1),
        "Night 1 must place Assembler (machines={:?}, ghosts={:?}, props={}, goal={:?}, doing={:?}, chain={:?}, isako={:?}, hand_crafts={:?})",
        sim.world
            .machines
            .values()
            .map(|m| (
                sim.catalog.machine(m.kind).slug.as_str(),
                m.recipe.map(|r| sim.catalog.recipe(r).slug.as_str()),
                m.inputs
                    .iter()
                    .filter(|&(_, &q)| q > 0)
                    .map(|(&id, &q)| (sim.catalog.item(id).slug.as_str(), q))
                    .collect::<Vec<_>>(),
                m.outputs
                    .iter()
                    .filter(|&(_, &q)| q > 0)
                    .map(|(&id, &q)| (sim.catalog.item(id).slug.as_str(), q))
                    .collect::<Vec<_>>(),
            ))
            .collect::<Vec<_>>(),
        sim.world.ghosts.values().take(6).collect::<Vec<_>>(),
        sim.world.living_props.len(),
        sim.brain.active_goal_label,
        sim.brain.whims.doing,
        sim.snapshot_view().action_chain,
        sim.brain.workers[0]
            .inventory
            .iter()
            .filter(|&(_, &q)| q > 0)
            .map(|(&id, &q)| (sim.catalog.item(id).slug.as_str(), q))
            .collect::<Vec<_>>(),
        sim.world
            .ledger
            .recipe_out
            .iter()
            .filter(|&(_, &q)| q > 0)
            .map(|(&id, &q)| (sim.catalog.item(id).slug.as_str(), q))
            .collect::<Vec<_>>(),
    );
    assert!(
        !sim.world.living_props.is_empty(),
        "Night 1 should install cheap makeshift Living Space furniture"
    );
    // Regression guard (#57 bug 1): every placed kinetic consumer must be connected,
    // powered, non-disabled, and non-overstressed (crossing belts must never drop shafts!).
    for m in sim.world.machines.values() {
        let draw = sim.catalog.machine(m.kind).power_draw_su;
        if draw > 0 {
            let net = sim
                .world
                .networks
                .get(usize::from(m.network_id))
                .copied()
                .unwrap_or_default();
            assert!(
                !m.disabled && !net.overstressed && net.supply_su >= draw,
                "kinetic machine '{}' stranded/unpowered at end of Night 1: disabled={}, net={:?}",
                sim.catalog.machine(m.kind).slug,
                m.disabled,
                net
            );
        }
    }

    // Compact save/restore round-trip (< 20 KiB base64!).
    let blob = sim.save_base64().map_err(|e| e.to_string())?;
    assert!(
        blob.len() < 20_480,
        "save blob too large: {} bytes (target < 20 KiB base64)",
        blob.len()
    );
    let rsim = FactorySim::restore_base64(&blob, sim.catalog.clone()).map_err(|e| e.to_string())?;
    assert_eq!(rsim.world.tick, sim.world.tick);
    assert_eq!(rsim.world.machines.len(), sim.world.machines.len());
    assert!(rsim.assert_conservation().is_ok());
    Ok(())
}

#[test]
fn duplicate_chat_lines_keep_independent_depletion_masks() -> Result<(), String> {
    let cat = Catalog::load_default().map_err(|e| e.to_string())?;
    let mut quarry = ChatQuarry::default();
    let frame1 = scan_lines(&["kim: lol", "nero: hi", "kim: lol"]);
    quarry.sync_rows(&frame1);
    assert_eq!(quarry.rows.len(), 3);
    assert_ne!(quarry.rows[0].seq_id, quarry.rows[2].seq_id);

    // Strike once -> only one row depletes, not both "kim: lol" rows.
    let hit = quarry.mine_strike(&cat, &frame1, None, 1, 32);
    assert!(hit.is_some());
    assert!(
        (quarry.rows[0].depleted_cols == 0) ^ (quarry.rows[2].depleted_cols == 0),
        "exactly one of the two duplicate 'kim: lol' rows should be depleted"
    );

    // Scroll up by 1 line with a brand-new "kim: lol" entering at the bottom.
    let old_top_mask = quarry.rows[1].depleted_cols;
    let old_mid_mask = quarry.rows[2].depleted_cols;
    let frame2 = scan_lines(&["nero: hi", "kim: lol", "kim: lol"]);
    quarry.sync_rows(&frame2);
    assert_eq!(quarry.rows[0].depleted_cols, old_top_mask);
    assert_eq!(quarry.rows[1].depleted_cols, old_mid_mask);
    assert_eq!(
        quarry.rows[2].depleted_cols, 0,
        "newly scrolled duplicate line must start fresh and unmined"
    );
    Ok(())
}

#[test]
fn typed_machine_slots_reject_wrong_items() -> Result<(), String> {
    let mut sim = FactorySim::new(7, 60, 28).map_err(|e| e.to_string())?;
    let smelter_id = sim
        .catalog
        .machine_id("burner_smelter")
        .ok_or_else(|| "missing burner_smelter".to_string())?;
    let uid = sim
        .world
        .place_machine_raw(
            &sim.catalog,
            smelter_id,
            Pos::new(10, 10),
            Some(sim.catalog.recipes[6].id), // smelt_iron_raw
            None,
        )
        .ok_or_else(|| "place smelter failed".to_string())?;
    let m = sim
        .world
        .machines
        .get(&uid)
        .ok_or_else(|| "smelter missing".to_string())?;
    assert!(
        !m.accepts_fuel(&sim.catalog, sim.catalog.stone_item),
        "stone must NEVER be accepted as firebox fuel (Mojos bonk safely!)"
    );
    assert!(m.accepts_fuel(&sim.catalog, sim.catalog.coal_item));
    assert!(
        !m.accepts_input(&sim.catalog, sim.catalog.stone_item),
        "smelter configured for iron_ore must reject stone"
    );
    Ok(())
}

#[test]
fn resize_keeps_alcove_workbench_inside_living_zone() -> Result<(), String> {
    let mut sim = FactorySim::new(11, 48, 24).map_err(|e| e.to_string())?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for (i, &(w, h)) in [(62u16, 28u16), (78, 34)].iter().enumerate() {
        sim.step(&SimInput {
            viewport: (w, h),
            now_ms: (i as u64 + 1) * SIM_TICK_MS,
            chat_rows: chat.clone(),
            active: true,
        });
        let wb = sim.world.workbench_pos(&sim.catalog);
        assert!(
            sim.world.zones.living.contains(wb),
            "workbench {:?} stranded outside living {:?} after resize to {}x{}",
            wb,
            sim.world.zones.living,
            w,
            h
        );
        assert!(sim.assert_conservation().is_ok());
    }
    Ok(())
}

#[test]
fn t1_automation_never_selects_unproducible_t3_recipes() -> Result<(), String> {
    let mut sim = FactorySim::new(42, 62, 28).map_err(|e| e.to_string())?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    sim.quarry.sync_rows(&chat);
    // Run 20 minutes (4,800 ticks) of Night 1; every configured machine recipe must
    // only require items producible with currently unlocked machines (no T3 brass!).
    for _ in 0..4_800u64 {
        sim.step_one_tick(&chat);
        let prod = sim.world.producible_items(&sim.catalog);
        for m in sim.world.machines.values() {
            if let Some(rid) = m.recipe {
                let r = sim.catalog.recipe(rid);
                assert!(
                    r.inputs.iter().all(|(id, _)| prod.contains(id)),
                    "machine '{}' configured with unproducible recipe '{}'",
                    sim.catalog.machine(m.kind).slug,
                    r.slug
                );
            }
        }
    }
    Ok(())
}

#[test]
fn pause_and_empty_chat_preserve_quarry_depletion_masks() -> Result<(), String> {
    let mut sim = FactorySim::new(5, 62, 28).map_err(|e| e.to_string())?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    let mut now = SIM_TICK_MS;
    for _ in 0..80 {
        sim.step(&SimInput {
            viewport: (62, 28),
            now_ms: now,
            chat_rows: chat.clone(),
            active: true,
        });
        now += SIM_TICK_MS;
    }
    let before = sim.quarry.depleted_masks();
    assert!(
        before.iter().any(|&m| m != 0),
        "expected some chat cells depleted before pause"
    );

    // Pause and send empty chat_rows (modal open / chat focused).
    sim.step(&SimInput {
        viewport: (62, 28),
        now_ms: now + SIM_TICK_MS,
        chat_rows: Vec::new(),
        active: false,
    });
    sim.step(&SimInput {
        viewport: (62, 28),
        now_ms: now + 2 * SIM_TICK_MS,
        chat_rows: Vec::new(),
        active: true,
    });
    assert_eq!(
        sim.quarry.depleted_masks(),
        before,
        "pause/empty chat scan must NEVER wipe quarry depletion masks"
    );
    Ok(())
}

#[test]
fn port_alignment_invariants_for_shafts_and_belts() -> Result<(), String> {
    use crate::factory::catalog::GridScale;

    for (w, h, expected_scale) in [
        (78u16, 34u16, GridScale::Spacious),
        (48u16, 24u16, GridScale::Compact),
    ] {
        let mut sim = FactorySim::new(42, w, h).map_err(|e| e.to_string())?;
        assert_eq!(sim.grid_scale(), expected_scale);
        let chat = scan_lines(SAMPLE_WATCH_CHAT);
        sim.quarry.sync_rows(&chat);
        for _ in 0..14_400u64 {
            sim.step_one_tick(&chat);
        }

        let scale = sim.grid_scale();
        // 0a. HUD header row 0 must remain 100% clear of zones, machines, belts, and shafts!
        assert!(
            sim.world.zones.living.y >= 1,
            "({w}x{h}) living must not clip header row 0"
        );
        assert!(
            sim.world.zones.power_spine.y >= 1,
            "({w}x{h}) power_spine must not clip header row 0"
        );
        assert!(
            sim.world.zones.west_frontier.y >= 1,
            "({w}x{h}) west_frontier must not clip header row 0"
        );
        assert!(
            sim.world.zones.production.y >= 1,
            "({w}x{h}) production must not clip header row 0"
        );
        for m in sim.world.machines.values() {
            assert!(
                m.pos.y >= 1,
                "({w}x{h}) machine '{}' placed on HUD header row 0 at {:?}",
                sim.catalog.machine(m.kind).slug,
                m.pos
            );
        }
        for x in 0..sim.world.width {
            let c = sim.world.cell(Pos::new(x, 0)).copied().unwrap_or_default();
            assert!(
                matches!(c.surface, SurfaceTile::Empty)
                    && matches!(c.kinetic, crate::factory::world::KineticTile::None),
                "({w}x{h}) HUD header row 0 col {x} must stay empty, got {c:?}"
            );
        }

        // 0b. Every placed machine must stay strictly outside the reserved `zones.hud` rect!
        if let Some(bl) = sim.world.zones.hud {
            for m in sim.world.machines.values() {
                let sz = sim.catalog.machine(m.kind).effective_size(scale);
                let mr = crate::factory::world::Rect::new(
                    m.pos.x,
                    m.pos.y,
                    u16::from(sz.0),
                    u16::from(sz.1),
                );
                let overlaps = mr.x < bl.right()
                    && bl.x < mr.right()
                    && mr.y < bl.bottom()
                    && bl.y < mr.bottom();
                assert!(
                    !overlaps,
                    "({w}x{h}) machine '{}' {:?} overlaps reserved build_log {:?}",
                    sim.catalog.machine(m.kind).slug,
                    mr,
                    bl
                );
            }
        }

        // 1. Every kinetic machine (Generator or power_draw_su > 0) must attach its shaft
        //    strictly to its declared `effective_kinetic_port` external cell, never off-by-one!
        for m in sim.world.machines.values() {
            let def = sim.catalog.machine(m.kind);
            let sz = def.effective_size(scale);
            let Some(kp) = def.effective_kinetic_port(scale) else {
                continue;
            };
            let pcell = Pos::new(m.pos.x + u16::from(kp.rel.0), m.pos.y + u16::from(kp.rel.1));
            let Some(ext) = pcell.step(kp.dir, sim.world.width, sim.world.height) else {
                continue;
            };
            let ext_kinetic = sim.world.cell(ext).map(|c| c.kinetic);
            // Either built there, or still chalked out for Isako to get to.
            assert!(
                sim.world.kinetic_ghosts.contains_key(&ext)
                    || matches!(
                        ext_kinetic,
                        Some(crate::factory::world::KineticTile::Shaft { .. })
                    ),
                "({w}x{h}) machine '{}' at {:?} must attach kinetic shaft at declared kinetic_port {:?} -> {:?}, got {:?}",
                def.slug,
                m.pos,
                kp,
                ext,
                ext_kinetic
            );
            if matches!(
                def.behavior,
                crate::factory::catalog::MachineBehavior::Generator { .. }
            ) {
                let below_y = m.pos.y + u16::from(sz.1);
                for corner_x in [m.pos.x, m.pos.x + u16::from(sz.0) - 1] {
                    if corner_x == ext.x {
                        continue;
                    }
                    let corner_cell = sim
                        .world
                        .cell(Pos::new(corner_x, below_y))
                        .map(|c| c.kinetic);
                    assert!(
                        !matches!(
                            corner_cell,
                            Some(crate::factory::world::KineticTile::Shaft { vert: true, .. })
                        ),
                        "({w}x{h}) generator '{}' at {:?} has off-by-one vertical shaft at corner ({}, {}) instead of kinetic_port col {}",
                        def.slug,
                        m.pos,
                        corner_x,
                        below_y,
                        ext.x
                    );
                }
            }
        }

        // 2. Every belt tile landing directly on a machine's In port must point INTO the port
        //    (not sideways/away!), and every belt at an Out port must not point back into it.
        for m in sim.world.machines.values() {
            let def = sim.catalog.machine(m.kind);
            for (port_cell, adj_opt, dir, io) in
                m.world_ports(&sim.catalog, scale, sim.world.width, sim.world.height)
            {
                let Some(adj) = adj_opt else { continue };
                let Some(SurfaceTile::Belt {
                    dir: bdir, item, ..
                }) = sim.world.cell(adj).map(|c| c.surface)
                else {
                    continue;
                };
                if io == crate::factory::catalog::PortIo::In && item.is_some() {
                    assert_eq!(
                        bdir,
                        dir.opposite(),
                        "({w}x{h}) belt at {:?} feeding '{}' In port {:?} ({:?}) points {:?} instead of {:?}",
                        adj,
                        def.slug,
                        port_cell,
                        dir,
                        bdir,
                        dir.opposite()
                    );
                }
                if io == crate::factory::catalog::PortIo::Out {
                    assert_ne!(
                        bdir,
                        dir.opposite(),
                        "({w}x{h}) belt at {:?} leaving '{}' Out port {:?} points back into machine",
                        adj,
                        def.slug,
                        port_cell
                    );
                }
            }
        }

        // 3. Recent constructions log populated, bounded <= 8, and coalesces consecutive tiles.
        assert!(
            !sim.recent_builds().is_empty() && sim.recent_builds().len() <= 8,
            "({w}x{h}) recent_builds must be populated and bounded <= 8, got {:?}",
            sim.recent_builds()
        );
    }
    Ok(())
}

// --- Phase 2: Multi-Device CRDT Depot, 4-Friend Negotiation & Time-Travel Trace Tests ---

#[test]
fn multi_device_received_from_and_max_merge_prevent_double_claim() -> Result<(), String> {
    use crate::factory::depot::{
        FactoryDepotManifest, MANIFEST_FLUSH_INTERVAL_MS, RemoteSyncSnapshot, relay_target,
    };
    use crate::factory::persist::{DepotBridge, DepotCounter};
    use std::collections::{BTreeMap, BTreeSet};

    // Verify dynamic Daikoku Relay scaling (1.0x solo, 3.25x 4-friend).
    assert_eq!(relay_target(100, 1), 100);
    assert_eq!(relay_target(100, 4), 325);

    let mut device_a = FactorySim::new(1, 62, 28).map_err(|e| e.to_string())?;
    let mut device_b = FactorySim::new(2, 62, 28).map_err(|e| e.to_string())?;

    // Adoption gate: before sync_adopted == true, dirty manifests are NEVER emitted.
    let zinc = device_a
        .catalog
        .item_id("zinc_ore")
        .ok_or_else(|| "missing zinc_ore".to_string())?;
    device_a.depot.export_item(&device_a.catalog, zinc, 10);
    assert!(device_a.take_dirty_manifest(100_000, true).is_none());

    // Baughn ships 16 zinc_ore to Nero.
    let mut baughn_man = FactoryDepotManifest {
        tech_tier: 2,
        last_active_sec: 1_000,
        ..Default::default()
    };
    baughn_man
        .shipped_to
        .insert(("nero".to_string(), "zinc_ore".to_string()), 16);

    let mut manifests = BTreeMap::new();
    manifests.insert("baughn".to_string(), baughn_man.clone());
    let mut present = BTreeSet::new();
    present.insert("baughn".to_string());
    present.insert("nero".to_string());

    // Device A (Nero desktop) adopts snapshot -> claims 16 zinc atomically into received_from + vault!
    device_a.apply_remote_sync(
        &RemoteSyncSnapshot {
            self_user: "nero".to_string(),
            sync_adopted: true,
            shared_now_sec: 1_000,
            present_peers: present.clone(),
            manifests: manifests.clone(),
        },
        10_000,
    );
    assert_eq!(device_a.depot.available(&device_a.catalog, zinc), 26); // 10 own + 16 claimed
    let flushed_a = device_a
        .take_dirty_manifest(10_000, false)
        .ok_or_else(|| "expected first dirty flush".to_string())?;
    assert_eq!(
        flushed_a
            .received_from
            .get(&("baughn".to_string(), "zinc_ore".to_string()))
            .copied(),
        Some(16)
    );
    // Throttled: second flush within 60s returns None unless forced.
    device_a.slipstream.dirty = true;
    assert!(
        device_a
            .take_dirty_manifest(10_000 + 5_000, false)
            .is_none()
    );
    assert!(
        device_a
            .take_dirty_manifest(10_000 + MANIFEST_FLUSH_INTERVAL_MS, false)
            .is_some()
    );

    // Now fresh Device B (Nero laptop) connects and adopts the server snapshot containing flushed_a!
    manifests.insert("nero".to_string(), flushed_a.clone());
    device_b.apply_remote_sync(
        &RemoteSyncSnapshot {
            self_user: "nero".to_string(),
            sync_adopted: true,
            shared_now_sec: 1_060,
            present_peers: present.clone(),
            manifests: manifests.clone(),
        },
        70_000,
    );
    // Device B MUST adopt 26 (zero double-claim! NOT 26 + 16 = 42!)
    assert_eq!(device_b.depot.available(&device_b.catalog, zinc), 26);

    // Component-wise max() merge: a stale older remote manifest can NEVER regress counters!
    let mut stale_nero = FactoryDepotManifest::default();
    stale_nero.vault.insert(
        "zinc_ore".to_string(),
        DepotCounter {
            exported: 5,
            imported: 0,
        },
    );
    device_b
        .slipstream
        .local_manifest
        .merge_monotonic(&stale_nero);
    assert_eq!(
        device_b
            .slipstream
            .local_manifest
            .vault
            .get("zinc_ore")
            .map(|c| c.exported),
        Some(26)
    );
    assert!(device_a.assert_conservation().is_ok());
    assert!(device_b.assert_conservation().is_ok());
    Ok(())
}

#[test]
fn sla_decay_usurps_stalled_claimer_after_three_sync_cycles() -> Result<(), String> {
    use crate::factory::depot::{
        FactoryDepotManifest, RemoteSyncSnapshot, RoleClaim, SlipstreamState,
    };
    use crate::factory::persist::LocalDepotBridge;
    use crate::factory::world::World;
    use std::collections::{BTreeMap, BTreeSet};

    let cat = Catalog::load_default().map_err(|e| e.to_string())?;
    let mut world = World::new(&cat, 62, 28);
    let mut depot = LocalDepotBridge::default();
    let candidates = vec!["brass_ingot".to_string(), "iron_sheet".to_string()];

    // Alice initially has a higher bid (300) than Bob (200), but ships 0 pods for 3 cycles
    // while Bob demands `brass_ingot`!
    let mut bob = SlipstreamState::default();
    bob.self_user = "bob".to_string();
    bob.sync_adopted = true;
    bob.local_manifest.role_claim = Some(RoleClaim {
        item_slug: "brass_ingot".to_string(),
        has_running_line: true,
        bid_bucket: 200,
        claimed_since_sec: 1_000,
    });

    let mut alice_man = FactoryDepotManifest {
        tech_tier: 3,
        last_active_sec: 1_000,
        role_claim: Some(RoleClaim {
            item_slug: "brass_ingot".to_string(),
            has_running_line: true,
            bid_bucket: 300,
            claimed_since_sec: 900,
        }),
        ..Default::default()
    };
    let present: BTreeSet<String> = ["alice".into(), "bob".into()].into_iter().collect();
    let mut running = BTreeSet::new();
    running.insert("brass_ingot".to_string());

    for cycle in 0..3u64 {
        let now_sec = 1_000 + cycle * 60;
        alice_man.last_active_sec = now_sec;
        // Re-assert Bob contesting `brass_ingot` on cycle 2 once Alice's SLA decays.
        if cycle == 2 {
            bob.local_manifest.role_claim = Some(RoleClaim {
                item_slug: "brass_ingot".to_string(),
                has_running_line: true,
                bid_bucket: 200,
                claimed_since_sec: now_sec,
            });
        }
        let mut manifests = BTreeMap::new();
        manifests.insert("alice".to_string(), alice_man.clone());
        manifests.insert("bob".to_string(), bob.local_manifest.clone());

        bob.apply_remote_sync(
            &cat,
            &mut world,
            &mut depot,
            &RemoteSyncSnapshot {
                self_user: "bob".to_string(),
                sync_adopted: true,
                shared_now_sec: now_sec,
                present_peers: present.clone(),
                manifests,
            },
            vec!["brass_ingot".to_string()],
            &candidates,
            &running,
            200,
            cycle * 60_000,
        );
    }

    // After 3 stalled cycles, Alice's effective bid halved (300 -> 150 < 200), so Bob wins brass_ingot!
    assert_eq!(
        bob.local_manifest
            .role_claim
            .as_ref()
            .map(|c| c.item_slug.as_str()),
        Some("brass_ingot")
    );
    assert!(
        bob.comms
            .iter()
            .any(|c| c.text.contains("flatlined") || c.text.contains("Zero packets")),
        "expected SlackerOverride comms line, got {:?}",
        bob.comms
    );
    Ok(())
}

#[test]
fn trace_record_deflate_and_time_travel_seek_reproduces_exact_state() -> Result<(), String> {
    use crate::factory::trace::{MAX_TRACE_BATCH_BYTES, TraceReplayer};
    use flate2::read::DeflateDecoder;
    use std::io::Read;

    let cat = Catalog::load_default().map_err(|e| e.to_string())?;
    let mut sim = FactorySim::with_catalog(cat.clone(), 99, 62, 28);
    let secret_chat = scan_lines(&[
        "secret_speaker_xyz: SECRET_RAW_CHAT_TOKEN_9876 iron stone coal 1080p!!",
        "other_user_abc: SUPER_PRIVATE_LINE_42 copper zinc brass!",
    ]);

    let mut chunks = Vec::new();
    let mut now_ms = 0u64;
    let mut snapshot_at_target: Option<(u64, u64, usize, String)> = None;
    let target_step = 320u64;

    for step in 0..420u64 {
        now_ms += SIM_TICK_MS;
        let vp = if step >= 200 { (70, 30) } else { (62, 28) };
        sim.set_focus_punch(if (100..150).contains(&step) {
            Some((10, 10, 20, 8))
        } else {
            None
        });
        sim.step(&SimInput {
            viewport: vp,
            now_ms,
            chat_rows: secret_chat.clone(),
            active: true,
        });
        if step == target_step {
            snapshot_at_target = Some((
                now_ms,
                sim.world.tick,
                sim.world.machines.len(),
                sim.brain.active_goal_label.clone(),
            ));
        }
        if let Some(batch) = sim.take_trace_batch(now_ms, false) {
            chunks.push(batch);
        }
    }
    if let Some(batch) = sim.take_trace_batch(now_ms, true) {
        chunks.push(batch);
    }
    assert!(!chunks.is_empty(), "expected at least one trace chunk");

    // 1. Every batch <= 32 KiB AND zero raw chat strings / usernames inside inflated bytes!
    for ch in &chunks {
        assert!(
            ch.payload.len() <= MAX_TRACE_BATCH_BYTES,
            "trace chunk {} bytes exceeds 32 KiB cap",
            ch.payload.len()
        );
        let mut dec = DeflateDecoder::new(ch.payload.as_slice());
        let mut inflated = Vec::new();
        dec.read_to_end(&mut inflated).map_err(|e| e.to_string())?;
        let as_lossy = String::from_utf8_lossy(&inflated);
        assert!(
            !as_lossy.contains("SECRET_RAW_CHAT_TOKEN_9876")
                && !as_lossy.contains("secret_speaker_xyz")
                && !as_lossy.contains("SUPER_PRIVATE_LINE_42"),
            "privacy violation: raw chat text leaked into trace batch!"
        );
    }

    // 2. Time-travel seek reproduces exact tick, machines, conservation, and goal cleanly!
    let (target_ms, expected_tick, expected_machines, _expected_goal) =
        snapshot_at_target.ok_or_else(|| "missing target snapshot".to_string())?;
    let mut replayer = TraceReplayer::load_chunks(cat, &chunks).map_err(|e| e.to_string())?;
    let t0 = std::time::Instant::now();
    let replayed = replayer.seek_to(target_ms).map_err(|e| e.to_string())?;
    let elapsed_ms = t0.elapsed().as_millis();
    assert!(
        elapsed_ms < 200,
        "time-travel seek took {} ms (expected fast replay)",
        elapsed_ms
    );
    assert_eq!(replayed.world.tick, expected_tick);
    assert_eq!(replayed.world.machines.len(), expected_machines);
    assert!(replayed.assert_conservation().is_ok());

    let summary = replayer
        .inspect_summary()
        .ok_or_else(|| "missing replay summary".to_string())?;
    assert_eq!(summary.sim_tick, expected_tick);
    let snippet = replayer
        .export_regression_test_snippet("repro_trace")
        .ok_or_else(|| "missing regression snippet".to_string())?;
    assert!(snippet.contains("fn repro_trace()"));
    Ok(())
}

#[test]
fn trace_seek_after_keyframe_with_steady_chat_matches_live_ledger_and_quarry() -> Result<(), String>
{
    use crate::factory::trace::TraceReplayer;

    let cat = Catalog::load_default().map_err(|e| e.to_string())?;
    let mut sim = FactorySim::with_catalog(cat.clone(), 77, 62, 28);
    // Steady watch-party chat from tick 0 across a resize keyframe at step 60:
    // chat never changes after step 0, so the post-step keyframe at step 0 and
    // step 60 occur AFTER the lone `ChatOreSample` delta!
    let steady_chat = scan_lines(&[
        "kim: episode 03 is 1080p!!",
        "nero: iron copper coal stone zinc 12:34",
        "baughn: WHAT?! brass gears steam!",
    ]);

    let mut chunks = Vec::new();
    let mut now_ms = 1_700_000_000_000u64;
    let mut expected_mined = std::collections::BTreeMap::new();
    let mut expected_quarry = Vec::new();
    let mut target_ms = 0u64;

    for step in 0..160u64 {
        now_ms += SIM_TICK_MS;
        let vp = if step >= 60 { (66, 28) } else { (62, 28) };
        sim.step(&SimInput {
            viewport: vp,
            now_ms,
            chat_rows: steady_chat.clone(),
            active: true,
        });
        if step == 140 {
            target_ms = now_ms;
            expected_mined = sim.world.ledger.mined.clone();
            expected_quarry = sim.quarry.rows.clone();
        }
        if let Some(batch) = sim.take_trace_batch(now_ms, step == 59 || step == 159) {
            chunks.push(batch);
        }
    }
    assert!(chunks.len() >= 2, "expected multiple trace chunks");

    // 1. Full replay: steady chat must hydrate from pre-keyframe sample so mined ledger
    //    and quarry depletion masks match live sim identically!
    let mut replayer =
        TraceReplayer::load_chunks(cat.clone(), &chunks).map_err(|e| e.to_string())?;
    let replayed = replayer.seek_to(target_ms).map_err(|e| e.to_string())?;
    assert_eq!(
        replayed.world.ledger.mined, expected_mined,
        "replayed mined ledger diverged from live steady-chat mining"
    );
    assert_eq!(
        replayed.quarry.rows, expected_quarry,
        "replayed quarry depletion masks diverged from live steady-chat mining"
    );

    // 2. Sibling case (FIFO ring eviction): drop chunk 0 (containing the original tick-0
    //    ChatOreSample) so only chunk 1 (starting with the step-60 resize Keyframe) remains!
    let mut evicted_replayer =
        TraceReplayer::load_chunks(cat, &chunks[1..]).map_err(|e| e.to_string())?;
    let evicted_replayed = evicted_replayer
        .seek_to(target_ms)
        .map_err(|e| e.to_string())?;
    assert_eq!(
        evicted_replayed.world.ledger.mined, expected_mined,
        "post-eviction keyframe replay diverged from live steady-chat mining"
    );
    assert_eq!(
        evicted_replayed.quarry.rows, expected_quarry,
        "post-eviction keyframe quarry masks diverged from live steady-chat mining"
    );
    Ok(())
}

#[test]
fn kinetic_shafts_and_belts_are_built_tile_by_tile() -> Result<(), String> {
    use crate::factory::catalog::Dir;
    use crate::factory::world::{GhostOp, KineticTile, Pos, SurfaceTile};

    let mut sim = FactorySim::new(0x711E_B11D, 78, 34).map_err(|e| e.0)?;
    let shaft_item = sim.catalog.shaft_item;
    let belt_item = sim.catalog.belt_t1_item;
    sim.brain.workers[0].add_item(shaft_item, 8);
    *sim.world.ledger.recipe_out.entry(shaft_item).or_insert(0) += 8;
    sim.brain.workers[0].add_item(belt_item, 8);
    *sim.world.ledger.recipe_out.entry(belt_item).or_insert(0) += 8;

    // Position Isako right next to the start of a 6-tile shaft line + 4-tile belt line.
    sim.brain.workers[0].pos = Pos::new(9, 6);
    let shaft_tiles: Vec<Pos> = (10u16..16).map(|x| Pos::new(x, 6)).collect();
    let belt_tiles: Vec<Pos> = (10u16..14).map(|x| Pos::new(x, 8)).collect();
    for &p in &shaft_tiles {
        sim.world.kinetic_ghosts.insert(
            p,
            GhostOp::BuildShaft {
                horiz: true,
                vert: false,
            },
        );
    }
    for &p in &belt_tiles {
        sim.world.ghosts.insert(
            p,
            GhostOp::BuildBelt {
                dir: Dir::East,
                tier: 1,
                backing_item: belt_item,
            },
        );
    }

    let mut seen_shafts: std::collections::BTreeSet<Pos> = std::collections::BTreeSet::new();
    let mut seen_belts: std::collections::BTreeSet<Pos> = std::collections::BTreeSet::new();
    let mut events: Vec<(u64, Pos, Pos)> = Vec::new();
    let mut busy_build_ticks = 0u32;

    for _ in 0..200 {
        let was_busy = sim.brain.workers[0]
            .stack
            .last()
            .is_some_and(|t| matches!(t, crate::factory::brain::Task::PlaceGhost { .. }));
        if was_busy {
            busy_build_ticks += 1;
        }
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        let isako = sim.brain.workers[0].pos;
        let mut built_this_tick = 0usize;
        for &p in &shaft_tiles {
            if !seen_shafts.contains(&p)
                && matches!(
                    sim.world.cell(p).map(|c| c.kinetic),
                    Some(KineticTile::Shaft { .. })
                )
            {
                seen_shafts.insert(p);
                events.push((sim.world.tick, p, isako));
                built_this_tick += 1;
            }
        }
        for &p in &belt_tiles {
            if !seen_belts.contains(&p)
                && matches!(
                    sim.world.cell(p).map(|c| c.surface),
                    Some(SurfaceTile::Belt { .. })
                )
            {
                seen_belts.insert(p);
                events.push((sim.world.tick, p, isako));
                built_this_tick += 1;
            }
        }
        assert!(
            built_this_tick <= 1,
            "tick {} built {} tiles instantaneously (must be <= 1 tile/tick)!",
            sim.world.tick,
            built_this_tick
        );
        if seen_shafts.len() == shaft_tiles.len() && seen_belts.len() == belt_tiles.len() {
            break;
        }
    }

    assert_eq!(
        seen_shafts.len(),
        shaft_tiles.len(),
        "all 6 shafts must be built"
    );
    assert_eq!(
        seen_belts.len(),
        belt_tiles.len(),
        "all 4 belts must be built"
    );
    assert_eq!(events.len(), 10);
    // 10 logistics tiles × >= 3 visible build ticks each => at least 30 ticks spent in PlaceGhost!
    assert!(
        busy_build_ticks >= 30,
        "expected >= 30 ticks visibly building 10 tiles (>= 3 ticks/tile), got {busy_build_ticks}"
    );

    // Every tile must be built while Isako is physically adjacent (`manhattan <= 1`),
    // strictly tile-by-tile (`gap >= 4` ticks between consecutive placements).
    for (idx, &(tick, pos, isako)) in events.iter().enumerate() {
        assert!(
            isako.manhattan(pos) <= 1,
            "tile {:?} built at tick {} while Isako was at {:?} (distance > 1)",
            pos,
            tick,
            isako
        );
        if idx > 0 {
            let gap = tick.saturating_sub(events[idx - 1].0);
            assert!(
                gap >= 4,
                "tiles {:?} (t={}) and {:?} (t={}) built too rapidly (gap={} < 4 ticks)",
                events[idx - 1].1,
                events[idx - 1].0,
                pos,
                tick,
                gap
            );
        }
    }

    // Also verify Recent Constructions log preserves Day-1 starters + coalesced 6 shafts & 4 belts!
    let log: Vec<(&str, u32)> = sim
        .recent_builds()
        .iter()
        .map(|e| (e.name.as_str(), e.count))
        .collect();
    assert_eq!(
        log,
        vec![
            ("Alcove Workbench", 1),
            ("Starter Mojo", 2),
            ("Shaft", 6),
            ("Belt", 4)
        ],
        "expected starter + coalesced recent_builds, got {log:?}"
    );

    Ok(())
}

#[test]
fn recent_builds_starts_with_starter_fixtures() -> Result<(), String> {
    let sim = FactorySim::new(7, 78, 34).map_err(|e| e.0)?;
    let log: Vec<(&str, u32)> = sim
        .recent_builds()
        .iter()
        .map(|e| (e.name.as_str(), e.count))
        .collect();
    assert_eq!(
        log,
        vec![("Alcove Workbench", 1), ("Starter Mojo", 2)],
        "fresh workshop must pre-seed Recent with Alcove Workbench + 2 Starter Mojos"
    );
    Ok(())
}

#[test]
fn isako_invades_chat_with_chat_pos_and_grumbles_when_mining() -> Result<(), String> {
    use crate::factory::catalog::BarkEvent;
    use crate::factory::world::FxKind;

    // 1. Live upper-third chat containing iron/stone/coal -> Isako invades chat with
    //    `WorkerView::chat_pos == Some((col, row))` and emits `BarkEvent::ManualMining`.
    let mut sim = FactorySim::new(99, 78, 34).map_err(|e| e.0)?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    let mut saw_chat_pos: Option<(u16, u16)> = None;
    let mut saw_manual_bark = false;
    for step in 0..80u64 {
        let out = sim.step(&SimInput {
            viewport: (78, 34),
            now_ms: (step + 1) * SIM_TICK_MS,
            chat_rows: chat.clone(),
            active: true,
        });
        if let Some(cp) = out.workers.first().and_then(|w| w.chat_pos) {
            saw_chat_pos = Some(cp);
        }
        if out.fx.iter().any(|fx| {
            matches!(
                fx.kind,
                FxKind::Bark {
                    event: BarkEvent::ManualMining,
                    ..
                }
            )
        }) {
            saw_manual_bark = true;
        }
    }
    assert!(
        saw_chat_pos.is_some(),
        "Isako must report WorkerView::chat_pos = Some((col, row)) while mining live chat"
    );
    assert!(
        saw_manual_bark,
        "Isako must emit BarkEvent::ManualMining while hand-mining chat logs"
    );

    // 2. Vowel-only chat (stone only) while seeking iron_ore -> emits `BarkEvent::MissingOre`!
    let mut sim2 = FactorySim::new(100, 78, 34).map_err(|e| e.0)?;
    let iron = sim2.catalog.item_id("iron_ore").ok_or("missing iron_ore")?;
    let vowel_chat = scan_lines(&["aeiou aeiou aeiou", "eee aaa ooo uuu"]);
    sim2.quarry.sync_rows(&vowel_chat);
    sim2.brain.workers[0].stack.clear();
    sim2.brain.workers[0]
        .stack
        .push(crate::factory::brain::Task::MineChat {
            target_ore: Some(iron),
            ores_needed: 4,
            ticks_budget: 24,
            cooldown: 0,
        });
    let mut saw_missing_bark = false;
    let mut saw_vowel_chat_pos = false;
    for _ in 0..20 {
        sim2.step_one_tick(&vowel_chat);
        let snap = sim2.snapshot_view();
        if snap.workers[0].chat_pos.is_some() {
            saw_vowel_chat_pos = true;
        }
        if snap.fx.iter().any(|fx| {
            matches!(
                fx.kind,
                FxKind::Bark {
                    event: BarkEvent::MissingOre,
                    ..
                }
            )
        }) {
            saw_missing_bark = true;
        }
    }
    assert!(saw_vowel_chat_pos);
    assert!(
        saw_missing_bark,
        "mining vowel-only chat when seeking iron_ore must trigger BarkEvent::MissingOre"
    );
    sim2.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn floor_pile_stash_and_pickup_conserve_mass_and_grumble() -> Result<(), String> {
    use crate::factory::catalog::BarkEvent;
    use crate::factory::world::FxKind;

    let mut sim = FactorySim::new(123, 78, 34).map_err(|e| e.0)?;
    // Out at the chat seam, a long way from the alcove and with no crates, she has a
    // full load of junk but needs somewhere to put the stone she's sent to mine.
    let leather = sim.catalog.leather_item;
    sim.brain.workers[0].add_item(leather, 14);
    *sim.world.ledger.depot_imported.entry(leather).or_insert(0) += 14;
    sim.brain.workers[0].pos = Pos::new(8, 10);
    sim.brain.workers[0].stack.clear();

    let mut saw_floor_stash_bark = false;
    let mut pile_pos = None;
    for _ in 0..80 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.world.fx_ring.iter().any(|fx| {
            matches!(
                fx.kind,
                FxKind::Bark {
                    event: BarkEvent::FloorStash,
                    ..
                }
            )
        }) {
            saw_floor_stash_bark = true;
        }
        if let Some((p, _)) = sim.world.find_floor_pile_for_item(leather) {
            pile_pos = Some(p);
            break;
        }
    }
    let p = pile_pos.ok_or("expected Isako to drop her load onto a SurfaceTile::FloorPile")?;
    assert!(
        saw_floor_stash_bark,
        "dropping a FloorPile must emit BarkEvent::FloorStash"
    );

    // Place a StorageCrate and verify FloorPile pickup + conservation stays exact!
    let crate_id = sim
        .catalog
        .machine_id("storage_crate")
        .ok_or("missing storage_crate")?;
    let crate_item = sim.catalog.machine(crate_id).item;
    *sim.world.ledger.recipe_out.entry(crate_item).or_insert(0) += 1;
    let crate_pos = Pos::new(25, 10);
    assert!(
        sim.world
            .place_machine_raw(&sim.catalog, crate_id, crate_pos, None, None)
            .is_some()
    );
    let took = sim.world.take_floor_pile(p, leather, 32);
    assert!(took > 0);
    sim.brain.workers[0].add_item(leather, took);
    assert!(
        matches!(
            sim.world.cell(p).map(|c| c.surface),
            Some(SurfaceTile::Empty)
        ),
        "emptied FloorPile must return tile to SurfaceTile::Empty"
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

/// With a crate close by, that's where the junk goes, not on the ground.
#[test]
fn full_pockets_are_emptied_into_a_crate_nearby() -> Result<(), String> {
    let mut sim = FactorySim::new(123, 78, 34).map_err(|e| e.0)?;
    let leather = sim.catalog.leather_item;
    let crate_id = sim.catalog.machine_id("storage_crate").ok_or("no crate")?;
    let crate_item = sim.catalog.machine(crate_id).item;
    *sim.world.ledger.recipe_out.entry(crate_item).or_insert(0) += 1;
    sim.world
        .place_machine_raw(&sim.catalog, crate_id, Pos::new(12, 10), None, None)
        .ok_or("no space for the crate")?;
    sim.brain.workers[0].add_item(leather, 14);
    *sim.world.ledger.depot_imported.entry(leather).or_insert(0) += 14;
    sim.brain.workers[0].pos = Pos::new(8, 10);
    sim.brain.workers[0].stack.clear();
    for _ in 0..80 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        assert!(sim.world.find_floor_pile_for_item(leather).is_none());
        let stored = sim
            .world
            .machines
            .values()
            .find(|m| m.kind == crate_id)
            .and_then(|m| m.inputs.get(&leather));
        if stored == Some(&14) {
            assert_eq!(sim.brain.workers[0].count(leather), 0);
            return Ok(());
        }
    }
    Err("the crate was never used".to_string())
}

#[test]
fn chat_mining_respects_exposed_frontier_and_walks_without_teleporting() -> Result<(), String> {
    // 1. Coal ('s') at col 0..3 buried behind solid stone ('a') at cols 4..11:
    //    seeking `coal` MUST mine exposed east-side stone FIRST (never tunnel straight to coal!).
    let mut sim = FactorySim::new(201, 78, 34).map_err(|e| e.0)?;
    let coal = sim.catalog.coal_item;
    let stone = sim.catalog.stone_item;
    let buried_chat = scan_lines(&["ssssaaaaaaaa"]);
    sim.quarry.sync_rows(&buried_chat);
    sim.brain.workers[0].stack.clear();
    sim.brain.workers[0]
        .stack
        .push(crate::factory::brain::Task::MineChat {
            target_ore: Some(coal),
            ores_needed: 1,
            ticks_budget: 140,
            cooldown: 0,
        });

    let mut prev_chat_pos: Option<(u16, u16)> = None;
    let mut mined_stone_before_coal = false;
    let mut coal_mined = false;
    for _ in 0..120 {
        let prev_stone = sim.world.ledger.mined.get(&stone).copied().unwrap_or(0);
        let prev_coal = sim.world.ledger.mined.get(&coal).copied().unwrap_or(0);
        sim.step_one_tick(&buried_chat);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        let cur_stone = sim.world.ledger.mined.get(&stone).copied().unwrap_or(0);
        let cur_coal = sim.world.ledger.mined.get(&coal).copied().unwrap_or(0);

        if cur_coal > prev_coal {
            assert!(
                mined_stone_before_coal,
                "tunneled directly to buried coal behind solid stone without clearing stone first!"
            );
            coal_mined = true;
            break;
        }
        if cur_stone > prev_stone {
            mined_stone_before_coal = true;
        }
        let cp = sim.snapshot_view().workers[0].chat_pos;
        if let (Some(a), Some(b)) = (prev_chat_pos, cp) {
            let step = a.0.abs_diff(b.0) + a.1.abs_diff(b.1);
            assert!(
                step <= 2,
                "Isako teleported inside chat from {:?} to {:?} (delta={} > 2 tiles/tick)",
                a,
                b,
                step
            );
        }
        prev_chat_pos = cp;
    }
    assert!(
        mined_stone_before_coal,
        "expected Isako to clear exposed stone before reaching buried coal"
    );
    assert!(
        coal_mined,
        "expected Isako to eventually dig through stone and mine the buried coal"
    );

    // 2. Wide row with target at col 0 separated by spaces from east border col 24:
    //    Isako MUST enter near the east border and walk smoothly (<= 2 tiles/tick), NEVER teleport!
    let mut sim2 = FactorySim::new(202, 78, 34).map_err(|e| e.0)?;
    let wide_chat = scan_lines(&["s                       a"]);
    sim2.quarry.sync_rows(&wide_chat);
    sim2.brain.workers[0].stack.clear();
    sim2.brain.workers[0]
        .stack
        .push(crate::factory::brain::Task::MineChat {
            target_ore: Some(coal),
            ores_needed: 1,
            ticks_budget: 80,
            cooldown: 0,
        });
    let mut saw_first_pos: Option<(u16, u16)> = None;
    let mut prev2: Option<(u16, u16)> = None;
    let mut walk_ticks = 0u32;
    for _ in 0..40 {
        sim2.step_one_tick(&wide_chat);
        let cp = sim2.snapshot_view().workers[0].chat_pos;
        if let Some(cur) = cp {
            if saw_first_pos.is_none() {
                saw_first_pos = Some(cur);
                assert!(
                    cur.0 >= 20,
                    "Isako teleported straight to col {} instead of entering from east border!",
                    cur.0
                );
            }
            if let Some(p) = prev2 {
                let delta = p.0.abs_diff(cur.0) + p.1.abs_diff(cur.1);
                assert!(
                    delta <= 2,
                    "Isako teleported inside chat from {:?} to {:?} (delta={} > 2)",
                    p,
                    cur,
                    delta
                );
                if delta > 0 {
                    walk_ticks += 1;
                }
            }
            prev2 = Some(cur);
        }
    }
    assert!(
        walk_ticks >= 5,
        "expected smooth multi-tick walking across empty chat space, got {walk_ticks} walk ticks"
    );
    Ok(())
}

#[test]
fn blueprint_designations_reveal_progressively_one_tile_per_tick() -> Result<(), String> {
    use crate::factory::layout::{PlannedNet, PlannedNode, plan_blueprint};

    let mut sim = FactorySim::new(203, 78, 34).map_err(|e| e.0)?;
    // Simulate a previous blueprint that left `chalk_revealed` elevated before clearing.
    sim.world.chalk_revealed = 20;

    let smelter = sim
        .catalog
        .machine_id("burner_smelter")
        .ok_or("missing smelter")?;
    let press = sim
        .catalog
        .machine_id("mechanical_press")
        .ok_or("missing press")?;
    let ingot = sim.catalog.item_id("iron_ingot").ok_or("missing ingot")?;
    let smelt_r = sim.catalog.recipes_producing(ingot).next().map(|r| r.id);
    let sheet = sim.catalog.item_id("iron_sheet").ok_or("missing sheet")?;
    let press_r = sim.catalog.recipes_producing(sheet).next().map(|r| r.id);

    let nodes = vec![
        PlannedNode {
            kind: smelter,
            recipe: smelt_r,
            target_ore: None,
            layer: 1,
        },
        PlannedNode {
            kind: press,
            recipe: press_r,
            target_ore: None,
            layer: 2,
        },
    ];
    let nets = vec![PlannedNet {
        src: 0,
        dst: 1,
        item: ingot,
    }];
    let report = plan_blueprint(
        &sim.catalog,
        &mut sim.world,
        nodes,
        &nets,
        sim.catalog.belt_t1_item,
    );
    assert!(
        report.ghosts_emitted >= 5,
        "expected >= 5 ghosts emitted, got {}",
        report.ghosts_emitted
    );
    // Right after planning, zero newly emitted ghosts may snap onto screen instantaneously!
    assert_eq!(
        sim.world.chalk_revealed, 0,
        "newly planned blueprint must start at chalk_revealed == 0, not snap all {} ghosts!",
        sim.world.chalk_revealed
    );

    // Stepping tick-by-tick must reveal at most +1 ghost per tick!
    let mut prev = sim.world.chalk_revealed;
    for tick in 1..=5u64 {
        sim.step_one_tick(&[]);
        let now = sim.world.chalk_revealed;
        assert!(
            now <= prev.saturating_add(1),
            "tick {tick} revealed {} ghosts at once (prev={prev}, now={now}); must be <= 1/tick",
            now.saturating_sub(prev)
        );
        prev = now;
    }
    assert_eq!(prev, 5, "after 5 ticks exactly 5 ghosts should be revealed");
    Ok(())
}

#[test]
fn shrinking_viewport_keeps_alcove_workbench_on_screen() -> Result<(), String> {
    let mut sim = FactorySim::new(204, 78, 34).map_err(|e| e.0)?;
    let wb_kind = sim.catalog.starter_kit.workbench_machine;
    let wb_sz = sim
        .catalog
        .machine(wb_kind)
        .effective_size(sim.grid_scale());

    // Shrink viewport width sharply from 78 -> 48 (user widened chat pane).
    for step in 0..12u64 {
        sim.step(&SimInput {
            viewport: (48, 34),
            now_ms: (step + 1) * SIM_TICK_MS,
            chat_rows: Vec::new(),
            active: true,
        });
    }

    let living = sim.world.zones.living;
    assert!(
        living.right() <= 48,
        "Living Space {:?} clipped past shrunk viewport width 48!",
        living
    );
    let wb = sim
        .world
        .machines
        .values()
        .find(|m| m.kind == wb_kind)
        .ok_or("missing workbench")?;
    assert!(
        wb.pos.x + u16::from(wb_sz.0) <= 48,
        "alcove_workbench at {:?} (size {:?}) clipped past shrunk viewport width 48!",
        wb.pos,
        wb_sz
    );
    assert!(
        living.contains(wb.pos),
        "alcove_workbench {:?} must remain inside re-anchored Living Space {:?}",
        wb.pos,
        living
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn trace_replayer_skips_legacy_incompatible_chunks_and_exposes_item_codes_and_carrying()
-> Result<(), String> {
    use crate::factory::trace::{RawTraceChunk, TraceReplayer};

    let mut sim = FactorySim::new(205, 78, 34).map_err(|e| e.0)?;
    // Every catalog item has an ASCII alphanumeric designation code.
    for item in &sim.catalog.items {
        assert!(item.code.is_ascii_alphanumeric());
    }
    // Carrying reflects held item for both Isako and Mojos.
    let stone = sim.catalog.stone_item;
    sim.brain.workers[0].add_item(stone, 5);
    *sim.world.ledger.mined.entry(stone).or_insert(0) += 5;
    sim.brain.workers[1].add_item(sim.catalog.coal_item, 1);
    *sim.world
        .ledger
        .mined
        .entry(sim.catalog.coal_item)
        .or_insert(0) += 1;
    let snap = sim.snapshot_view();
    assert_eq!(snap.workers[0].carrying, Some(stone));
    assert_eq!(snap.workers[1].carrying, Some(sim.catalog.coal_item));

    // TraceReplayer::load_chunks skips an older undecodable/corrupt chunk cleanly if valid chunks follow.
    sim.step(&SimInput {
        viewport: (78, 34),
        now_ms: 1_000,
        chat_rows: Vec::new(),
        active: true,
    });
    let valid_chunk = sim
        .take_trace_batch(1_000, true)
        .ok_or("expected valid trace chunk")?;
    let bogus_legacy = RawTraceChunk {
        session_id: 1,
        seq: 0,
        first_wall_ms: 100,
        last_wall_ms: 200,
        payload: vec![0xDE, 0xAD, 0xBE, 0xEF],
    };
    let mut replayer =
        TraceReplayer::load_chunks(sim.catalog.clone(), &[bogus_legacy, valid_chunk])
            .map_err(|e| e.to_string())?;
    let replayed = replayer.seek_to(1_000).map_err(|e| e.to_string())?;
    assert_eq!(replayed.world.tick, sim.world.tick);
    Ok(())
}

#[test]
fn backed_up_smelter_is_not_fed_while_downstream_press_is_blocked() -> Result<(), String> {
    use crate::factory::catalog::Dir;
    use crate::factory::world::{KineticTile, Pos, SurfaceTile};

    let mut sim = FactorySim::new(206, 78, 34).map_err(|e| e.0)?;
    let smelter_id = sim
        .catalog
        .machine_id("burner_smelter")
        .ok_or("missing smelter")?;
    let press_id = sim
        .catalog
        .machine_id("mechanical_press")
        .ok_or("missing press")?;
    let wind_id = sim
        .catalog
        .machine_id("windmill")
        .ok_or("missing windmill")?;
    let crate_id = sim
        .catalog
        .machine_id("storage_crate")
        .ok_or("missing crate")?;
    let ingot = sim.catalog.item_id("iron_ingot").ok_or("missing ingot")?;
    let sheet = sim.catalog.item_id("iron_sheet").ok_or("missing sheet")?;
    let iron_ore = sim.catalog.item_id("iron_ore").ok_or("missing iron_ore")?;
    let coal = sim.catalog.coal_item;
    let belt_item = sim.catalog.belt_t1_item;
    let shaft_item = sim.catalog.shaft_item;
    let smelt_r = sim.catalog.recipes_producing(ingot).next().map(|r| r.id);
    let press_r = sim.catalog.recipes_producing(sheet).next().map(|r| r.id);

    // Place Windmill at (15, 1) -> shaft down (17, 4..=5) -> Press at (15, 6),
    // Smelter at (7, 6) -> 3-tile belt (12, 7)..=(14, 7) feeding Press West In port (15, 7),
    // and StorageCrate at (26, 6). Account every placed item in ledger.
    let wind_uid = sim
        .world
        .place_machine_raw(&sim.catalog, wind_id, Pos::new(15, 1), None, None)
        .ok_or("place windmill")?;
    *sim.world
        .ledger
        .recipe_out
        .entry(sim.catalog.machine(wind_id).item)
        .or_insert(0) += 1;
    let _ = wind_uid;

    for y in 4u16..=5 {
        if let Some(c) = sim.world.cell_mut(Pos::new(17, y)) {
            c.kinetic = KineticTile::Shaft {
                horiz: false,
                vert: true,
                backing_item: shaft_item,
            };
        }
        *sim.world.ledger.recipe_out.entry(shaft_item).or_insert(0) += 1;
    }

    let smelter_uid = sim
        .world
        .place_machine_raw(&sim.catalog, smelter_id, Pos::new(7, 6), smelt_r, None)
        .ok_or("place smelter")?;
    *sim.world
        .ledger
        .recipe_out
        .entry(sim.catalog.machine(smelter_id).item)
        .or_insert(0) += 1;

    let press_uid = sim
        .world
        .place_machine_raw(&sim.catalog, press_id, Pos::new(15, 6), press_r, None)
        .ok_or("place press")?;
    *sim.world
        .ledger
        .recipe_out
        .entry(sim.catalog.machine(press_id).item)
        .or_insert(0) += 1;

    let _crate_uid = sim
        .world
        .place_machine_raw(&sim.catalog, crate_id, Pos::new(26, 6), None, None)
        .ok_or("place crate")?;
    *sim.world
        .ledger
        .recipe_out
        .entry(sim.catalog.machine(crate_id).item)
        .or_insert(0) += 1;

    // Fill the 3-tile Smelter -> Press belt with backed-up iron_ingots!
    for x in 12u16..=14 {
        if let Some(c) = sim.world.cell_mut(Pos::new(x, 7)) {
            c.surface = SurfaceTile::Belt {
                dir: Dir::East,
                tier: 1,
                backing_item: belt_item,
                item: Some((ingot, 0)),
            };
        }
        *sim.world.ledger.recipe_out.entry(belt_item).or_insert(0) += 1;
        *sim.world.ledger.recipe_out.entry(ingot).or_insert(0) += 1;
    }

    // Saturate Press input & block Press output with 17 iron_sheets!
    if let Some(p) = sim.world.machines.get_mut(&press_uid) {
        p.inputs.insert(ingot, 8);
        p.outputs.insert(sheet, 17);
        p.blocked_ticks = 20;
    }
    *sim.world.ledger.recipe_out.entry(ingot).or_insert(0) += 8;
    *sim.world.ledger.recipe_out.entry(sheet).or_insert(0) += 17;

    // Stock Isako right beside the Smelter with coal + iron_ore so an unfixed gofer
    // would immediately feed the backed-up Smelter!
    sim.brain.workers[0].pos = Pos::new(8, 9);
    sim.brain.workers[0].add_item(coal, 8);
    sim.brain.workers[0].add_item(iron_ore, 8);
    *sim.world.ledger.mined.entry(coal).or_insert(0) += 8;
    *sim.world.ledger.mined.entry(iron_ore).or_insert(0) += 8;
    sim.brain.workers[0].stack.clear();
    // Prevent director from spawning new blueprints so we test pure gofer/relief behavior.
    sim.world.unlocked_machines.clear();

    // Whoever gets round to it: that needn't be Isako, nor right away.
    let mut press_drained = false;
    for _ in 0..600 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        let press_out = sim
            .world
            .machines
            .get(&press_uid)
            .and_then(|m| m.outputs.get(&sheet).copied())
            .unwrap_or(0);
        if press_out < 17 {
            press_drained = true;
            break;
        }
        let smelter = sim
            .world
            .machines
            .get(&smelter_uid)
            .ok_or("smelter vanished")?;
        assert!(
            smelter.fuel_qty == 0 && smelter.inputs.is_empty(),
            "somebody fed the backed-up Smelter (fuel={}, inputs={:?}) while downstream Press was blocked with {press_out} sheets!",
            smelter.fuel_qty,
            smelter.inputs
        );
    }

    assert!(
        press_drained,
        "nobody relieved the blocked downstream Press"
    );
    Ok(())
}

#[test]
fn isako_scoops_from_live_belt_and_barks_never_claim_missing_owned_machines() -> Result<(), String>
{
    use crate::factory::catalog::{BarkEvent, Dir};
    use crate::factory::world::{Pos, SurfaceTile};

    let cat = Catalog::load_default().map_err(|e| e.0)?;

    // 1. State-grounded barks: SlowHandCraft, FloorStash, ManualMining, MissingOre
    //    must never falsely claim Isako lacks a Press, Crate, or Gantry she may already own!
    for (ev, forbidden) in [
        (BarkEvent::SlowHandCraft, &["press", "plate"][..]),
        (
            BarkEvent::FloorStash,
            &["no crates yet", "still no storage crate"][..],
        ),
        (BarkEvent::ManualMining, &["gantry"][..]),
        (BarkEvent::MissingOre, &["no iron"][..]),
    ] {
        let lines = cat.barks.get(&ev).ok_or("missing bark pool")?;
        for line in lines {
            let lower = line.to_ascii_lowercase();
            for bad in forbidden {
                assert!(
                    !lower.contains(bad),
                    "bark {ev:?} line {line:?} contains state-inaccurate claim {bad:?}"
                );
            }
        }
    }

    // 2. Factorio-style direct pickup off a live (non-dead-end) belt carrying a needed item!
    let mut sim = FactorySim::new(207, 78, 34).map_err(|e| e.0)?;
    let ingot = sim.catalog.item_id("iron_ingot").ok_or("missing ingot")?;
    let belt_item = sim.catalog.belt_t1_item;
    // Place a 4-tile live belt loop/segment with an iron_ingot moving on (12, 10) (NOT a dead end!).
    for x in 12u16..=15 {
        if let Some(c) = sim.world.cell_mut(Pos::new(x, 10)) {
            c.surface = SurfaceTile::Belt {
                dir: Dir::East,
                tier: 1,
                backing_item: belt_item,
                item: if x == 12 { Some((ingot, 1)) } else { None },
            };
        }
        *sim.world.ledger.recipe_out.entry(belt_item).or_insert(0) += 1;
    }
    *sim.world.ledger.recipe_out.entry(ingot).or_insert(0) += 1;

    // Place a Press ghost requiring iron_ingot indirectly? Even cleaner: put a macro_project
    // needing 1 iron_ingot so push_resolve_need runs Step B directly!
    sim.world.unlocked_machines.clear();
    sim.world.macro_project = Some(crate::factory::world::ProjectEscrow {
        milestone: sim.catalog.milestones[0].id,
        required: [(ingot, 1)].into_iter().collect(),
        delivered: std::collections::BTreeMap::new(),
        site_pos: sim.world.workbench_pos(&sim.catalog),
    });
    sim.brain.workers[0].pos = Pos::new(13, 11);
    sim.brain.workers[0].stack.clear();

    let mut scooped = false;
    for _ in 0..20 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.brain.workers[0].count(ingot) > 0
            || sim
                .world
                .macro_project
                .as_ref()
                .is_none_or(|e| e.delivered.get(&ingot).copied().unwrap_or(0) >= 1)
        {
            scooped = true;
            break;
        }
    }
    assert!(
        scooped,
        "expected Isako to scoop iron_ingot directly off a live moving belt!"
    );
    Ok(())
}

#[test]
fn marginal_scarcity_protects_scarce_wood_and_sells_overgrown_seeds() -> Result<(), String> {
    use crate::factory::brain::{
        should_burn_wood_for_charcoal, should_buy_emergency_wood, should_sell_for_scrip,
    };

    let mut sim = FactorySim::new(250, 78, 34).map_err(|e| e.0)?;
    let seed = sim.catalog.tree_seed_item;
    let wood = sim.catalog.wood_log_item;
    let coal = sim.catalog.coal_item;
    let credits = sim.catalog.credit_item;

    // 1. With 0 trees and 2 seeds, marginal scarcity MUST refuse to sell scarce seeds!
    sim.brain.workers[0].add_item(seed, 2);
    *sim.world.ledger.mined.entry(seed).or_insert(0) += 2;
    assert!(
        !should_sell_for_scrip(&sim.catalog, &sim.world, &sim.brain.workers, seed),
        "scarce tree_seed with 0 trees planted must NOT be sold!"
    );

    // 2. With 2 wood and 6 coal, marginal scarcity MUST refuse to burn scarce wood into charcoal!
    sim.brain.workers[0].add_item(wood, 2);
    sim.brain.workers[0].add_item(coal, 6);
    *sim.world.ledger.recipe_out.entry(wood).or_insert(0) += 2;
    *sim.world.ledger.mined.entry(coal).or_insert(0) += 6;
    assert!(
        !should_burn_wood_for_charcoal(&sim.catalog, &sim.world, &sim.brain.workers),
        "must NOT burn scarce wood into charcoal when coal is stocked!"
    );

    // 3. With 0 trees, 0 wood, and 20 credits, emergency wood purchase IS allowed!
    sim.brain.workers[0].take_item(wood, 2);
    *sim.world.ledger.recipe_in.entry(wood).or_insert(0) += 2;
    sim.brain.workers[0].add_item(credits, 20);
    *sim.world.ledger.recipe_out.entry(credits).or_insert(0) += 20;
    assert!(
        should_buy_emergency_wood(&sim.catalog, &sim.world, &sim.brain.workers),
        "empty grove + 0 wood + 20c should permit emergency wood purchase"
    );

    // 4. Plant 3 trees in the grove & give 10 surplus seeds + abundant 36 wood & 0 coal:
    //    - Emergency wood purchase MUST turn OFF once trees exist!
    //    - Overgrown seeds MUST become sellable for credit_scrip!
    //    - Abundant wood with 0 coal MUST allow charcoal kiln!
    for _ in 0..3 {
        let p = sim
            .world
            .find_grove_plant_pos()
            .ok_or("missing grove slot")?;
        assert!(sim.world.plant_tree(p));
        *sim.world.ledger.mined.entry(seed).or_insert(0) += 1;
    }
    sim.brain.workers[0].take_item(credits, 20);
    *sim.world.ledger.recipe_in.entry(credits).or_insert(0) += 20;
    sim.brain.workers[0].add_item(seed, 10);
    *sim.world.ledger.mined.entry(seed).or_insert(0) += 10;
    sim.brain.workers[0].take_item(coal, 6);
    *sim.world.ledger.recipe_in.entry(coal).or_insert(0) += 6;
    sim.brain.workers[0].add_item(wood, 36);
    *sim.world.ledger.recipe_out.entry(wood).or_insert(0) += 36;

    assert!(
        !should_buy_emergency_wood(&sim.catalog, &sim.world, &sim.brain.workers),
        "must NOT buy emergency wood once grove has planted trees!"
    );
    assert!(
        should_sell_for_scrip(&sim.catalog, &sim.world, &sim.brain.workers, seed),
        "overgrown seeds with >= 3 planted trees should be sold for credit_scrip!"
    );
    assert!(
        should_burn_wood_for_charcoal(&sim.catalog, &sim.world, &sim.brain.workers),
        "abundant wood with 0 coal should allow charcoal kiln!"
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn tree_farm_plant_grow_chop_conserves_mass_and_builds_wooden_windmill() -> Result<(), String> {
    let mut sim = FactorySim::new(251, 78, 34).map_err(|e| e.0)?;
    // Chat rich in periods (`.`) + ores so Isako mines tree_seed, plants Timber Grove,
    // grows & chops trees, builds Trade Post, buys sail_cloth, and crafts Windmill + Crate!
    let chat = scan_lines(&[
        "alice: iron. coal. stone... ok. fine. done.",
        "bob: build. press. smelter... belt. wood. gears.",
        "carol: wind. sail. logs... trade. scrip. power.",
    ]);
    sim.quarry.sync_rows(&chat);

    let mut saw_tree_planted = false;
    let mut saw_trade_parcel = false;
    for tick in 0..8_000u64 {
        sim.step_one_tick(&chat);
        if tick % 20 == 0 {
            sim.assert_conservation().map_err(|e| e.to_string())?;
        }
        if sim.world.tree_count() > 0 {
            saw_tree_planted = true;
        }
        if sim
            .world
            .fx_ring
            .iter()
            .any(|fx| matches!(fx.kind, crate::factory::world::FxKind::TradeParcel { .. }))
        {
            saw_trade_parcel = true;
        }
        let has_windmill = sim
            .catalog
            .machine_id("windmill")
            .is_some_and(|w| sim.world.machine_count(w) > 0);
        let has_trade_post = sim
            .catalog
            .machine_id("trade_post")
            .is_some_and(|t| sim.world.machine_count(t) > 0);
        if saw_tree_planted && saw_trade_parcel && has_windmill && has_trade_post {
            break;
        }
    }

    sim.assert_conservation().map_err(|e| e.to_string())?;
    assert!(
        saw_tree_planted,
        "Isako must plant seeds into the Timber Grove"
    );
    assert!(
        saw_trade_parcel,
        "Isako must execute trades at Trade Post emitting FxKind::TradeParcel"
    );
    let wind_id = sim
        .catalog
        .machine_id("windmill")
        .ok_or("missing windmill")?;
    assert!(
        sim.world.machine_count(wind_id) >= 1,
        "Isako must craft wooden + sail_cloth Windmill via grove + Trade Post"
    );
    Ok(())
}

#[test]
fn provisions_buff_and_parallel_crusher_dual_smelters_work() -> Result<(), String> {
    let mut sim = FactorySim::new(252, 78, 34).map_err(|e| e.0)?;
    let tp_id = sim
        .catalog
        .machine_id("trade_post")
        .ok_or("missing trade_post")?;
    let tp_pos = Pos::new(40, 12);
    assert!(
        sim.world
            .place_machine_raw(&sim.catalog, tp_id, tp_pos, None, None)
            .is_some()
    );
    *sim.world
        .ledger
        .recipe_out
        .entry(sim.catalog.machine(tp_id).item)
        .or_insert(0) += 1;

    // 1. Give Isako surplus credits -> she orders & consumes Canned Coffee, activating focus buff!
    let credits = sim.catalog.credit_item;
    sim.brain.workers[0].add_item(credits, 60);
    *sim.world.ledger.recipe_out.entry(credits).or_insert(0) += 60;
    sim.world.unlocked_machines.clear();
    sim.brain.workers[0].stack.clear();

    let mut buff_activated = false;
    for _ in 0..80 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.world.focus_buff_ticks > 0 && sim.world.focus_q8 > 256 {
            buff_activated = true;
            break;
        }
    }
    assert!(
        buff_activated,
        "expected Isako to order & consume a provision activating focus_q8 > 256"
    );
    assert!(sim.stock_summary().active_provision.is_some());

    // 2. Unlock & place Windmill + shaft + Millstone Crusher + 1 Burner Smelter ->
    //    Director scales to 2nd Smelter behind Crusher (1:2 ratio)!
    let wind_id = sim
        .catalog
        .machine_id("windmill")
        .ok_or("missing windmill")?;
    let crusher_id = sim
        .catalog
        .machine_id("millstone_crusher")
        .ok_or("missing crusher")?;
    let smelter_id = sim
        .catalog
        .machine_id("burner_smelter")
        .ok_or("missing smelter")?;
    let shaft_item = sim.catalog.shaft_item;
    sim.world.unlocked_machines.insert(wind_id);
    sim.world.unlocked_machines.insert(crusher_id);
    sim.world.unlocked_machines.insert(smelter_id);
    assert!(
        sim.world
            .place_machine_raw(&sim.catalog, wind_id, Pos::new(7, 1), None, None)
            .is_some()
    );
    *sim.world
        .ledger
        .recipe_out
        .entry(sim.catalog.machine(wind_id).item)
        .or_insert(0) += 1;
    for y in 4u16..=5 {
        if let Some(c) = sim.world.cell_mut(Pos::new(9, y)) {
            c.kinetic = crate::factory::world::KineticTile::Shaft {
                horiz: false,
                vert: true,
                backing_item: shaft_item,
            };
        }
        *sim.world.ledger.recipe_out.entry(shaft_item).or_insert(0) += 1;
    }
    assert!(
        sim.world
            .place_machine_raw(&sim.catalog, crusher_id, Pos::new(7, 6), None, None)
            .is_some()
    );
    *sim.world
        .ledger
        .recipe_out
        .entry(sim.catalog.machine(crusher_id).item)
        .or_insert(0) += 1;
    assert!(
        sim.world
            .place_machine_raw(&sim.catalog, smelter_id, Pos::new(15, 6), None, None)
            .is_some()
    );
    *sim.world
        .ledger
        .recipe_out
        .entry(sim.catalog.machine(smelter_id).item)
        .or_insert(0) += 1;

    // Trigger Director -> must emit a ghost for a 2nd Burner Smelter behind the Crusher!
    sim.brain.last_director_tick = 0;
    sim.brain.workers[0].stack.clear();
    sim.step_one_tick(&[]);
    let queued_second_smelter = sim.world.ghosts.values().any(|g| {
        matches!(
            g,
            crate::factory::world::GhostOp::BuildMachine { kind, .. } if *kind == smelter_id
        )
    });
    assert!(
        queued_second_smelter,
        "expected Director to queue a 2nd Burner Smelter behind Millstone Crusher (1:2 ratio), ghosts={:?}",
        sim.world.ghosts
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn four_friend_simultaneous_clash_and_cold_join_converge_in_one_round() -> Result<(), String> {
    use crate::factory::depot::{RemoteSyncSnapshot, RoleClaim, SlipstreamState};
    use crate::factory::persist::LocalDepotBridge;
    use crate::factory::world::World;
    use std::collections::{BTreeMap, BTreeSet};

    let cat = Catalog::load_default().map_err(|e| e.0)?;
    let users = ["alice", "bob", "carol", "dave"];
    let candidates: Vec<String> = vec![
        "iron_sheet".into(),
        "cured_belt_strip".into(),
        "brass_ingot".into(),
        "copper_sheet".into(),
    ];
    let present: BTreeSet<String> = users.iter().map(|u| (*u).to_string()).collect();
    let base_sec = 86_400 + 3_600;

    // Test three worst-case simultaneous collision scenarios:
    // 1. 4-way clash on identical slug (`#94` minimal failing case).
    // 2. 4-way simultaneous cold join (`None` claims).
    // 3. Simultaneous 2+2 clash on two slugs.
    let scenarios: [&[Option<usize>; 4]; 3] = [
        &[Some(3), Some(3), Some(3), Some(3)],
        &[None, None, None, None],
        &[Some(0), Some(0), Some(1), Some(1)],
    ];

    for (case_idx, initial) in scenarios.iter().enumerate() {
        let mut states: Vec<SlipstreamState> = (0..4)
            .map(|i| {
                let mut st = SlipstreamState::default();
                st.self_user = users[i].to_string();
                st.sync_adopted = true;
                st.local_manifest.last_active_sec = base_sec;
                st.local_manifest.role_claim = initial[i].map(|idx| RoleClaim {
                    item_slug: candidates[idx].clone(),
                    has_running_line: false,
                    bid_bucket: 100,
                    claimed_since_sec: base_sec.saturating_sub((i as u64) * 30),
                });
                st
            })
            .collect();
        let mut worlds: Vec<World> = (0..4).map(|_| World::new(&cat, 62, 28)).collect();
        let mut depots: Vec<LocalDepotBridge> =
            (0..4).map(|_| LocalDepotBridge::default()).collect();

        // Round 0 must already converge all 4 peers to pairwise-distinct specialties!
        let mut round0_claims = Vec::new();
        for round in 0..2u64 {
            let shared_sec = base_sec + round * 60;
            let mut manifests = BTreeMap::new();
            for (i, u) in users.iter().enumerate() {
                let mut m = states[i].local_manifest.clone();
                m.last_active_sec = shared_sec;
                manifests.insert((*u).to_string(), m);
            }
            for (i, u) in users.iter().enumerate() {
                let snap = RemoteSyncSnapshot {
                    self_user: (*u).to_string(),
                    sync_adopted: true,
                    shared_now_sec: shared_sec,
                    present_peers: present.clone(),
                    manifests: manifests.clone(),
                };
                states[i].apply_remote_sync(
                    &cat,
                    &mut worlds[i],
                    &mut depots[i],
                    &snap,
                    Vec::new(),
                    &candidates,
                    &BTreeSet::new(),
                    100,
                    round * 60_000,
                );
            }
            let claims: Vec<Option<String>> = (0..4)
                .map(|i| {
                    states[i]
                        .local_manifest
                        .role_claim
                        .as_ref()
                        .map(|c| c.item_slug.clone())
                })
                .collect();
            if round == 0 {
                let unique: BTreeSet<String> = claims.iter().flatten().cloned().collect();
                assert_eq!(
                    unique.len(),
                    4,
                    "scenario {case_idx} failed to converge to 4 distinct specialties in 1 round: {claims:?}"
                );
                round0_claims = claims;
            } else {
                assert_eq!(
                    round0_claims, claims,
                    "scenario {case_idx} oscillated on round 1"
                );
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: proptest_cases(32),
        .. ProptestConfig::default()
    })]

    #[test]
    fn proptest_four_friend_export_negotiation_converges_and_derives_identical_comms(
        init_claims in prop::collection::vec(0usize..4, 4..=4),
        bids in prop::collection::vec(100u16..500, 4..=4),
        running in prop::collection::vec(any::<bool>(), 4..=4),
        online_mask in 3u8..=15u8,
        epoch_day in 1u64..365u64,
    ) {
        use std::collections::{BTreeMap, BTreeSet};
        use crate::factory::depot::{RemoteSyncSnapshot, RoleClaim, SlipstreamState};
        use crate::factory::persist::LocalDepotBridge;
        use crate::factory::world::World;

        let cat = Catalog::load_default().map_err(|e| TestCaseError::fail(e.0))?;
        let users = ["alice", "bob", "carol", "dave"];
        let candidates: Vec<String> = vec![
            "iron_sheet".into(),
            "cured_belt_strip".into(),
            "brass_ingot".into(),
            "copper_sheet".into(),
        ];
        let base_sec = epoch_day * 86_400 + 3_600;

        let mut states: Vec<SlipstreamState> = (0..4)
            .map(|i| {
                let mut st = SlipstreamState::default();
                st.self_user = users[i].to_string();
                st.sync_adopted = true;
                st.local_manifest.last_active_sec = base_sec;
                st.local_manifest.role_claim = Some(RoleClaim {
                    item_slug: candidates[init_claims[i]].clone(),
                    has_running_line: running[i],
                    bid_bucket: bids[i],
                    claimed_since_sec: base_sec.saturating_sub((i as u64) * 30),
                });
                st
            })
            .collect();

        let mut present = BTreeSet::new();
        for (i, u) in users.iter().enumerate() {
            if (online_mask & (1 << i)) != 0 {
                present.insert((*u).to_string());
            }
        }

        // Run 3 deterministic sync rounds across all Present peers.
        let mut worlds: Vec<World> = (0..4).map(|_| World::new(&cat, 62, 28)).collect();
        let mut depots: Vec<LocalDepotBridge> = (0..4).map(|_| LocalDepotBridge::default()).collect();
        let mut round2_claims: Vec<Option<String>> = Vec::new();

        for round in 0..3u64 {
            let shared_sec = base_sec + round * 60;
            let mut manifests = BTreeMap::new();
            for (i, u) in users.iter().enumerate() {
                let mut m = states[i].local_manifest.clone();
                if present.contains(*u) {
                    m.last_active_sec = shared_sec;
                } else {
                    // Offline peer is 2 days stale -> must NEVER squat!
                    m.last_active_sec = base_sec.saturating_sub(172_800);
                }
                manifests.insert((*u).to_string(), m);
            }

            for (i, u) in users.iter().enumerate() {
                if !present.contains(*u) {
                    continue;
                }
                let mut run_set = BTreeSet::new();
                if running[i]
                    && let Some(rc) = &states[i].local_manifest.role_claim
                {
                    run_set.insert(rc.item_slug.clone());
                }
                let snap = RemoteSyncSnapshot {
                    self_user: (*u).to_string(),
                    sync_adopted: true,
                    shared_now_sec: shared_sec,
                    present_peers: present.clone(),
                    manifests: manifests.clone(),
                };
                states[i].apply_remote_sync(
                    &cat,
                    &mut worlds[i],
                    &mut depots[i],
                    &snap,
                    Vec::new(),
                    &candidates,
                    &run_set,
                    bids[i],
                    round * 60_000,
                );
            }

            if round == 1 {
                round2_claims = (0..4)
                    .map(|i| {
                        states[i]
                            .local_manifest
                            .role_claim
                            .as_ref()
                            .map(|c| c.item_slug.clone())
                    })
                    .collect();
            }
        }

        // 1. All Present peers MUST hold pairwise distinct specialties after convergence!
        let mut seen = BTreeSet::new();
        for (i, u) in users.iter().enumerate() {
            if !present.contains(*u) {
                continue;
            }
            let slug = states[i]
                .local_manifest
                .role_claim
                .as_ref()
                .map(|c| c.item_slug.clone());
            prop_assert!(slug.is_some());
            if let Some(s) = slug {
                prop_assert!(
                    seen.insert(s.clone()),
                    "duplicate specialty '{}' after convergence among present peers!",
                    s
                );
            }
        }

        // 2. Zero oscillation between round 2 and round 3!
        let round3_claims: Vec<Option<String>> = (0..4)
            .map(|i| {
                states[i]
                    .local_manifest
                    .role_claim
                    .as_ref()
                    .map(|c| c.item_slug.clone())
            })
            .collect();
        prop_assert_eq!(round2_claims, round3_claims);

        // 3. Derived RoleClash banter is identical across every Present peer that observed round 0!
        let first_clash: Vec<Option<(String, String)>> = (0..4)
            .filter(|i| present.contains(users[*i]))
            .map(|i| {
                states[i]
                    .comms
                    .first()
                    .map(|c| (c.speaker_user.clone(), c.text.clone()))
            })
            .collect();
        if let Some(first) = first_clash.first() {
            for other in first_clash.iter().skip(1) {
                prop_assert_eq!(first, other);
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: proptest_cases(32),
        .. ProptestConfig::default()
    })]

    #[test]
    fn proptest_arbitrary_grid_resizes_droughts_and_conservation(
        seed in any::<u64>(),
        w in 45u16..=100,
        h in 24u16..=50,
        shrink_w in 36u16..=60,
        shrink_h in 18u16..=30,
        quiet_chat in any::<bool>(),
    ) {
        let cat = Catalog::load_default().map_err(|e| TestCaseError::fail(e.0))?;
        let mut sim = FactorySim::with_catalog(cat, seed, w, h);
        let chat = if quiet_chat {
            Vec::new()
        } else {
            scan_lines(SAMPLE_WATCH_CHAT)
        };

        let mut now_ms = 0u64;
        for step in 0..400u64 {
            now_ms += SIM_TICK_MS;
            let vp = if (120..260).contains(&step) {
                (shrink_w.min(w), shrink_h.min(h))
            } else {
                (w, h)
            };
            let out = sim.step(&SimInput {
                viewport: vp,
                now_ms,
                chat_rows: chat.clone(),
                active: true,
            });
            prop_assert!(out.dirty);
            assert_can_get_home(&sim).map_err(TestCaseError::fail)?;
            assert_pockets_within_limits(&sim).map_err(TestCaseError::fail)?;

            // Verify every placed machine is strictly in-bounds and non-overlapping.
            for m in sim.world.machines.values() {
                let sz = sim.catalog.machine(m.kind).effective_size(sim.grid_scale());
                prop_assert!(m.pos.x + u16::from(sz.0) <= sim.world.width);
                prop_assert!(m.pos.y + u16::from(sz.1) <= sim.world.height);
                for dy in 0..sz.1 {
                    for dx in 0..sz.0 {
                        let p = Pos::new(m.pos.x + u16::from(dx), m.pos.y + u16::from(dy));
                        let cell = sim.world.cell(p);
                        let ok_part = matches!(
                            cell.map(|c| c.surface),
                            Some(SurfaceTile::MachinePart { machine_uid, .. }) if machine_uid == m.uid
                        );
                        prop_assert!(ok_part);
                    }
                }
            }

            if step % 25 == 0 {
                let c = sim.assert_conservation();
                prop_assert!(c.is_ok(), "conservation violated at step {}: {:?}", step, c);
            }
        }
        let final_c = sim.assert_conservation();
        prop_assert!(final_c.is_ok(), "final conservation violated: {:?}", final_c);
    }

    // --- Layer 3: Scaled-Quantity E2E Progression Proptest ---

    #[test]
    fn proptest_scaled_e2e_progression_and_conservation(
        seed in any::<u64>(),
        w in 52u16..=86,
        h in 26u16..=38,
    ) {
        let base_cat = Catalog::load_default().map_err(|e| TestCaseError::fail(e.0))?;
        let scaled = base_cat.scaled_for_e2e_test(100);
        let mut sim = FactorySim::with_catalog(scaled, seed, w, h);
        let chat = scan_lines(SAMPLE_WATCH_CHAT);
        sim.quarry.sync_rows(&chat);

        for tick in 0..3_500u64 {
            sim.step_one_tick(&chat);
            assert_pockets_within_limits(&sim).map_err(TestCaseError::fail)?;
            if tick % 100 == 0 {
                let c = sim.assert_conservation();
                prop_assert!(c.is_ok(), "scaled E2E conservation failed at tick {}: {:?}", tick, c);
            }
        }
        let final_c = sim.assert_conservation();
        prop_assert!(final_c.is_ok(), "scaled E2E final conservation failed: {:?}", final_c);
        // Must have built multiple machines beyond the starter workbench (no wedge!).
        prop_assert!(
            sim.world.machines.len() >= 3,
            "E2E progression stalled with only {} machines",
            sim.world.machines.len()
        );
    }
}

#[test]
fn isako_enters_living_space_and_triggers_threshold_crossing() -> Result<(), String> {
    use crate::factory::LivingPose;
    use crate::factory::brain::Task;

    let mut sim = FactorySim::new(42, 72, 32).map_err(|e| e.0)?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    sim.quarry.sync_rows(&chat);

    // Move Isako to a clear floor tile several steps outside `zones.living`.
    let floor_pos = Pos::new(
        sim.world.zones.living.x.saturating_sub(6),
        sim.world.zones.living.y.saturating_add(2),
    );
    assert!(
        !sim.world.zones.living.contains(floor_pos),
        "floor_pos must start outside zones.living"
    );
    sim.brain.workers[0].pos = floor_pos;
    sim.brain.workers[0].prev_in_living = false;
    sim.brain.workers[0].threshold_ticks = 0;

    let init_snap = sim.snapshot_view();
    assert!(!init_snap.workers[0].in_living);
    assert!(!init_snap.workers[0].threshold_crossing);

    // Pick a hand-craftable recipe taking >= 4 ticks and grant its inputs conserved.
    let recipe = sim
        .catalog
        .recipes
        .iter()
        .find(|r| r.hand_ticks.is_some_and(|t| t >= 4) && !r.inputs.is_empty())
        .cloned()
        .ok_or_else(|| "no hand-craftable recipe with >= 4 ticks found".to_string())?;
    for &(in_id, in_qty) in &recipe.inputs {
        sim.brain.workers[0].add_item(in_id, in_qty);
        *sim.world.ledger.mined.entry(in_id).or_insert(0) += u64::from(in_qty);
    }

    let wb = sim.world.workbench_pos(&sim.catalog);
    assert!(
        sim.world.zones.living.contains(wb),
        "workbench {wb:?} must lie inside zones.living {:?}",
        sim.world.zones.living
    );

    // Queue: MoveTo(workbench) -> HandCraft -> Rest inside Living Space.
    let sofa_pos = Pos::new(
        sim.world
            .zones
            .living
            .x
            .saturating_add(sim.world.zones.living.w / 2),
        sim.world
            .zones
            .living
            .y
            .saturating_add(sim.world.zones.living.h / 2),
    );
    sim.brain.workers[0].stack.clear();
    sim.brain.workers[0].stack.push(Task::Rest {
        pos: sofa_pos,
        bark: None,
        ticks_left: 6,
    });
    sim.brain.workers[0]
        .stack
        .push(Task::HandCraft { recipe: recipe.id });
    sim.brain.workers[0].stack.push(Task::MoveTo(wb));

    let mut saw_walk1 = false;
    let mut saw_walk2 = false;
    let mut saw_enter_crossing = false;
    let mut saw_visor_on_enter = false;
    let mut saw_desk = false;
    let mut saw_sofa = false;

    for _ in 0..80 {
        sim.step_one_tick(&chat);
        let snap = sim.snapshot_view();
        let isako = snap.workers[0];
        if !isako.in_living {
            if isako.living_pose == LivingPose::Walk1 {
                saw_walk1 = true;
            }
            if isako.living_pose == LivingPose::Walk2 {
                saw_walk2 = true;
            }
        }
        if isako.in_living && isako.threshold_crossing {
            saw_enter_crossing = true;
            if isako.living_pose == LivingPose::Visor {
                saw_visor_on_enter = true;
            }
        }
        if isako.in_living && !isako.threshold_crossing && isako.living_pose == LivingPose::Desk {
            saw_desk = true;
        }
        if isako.in_living && !isako.threshold_crossing && isako.living_pose == LivingPose::Sofa {
            saw_sofa = true;
            break;
        }
    }

    assert!(
        saw_walk1,
        "expected LivingPose::Walk1 while walking toward Living Space"
    );
    assert!(
        saw_walk2,
        "expected LivingPose::Walk2 while walking toward Living Space"
    );
    assert!(
        saw_enter_crossing,
        "expected threshold_crossing == true on entering zones.living"
    );
    assert!(
        saw_visor_on_enter,
        "expected LivingPose::Visor on entering zones.living"
    );
    assert!(
        saw_desk,
        "expected LivingPose::Desk while hand-crafting at workbench"
    );
    assert!(
        saw_sofa,
        "expected LivingPose::Sofa while resting inside zones.living"
    );

    // Walk Isako back out to the factory floor and confirm threshold_crossing fires on exit too.
    sim.brain.workers[0].stack.clear();
    sim.brain.workers[0].stack.push(Task::MoveTo(floor_pos));

    let mut saw_exit_crossing = false;
    let mut saw_visor_on_exit = false;
    let mut settled_outside = false;
    for _ in 0..50 {
        sim.step_one_tick(&chat);
        let snap = sim.snapshot_view();
        let isako = snap.workers[0];
        if !isako.in_living && isako.threshold_crossing {
            saw_exit_crossing = true;
            if isako.living_pose == LivingPose::Visor {
                saw_visor_on_exit = true;
            }
        }
        if !isako.in_living && !isako.threshold_crossing {
            settled_outside = true;
            break;
        }
    }
    assert!(
        saw_exit_crossing,
        "expected threshold_crossing == true on exiting zones.living"
    );
    assert!(
        saw_visor_on_exit,
        "expected LivingPose::Visor on exiting zones.living"
    );
    assert!(
        settled_outside,
        "expected threshold_crossing to clear after 1-2 ticks outside"
    );

    // Verify Mojo poses inside Living Space: MojoSleep when resting, MojoTreat when buffed.
    assert!(sim.brain.workers.len() >= 2, "expected starter Mojo worker");
    sim.brain.workers[1].pos = sofa_pos;
    sim.brain.workers[1].prev_in_living = true;
    sim.brain.workers[1].threshold_ticks = 0;
    sim.brain.workers[1].stack.clear();
    sim.brain.workers[1].stack.push(Task::Rest {
        pos: sofa_pos,
        bark: None,
        ticks_left: 6,
    });
    sim.world.mojo_buff_ticks = 0;
    let snap_sleep = sim.snapshot_view();
    assert!(snap_sleep.workers[1].in_living);
    assert_eq!(snap_sleep.workers[1].living_pose, LivingPose::MojoSleep);

    sim.world.mojo_buff_ticks = 12;
    let snap_treat = sim.snapshot_view();
    assert_eq!(snap_treat.workers[1].living_pose, LivingPose::MojoTreat);

    sim.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn thinning_viewport_never_bounces_alcove_corrupts_machines_or_freezes_isako() -> Result<(), String>
{
    let mut sim = FactorySim::new(77, 78, 34).map_err(|e| e.0)?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    let mut now_ms = 0u64;

    // Warm up on wide 78×34 canvas so Smelter & Trade Post / Windmill planning kicks in.
    for _ in 0..450 {
        now_ms += SIM_TICK_MS;
        sim.step(&SimInput {
            viewport: (78, 34),
            now_ms,
            chat_rows: chat.clone(),
            active: true,
        });
    }

    // Thin sequentially to 55×34, 50×34, and 44×34 for 120 ticks each.
    for &(vw, vh) in &[(55u16, 34u16), (50, 34), (44, 34)] {
        let mut settled_living = None;
        let mut living_bounces = 0u32;
        let mut prev_isako_pos = sim.brain.workers[0].pos;
        let mut stuck_idle_ticks = 0u32;
        let mut prev_mined: u64 = sim.world.ledger.mined.values().sum();
        let mut prev_crafted: u64 = sim.world.ledger.recipe_out.values().sum();

        for step in 0..120u32 {
            now_ms += SIM_TICK_MS;
            let out = sim.step(&SimInput {
                viewport: (vw, vh),
                now_ms,
                chat_rows: chat.clone(),
                active: true,
            });

            // After <= 10 ticks of settling on a steady viewport, `zones.living` MUST NOT bounce!
            if step >= 10 {
                if let Some(prev) = settled_living
                    && out.zones.living != prev
                {
                    living_bounces += 1;
                }
                settled_living = Some(out.zones.living);
            }

            // `alcove_workbench`'s ENTIRE footprint must lie strictly inside `zones.living`!
            let wb_kind = sim.catalog.starter_kit.workbench_machine;
            let wb = sim
                .world
                .machines
                .values()
                .find(|m| m.kind == wb_kind)
                .ok_or("missing alcove_workbench")?;
            let (fw, fh) = sim.catalog.machine(wb_kind).effective_size(sim.world.scale);
            for dy in 0..u16::from(fh) {
                for dx in 0..u16::from(fw) {
                    let p = Pos::new(wb.pos.x + dx, wb.pos.y + dy);
                    assert!(
                        out.zones.living.contains(p),
                        "viewport {vw}×{vh} step {step}: workbench cell {p:?} stuck outside living {:?}",
                        out.zones.living
                    );
                }
            }

            // Every MachinePart cell & BuildMachine ghost must pass full structural integrity.
            sim.world.assert_footprint_integrity(&sim.catalog)?;

            // Isako must NEVER freeze (stuck at same tile with no mining/crafting progress).
            let cur_pos = sim.brain.workers[0].pos;
            let cur_mined: u64 = sim.world.ledger.mined.values().sum();
            let cur_crafted: u64 = sim.world.ledger.recipe_out.values().sum();
            let active_now = cur_pos != prev_isako_pos
                || cur_mined != prev_mined
                || cur_crafted != prev_crafted
                || sim.brain.workers[0].active_craft.is_some()
                || sim.brain.workers[0].active_chat_pos.is_some()
                || !sim.brain.workers[0].stack.is_empty();
            if active_now {
                stuck_idle_ticks = 0;
            } else {
                stuck_idle_ticks += 1;
            }
            assert!(
                stuck_idle_ticks < 20,
                "viewport {vw}×{vh} step {step}: Isako froze for {stuck_idle_ticks} ticks at {cur_pos:?} (ghosts={})",
                sim.world.ghosts.len()
            );
            prev_isako_pos = cur_pos;
            prev_mined = cur_mined;
            prev_crafted = cur_crafted;
        }

        assert_eq!(
            living_bounces, 0,
            "viewport {vw}×{vh}: zones.living oscillated {living_bounces} times on steady viewport!"
        );
        sim.assert_conservation().map_err(|e| e.to_string())?;
    }

    // Explicitly verify the Windmill-before-Trade-Post priority deadlock can NEVER freeze Isako
    // or spawn duplicate overlapping `trade_post` ghosts on a thin viewport!
    let mut sim2 = FactorySim::new(91, 78, 34).map_err(|e| e.0)?;
    let wm_id = sim2
        .catalog
        .machine_id("windmill")
        .ok_or("missing windmill")?;
    let tp_id = sim2
        .catalog
        .machine_id("trade_post")
        .ok_or("missing trade_post")?;
    let tp_item = sim2.catalog.machine(tp_id).item;
    let wm_pos = Pos::new(8, 2);
    sim2.world.ghosts.insert(
        wm_pos,
        crate::factory::world::GhostOp::BuildMachine {
            kind: wm_id,
            recipe: None,
            target_ore: None,
        },
    );
    sim2.world.record_ghost_pos(wm_pos);
    // Give Isako `4× wood_plank` + `1× trade_post` so `windmill`'s BOM resolution
    // immediately hits `sail_cloth` -> `trade_post` (the exact priority-deadlock trigger!).
    let plank_item = sim2.catalog.wood_plank_item;
    sim2.brain.workers[0].add_item(plank_item, 4);
    *sim2.world.ledger.recipe_out.entry(plank_item).or_insert(0) += 4;
    sim2.brain.workers[0].add_item(tp_item, 1);
    *sim2.world.ledger.recipe_out.entry(tp_item).or_insert(0) += 1;

    let mut ms2 = 0u64;
    for _ in 0..80 {
        ms2 += SIM_TICK_MS;
        sim2.step(&SimInput {
            viewport: (48, 34),
            now_ms: ms2,
            chat_rows: chat.clone(),
            active: true,
        });
        sim2.world.assert_footprint_integrity(&sim2.catalog)?;
    }
    assert!(
        sim2.world.machine_count(tp_id) >= 1,
        "expected Isako to build Trade Post instead of freezing behind Windmill ghost"
    );
    sim2.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn workers_and_placements_avoid_recent_build_log_box() -> Result<(), String> {
    use crate::factory::brain::Task;
    use crate::factory::world::{DEFAULT_BUILD_LOG_FOOTER_H, compute_build_log_rect};

    let mut sim = FactorySim::new(55, 64, 28).map_err(|e| e.0)?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    // Too short for an Inventory box: the HUD is just `Recent`.
    let expected_bl = compute_build_log_rect(64, 28, DEFAULT_BUILD_LOG_FOOTER_H);
    assert_eq!(sim.world.zones.hud, expected_bl);
    let bl = expected_bl.ok_or("expected build_log on 64×28")?;

    // Reject machine, floor pile, and tree placements inside `zones.hud`.
    let inside = Pos::new(bl.x + 1, bl.y + 1);
    let crate_id = sim
        .catalog
        .machine_id("storage_crate")
        .ok_or("missing storage_crate")?;
    assert!(
        !sim.world.can_place_machine(&sim.catalog, crate_id, inside),
        "must reject machine placement inside zones.hud"
    );
    assert_eq!(
        sim.world.drop_floor_pile(inside, sim.catalog.coal_item, 4),
        0,
        "must reject FloorPile inside zones.hud"
    );
    assert!(
        !sim.world.plant_tree(inside),
        "must reject tree planting inside zones.hud"
    );

    // Walk Isako around `zones.hud` from multiple opposite sides: NEVER enter `bl`!
    let routes = [
        (
            Pos::new(bl.x.saturating_sub(2), bl.y + 2),
            Pos::new(bl.x + 4, bl.y.saturating_sub(2)),
        ),
        (
            Pos::new(bl.x + 4, bl.y.saturating_sub(2)),
            Pos::new(bl.x.saturating_sub(2), bl.y + 2),
        ),
        (
            Pos::new(bl.x + 3, bl.y.saturating_sub(1)),
            Pos::new(bl.x + 3, bl.bottom()),
        ),
    ];
    for (start, goal) in routes {
        assert!(!bl.contains(start) && !bl.contains(goal));
        sim.brain.workers[0].pos = start;
        sim.brain.workers[0].stack.clear();
        sim.brain.workers[0].stack.push(Task::MoveTo(goal));
        let mut arrived = false;
        for _ in 0..80 {
            sim.step_one_tick(&chat);
            let p = sim.brain.workers[0].pos;
            assert!(
                !bl.contains(p),
                "worker stepped inside Recent build_log {bl:?} at {p:?} while routing {start:?} -> {goal:?}"
            );
            if p == goal {
                arrived = true;
                break;
            }
        }
        assert!(
            arrived,
            "worker failed to route around build_log {start:?} -> {goal:?}"
        );
    }

    // Thin viewport to 48×24 and confirm `zones.hud` updates to the 18×5 live-viewport box!
    let out = sim.step(&SimInput {
        viewport: (48, 24),
        now_ms: SIM_TICK_MS,
        chat_rows: chat,
        active: true,
    });
    assert_eq!(
        out.zones.hud,
        compute_build_log_rect(48, 24, DEFAULT_BUILD_LOG_FOOTER_H)
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn action_chain_reports_multistep_dependencies() -> Result<(), String> {
    use crate::factory::brain::Task;

    let mut sim = FactorySim::new(66, 64, 28).map_err(|e| e.0)?;
    let wm_item = sim.catalog.item_id("windmill").ok_or("missing windmill")?;
    let plank_item = sim.catalog.wood_plank_item;

    // Multi-step chain: Windmill -> Wood Plank -> Chop Tree.
    sim.brain.active_dep_chain = vec![wm_item, plank_item];
    sim.brain.workers[0].stack.clear();
    sim.brain.workers[0].stack.push(Task::TendTree {
        pos: Pos::new(8, 20),
        plant: false,
        ticks_left: 4,
    });
    sim.brain.workers[0]
        .stack
        .push(Task::MoveTo(Pos::new(8, 20)));
    let chain = sim.action_chain();
    assert_eq!(chain, "Windmill Sail › Wood Plank › Chop Tree");
    assert_eq!(sim.snapshot_view().action_chain, chain);

    // Mining chain deduplicates trailing raw ore cleanly.
    let smelter_item = sim
        .catalog
        .item_id("burner_smelter")
        .ok_or("missing burner_smelter")?;
    let iron_ore = sim.catalog.item_id("iron_ore").ok_or("missing iron_ore")?;
    sim.brain.active_dep_chain = vec![smelter_item, iron_ore];
    sim.brain.workers[0].stack.clear();
    sim.brain.workers[0].stack.push(Task::MineChat {
        target_ore: Some(iron_ore),
        ores_needed: 6,
        ticks_budget: 80,
        cooldown: 0,
    });
    assert_eq!(sim.action_chain(), "Burner Smelter › Mine Chat (Iron Ore)");
    Ok(())
}

#[test]
fn emergency_goal_label_never_sticks_after_evacuation_or_overstress_clears() -> Result<(), String> {
    use crate::factory::brain::DirectorMode;
    use crate::factory::world::GhostOp;

    let chat = scan_lines(SAMPLE_WATCH_CHAT);

    // Scenario A: DeconstructSurface evacuation clears while kinetic shaft ghosts remain.
    let mut sim = FactorySim::new(101, 64, 28).map_err(|e| e.0)?;
    let crate_id = sim
        .catalog
        .machine_id("storage_crate")
        .ok_or("missing storage_crate")?;
    let crate_pos = Pos::new(14, 10);
    let crate_item = sim.catalog.machine(crate_id).item;
    assert!(
        sim.world
            .place_machine_raw(&sim.catalog, crate_id, crate_pos, None, None)
            .is_some()
    );
    *sim.world.ledger.recipe_out.entry(crate_item).or_insert(0) += 1;

    // Queue both a DeconstructSurface ghost AND a kinetic shaft ghost.
    sim.world
        .ghosts
        .insert(crate_pos, GhostOp::DeconstructSurface);
    sim.world.record_ghost_pos(crate_pos);
    let shaft_pos = Pos::new(18, 12);
    sim.world.kinetic_ghosts.insert(
        shaft_pos,
        GhostOp::BuildShaft {
            horiz: true,
            vert: false,
        },
    );
    sim.world.record_ghost_pos(shaft_pos);

    // Position Isako adjacent to crate so evacuation completes quickly.
    sim.brain.workers[0].pos = Pos::new(13, 10);
    sim.brain.workers[0].stack.clear();

    let mut saw_evac = false;
    let mut evac_cleared = false;
    for _ in 0..25 {
        sim.step_one_tick(&chat);
        let has_deconstruct = sim
            .world
            .ghosts
            .values()
            .any(|g| matches!(g, GhostOp::DeconstructSurface));
        if has_deconstruct {
            if sim.brain.active_goal_label == "Evacuate Clipped Machines" {
                saw_evac = true;
            }
        } else {
            evac_cleared = true;
            // Shaft ghost still exists; goal label & action_chain must NEVER stick on emergency!
            assert!(
                !sim.world.kinetic_ghosts.is_empty(),
                "expected shaft ghost to remain after evacuation"
            );
            assert_eq!(sim.brain.mode, DirectorMode::SpeedUpMacro);
            assert!(
                !sim.brain.active_goal_label.contains("Evacuate"),
                "stale emergency goal label after evacuation cleared: {:?}",
                sim.brain.active_goal_label
            );
            let chain = sim.action_chain();
            assert!(
                !chain.contains("Evacuate"),
                "stale emergency label leaked into action_chain: {chain:?}"
            );
            break;
        }
    }
    assert!(
        saw_evac,
        "expected Emergency evacuation label while DeconstructSurface existed"
    );
    assert!(
        evac_cleared,
        "expected Isako to clear DeconstructSurface ghost"
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;

    // Scenario B: Kinetic overstress clears while kinetic shaft ghosts remain.
    let mut sim2 = FactorySim::new(102, 64, 28).map_err(|e| e.0)?;
    sim2.brain.mode = DirectorMode::Emergency;
    sim2.brain.active_goal_label = "Recover Kinetic Overstress".to_string();
    sim2.brain.last_director_tick = 0;
    let shaft2 = Pos::new(16, 10);
    sim2.world.kinetic_ghosts.insert(
        shaft2,
        GhostOp::BuildShaft {
            horiz: true,
            vert: false,
        },
    );
    sim2.world.record_ghost_pos(shaft2);
    // Keep Isako busy on a short MoveTo so we also verify Emergency clears without waiting 20 ticks!
    sim2.brain.workers[0].pos = Pos::new(10, 10);
    sim2.brain.workers[0].stack.clear();
    sim2.brain.workers[0]
        .stack
        .push(crate::factory::brain::Task::MoveTo(Pos::new(15, 10)));

    sim2.step_one_tick(&chat);
    assert_eq!(sim2.brain.mode, DirectorMode::SpeedUpMacro);
    assert_eq!(sim2.brain.active_goal_label, "Reconnect Kinetic Shafts");
    assert!(
        !sim2.action_chain().contains("Recover Kinetic Overstress"),
        "stale overstress label leaked into action_chain: {:?}",
        sim2.action_chain()
    );
    sim2.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

/// Independent model of the chat as terrain: cells she can walk to from the east
/// margin, moving orthogonally over blank or mined-out cells.
fn walkable_chat_cells(
    lines: &[String],
    masks: &[u128],
) -> std::collections::BTreeSet<(usize, usize)> {
    let w = lines.iter().map(|l| l.len()).max().unwrap_or(0) + 1;
    let open = |r: usize, c: usize| {
        lines[r].as_bytes().get(c).is_none_or(|&b| b == b' ') || masks[r] & (1u128 << c) != 0
    };
    let mut seen = std::collections::BTreeSet::from([(0, w - 1)]);
    let mut todo = vec![(0usize, w - 1)];
    while let Some((r, c)) = todo.pop() {
        for (nr, nc) in [
            (r.wrapping_sub(1), c),
            (r + 1, c),
            (r, c.wrapping_sub(1)),
            (r, c + 1),
        ] {
            if nr < lines.len() && nc < w && open(nr, nc) && seen.insert((nr, nc)) {
                todo.push((nr, nc));
            }
        }
    }
    seen
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: proptest_cases(64),
        .. ProptestConfig::default()
    })]

    /// No magic: she walks in from the chat's east edge and back out again, never
    /// through letters, and strikes only letters next to where she stands, whatever
    /// she is after and however chat scrolls meanwhile.
    #[test]
    fn proptest_chat_mining_is_done_on_foot(
        lines in prop::collection::vec("[a-z]{1,3}: [aeistgcx.!7 ]{0,40}[a-z.!]", 6..24),
        shown in 1usize..=12,
        scroll_every in 6usize..40,
        ore in 0usize..7,
        workshop_y in 1u16..20,
    ) {
        use crate::factory::brain::Task;

        let mut sim = FactorySim::new(7, 78, 34).map_err(|e| TestCaseError::fail(e.0))?;
        let target_ore = Some(sim.catalog.ores[ore].item);
        let shown = shown.min(lines.len());
        let mut top = 0usize;
        let mut view = lines[..shown].to_vec();
        let scan = |v: &[String]| scan_lines(&v.iter().map(String::as_str).collect::<Vec<_>>());
        let mut rows = scan(&view);
        sim.sync_chat(&rows);
        let isako = &mut sim.brain.workers[0];
        isako.pos = Pos::new(1, workshop_y);
        isako.stack = vec![Task::MineChat {
            target_ore,
            ores_needed: 12,
            ticks_budget: 160,
            cooldown: 0,
        }];

        for tick in 1..400usize {
            if tick % scroll_every == 0 && top + shown < lines.len() {
                top += 1;
                view = lines[top..top + shown].to_vec();
                rows = scan(&view);
                sim.sync_chat(&rows);
            }
            let east = view.iter().map(String::len).max().unwrap_or(0) as u16;
            let was = sim.brain.workers[0].active_chat_pos;
            let masks = sim.quarry.depleted_masks();
            let ground = walkable_chat_cells(&view, &masks);
            // A scroll may drop fresh text on her; then she's only scrambling out.
            let on_ground = |p: (u16, u16)| ground.contains(&(usize::from(p.1), usize::from(p.0)));

            sim.step_one_tick(&rows);

            let now = sim.brain.workers[0].active_chat_pos;
            match (was, now) {
                (Some(a), Some(b)) => {
                    prop_assert!(a.0.abs_diff(b.0) + a.1.abs_diff(b.1) <= 2, "jumped {a:?} -> {b:?}");
                    prop_assert!(!on_ground(a) || on_ground(b), "walked into rock {a:?} -> {b:?}");
                }
                (None, Some(b)) => prop_assert!(b.0 + 2 >= east, "appeared at {b:?}, edge {east}"),
                (Some(a), None) => prop_assert!(a.0 >= east, "vanished at {a:?}, edge {east}"),
                (None, None) => {}
            }
            for (r, (old, new)) in masks.iter().zip(sim.quarry.depleted_masks()).enumerate() {
                for c in (0..127usize).filter(|c| (new & !old) & (1u128 << c) != 0) {
                    let Some(p) = now else {
                        return Err(TestCaseError::fail("mined without being there"));
                    };
                    let (px, py) = (usize::from(p.0), usize::from(p.1));
                    prop_assert!(
                        on_ground(p) && px.abs_diff(c) + py.abs_diff(r) == 1,
                        "struck ({c}, {r}) from {p:?}"
                    );
                }
            }
            if sim.brain.workers[0].stack.is_empty() {
                break;
            }
        }
        sim.assert_conservation().map_err(|e| TestCaseError::fail(e.to_string()))?;
    }
}

#[test]
fn buried_treasure_is_reached_by_mineshafts_not_by_clearing_rows() -> Result<(), String> {
    let cat = Catalog::load_default().map_err(|e| e.0)?;
    let kira = cat.item_id("kira_shard").ok_or("missing kira_shard")?;
    // Solid rock, with one shard deep inside every row.
    const W: usize = 60;
    let lines: Vec<String> = (0..12usize)
        .map(|r| {
            let at = 2 + (r * 5) % 13;
            format!("{}!{}", "a".repeat(at), "a".repeat(W - 1 - at))
        })
        .collect();
    let rows = scan_lines(&lines.iter().map(String::as_str).collect::<Vec<_>>());
    let mut quarry = ChatQuarry::default();
    quarry.sync_rows(&rows);

    let mut strikes = 0usize;
    while quarry.has_unmined_ore(&cat, &rows, kira) {
        quarry
            .mine_strike(&cat, &rows, Some(kira), 1, 256)
            .ok_or("strike yielded nothing")?;
        strikes += 1;
        assert!(strikes <= 12 * W, "never finished digging");
    }

    let dug: Vec<u32> = quarry
        .depleted_masks()
        .iter()
        .map(|m| m.count_ones())
        .collect();
    let long: Vec<usize> = (0..dug.len())
        .filter(|&r| dug[r] as usize > W / 3)
        .collect();
    assert!(!long.is_empty(), "expected a proper shaft: {dug:?}");
    assert!(
        long.iter().all(|&r| quarry.rows[r].seq_id % 3 == 0),
        "long digs belong on the shaft rows, two rows apart: {dug:?}"
    );
    // Four full shafts, one per three rows, would already reach everything.
    assert!(
        dug.iter().sum::<u32>() as usize <= 4 * W,
        "dug far more than the shafts need: {dug:?}"
    );
    Ok(())
}

#[test]
fn buried_wide_glyphs_are_dug_out_whole() -> Result<(), String> {
    let cat = Catalog::load_default().map_err(|e| e.0)?;
    let kira = cat.item_id("kira_shard").ok_or("missing kira_shard")?;
    let rows = scan_lines(&["aaaa神aaaa", "aaaaaaaaaa", "aa凛aa神aaa", "aaaaaaaaaa"]);
    let mut quarry = ChatQuarry::default();
    quarry.sync_rows(&rows);
    let mut got = 0;
    for _ in 0..60 {
        if !quarry.has_unmined_ore(&cat, &rows, kira) {
            break;
        }
        let hit = quarry
            .mine_strike(&cat, &rows, Some(kira), 1, 256)
            .ok_or("strike yielded nothing")?;
        assert!(
            hit.chat_cell.is_some(),
            "fell back to the seam with kira left"
        );
        got += if hit.item == kira { hit.qty } else { 0 };
    }
    assert_eq!(got, 6, "three wide glyphs, double yield each");
    let wide = |m: u128, c: u32| (m >> c) & 0b11;
    let masks = quarry.depleted_masks();
    for (r, c) in [(0, 4), (2, 2), (2, 6)] {
        assert_eq!(wide(masks[r], c), 0b11, "half a glyph left at ({c}, {r})");
    }
    Ok(())
}

/// Old saves and resizes can leave someone standing in a wall.
#[test]
fn worker_caught_in_a_living_wall_gets_out() -> Result<(), String> {
    use crate::factory::brain::Task;
    let mut sim = FactorySim::new(3, 72, 32).map_err(|e| e.0)?;
    let l = sim.world.zones.living;
    let inside = Pos::new(l.x + 2, l.y + 2);
    let outside = Pos::new(l.x - 4, l.y + 2);
    for y in l.y..l.bottom() {
        for x in l.x..l.right() {
            let start = Pos::new(x, y);
            if !sim.world.zones.is_living_wall(start) {
                continue;
            }
            for goal in [inside, outside] {
                sim.brain.workers[0].pos = start;
                sim.brain.workers[0].stack = vec![
                    Task::Rest {
                        pos: goal,
                        bark: None,
                        ticks_left: 200,
                    },
                    Task::MoveTo(goal),
                ];
                for _ in 0..80 {
                    sim.step_one_tick(&[]);
                }
                assert_eq!(sim.brain.workers[0].pos, goal, "stuck from {start:?}");
            }
        }
    }
    Ok(())
}

#[test]
fn terrain_river_blocks_until_bridged_rocks_conserve_mass_and_swimming_works() -> Result<(), String>
{
    use crate::factory::brain::{DirectorMode, Task};
    use crate::factory::world::GhostOp;

    let mut sim = FactorySim::new(202, 72, 32).map_err(|e| e.0)?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);

    // 1. Verify initial natural terrain was seeded: curved river `Water`, `Grass` banks, and `Rock`s.
    let water_count = sim
        .world
        .cells
        .iter()
        .filter(|c| matches!(c.surface, SurfaceTile::Water))
        .count();
    let grass_count = sim
        .world
        .cells
        .iter()
        .filter(|c| matches!(c.surface, SurfaceTile::Grass))
        .count();
    let rock_count = sim
        .world
        .cells
        .iter()
        .filter(|c| matches!(c.surface, SurfaceTile::Rock { .. }))
        .count();
    assert!(
        water_count >= 10,
        "expected curved bottom-left river Water tiles, got {water_count}"
    );
    assert!(
        grass_count >= 8,
        "expected Grass river banks, got {grass_count}"
    );
    assert!(
        rock_count >= 3,
        "expected sparse natural Rock/Boulder tiles, got {rock_count}"
    );

    // 2. Verify Spacious riverbank grove fits >= 6 well-spaced (`dx >= 3 || dy >= 2`) 3×2 trees!
    let mut planted = Vec::new();
    for _ in 0..8 {
        if let Some(p) = sim.world.find_grove_plant_pos() {
            assert!(sim.world.plant_tree(p));
            *sim.world
                .ledger
                .mined
                .entry(sim.catalog.tree_seed_item)
                .or_insert(0) += 1;
            planted.push(p);
        }
    }
    assert!(
        planted.len() >= 6,
        "expected riverbank grove to fit >= 6 spaced Spacious trees, got {}",
        planted.len()
    );
    for i in 0..planted.len() {
        for j in (i + 1)..planted.len() {
            let a = planted[i];
            let b = planted[j];
            assert!(
                a.x.abs_diff(b.x) >= 3 || a.y.abs_diff(b.y) >= 2,
                "Spacious trees {a:?} and {b:?} too close for 3×2 canopy!"
            );
        }
    }
    // Verify `deployer_assembler` display name was shortened to `"Assembler"`.
    let asm_item = sim
        .catalog
        .item_id("deployer_assembler")
        .ok_or("missing deployer_assembler")?;
    assert_eq!(sim.catalog.item(asm_item).name, "Assembler");

    // 3. Verify unbridged river blocks crossing to the bottom-left grassy corner island,
    //    and placing a 2-tile `wood_bridge` makes it walkable & 100% conserved!
    let bottom = sim.world.height.saturating_sub(2);
    let corner_island = Pos::new(1, bottom.saturating_sub(2));
    assert!(
        matches!(
            sim.world.cell(corner_island).map(|c| c.surface),
            Some(SurfaceTile::Grass)
        ),
        "expected grassy corner bank at {corner_island:?}"
    );
    let start_main = sim.world.zones.threshold;
    assert!(
        !crate::factory::brain::can_walk(start_main, corner_island, &sim.world),
        "worker must NOT cross unbridged river onto corner island!"
    );

    // Bridge the river using 1:1 conserved `wood_bridge` items!
    let span = sim
        .world
        .find_river_bridge_span()
        .ok_or("expected a 2-tile river bridge span")?;
    let bridge_item = sim.catalog.bridge_item;
    for &p in &span {
        sim.world.ghosts.insert(
            p,
            GhostOp::BuildBridge {
                backing_item: bridge_item,
            },
        );
        sim.world.record_ghost_pos(p);
    }
    sim.brain.workers[0].add_item(bridge_item, span.len() as u32);
    *sim.world.ledger.recipe_out.entry(bridge_item).or_insert(0) += span.len() as u64;
    sim.brain.workers[0].pos = Pos::new(span[0].x.saturating_add(2), span[0].y);
    sim.brain.workers[0].stack.clear();
    for _ in 0..40 {
        sim.step_one_tick(&chat);
        if span.iter().all(|&p| {
            matches!(
                sim.world.cell(p).map(|c| c.surface),
                Some(SurfaceTile::Bridge { .. })
            )
        }) {
            break;
        }
    }
    assert!(
        span.iter().all(|&p| matches!(
            sim.world.cell(p).map(|c| c.surface),
            Some(SurfaceTile::Bridge { .. })
        )),
        "expected Isako to build 2-tile Wooden Bridge across river"
    );

    // Now walk across the wooden bridge onto the corner island cleanly!
    sim.brain.workers[0].pos = start_main;
    sim.brain.workers[0].stack.clear();
    sim.brain.workers[0].stack.push(Task::MoveTo(corner_island));
    let mut crossed = false;
    for _ in 0..200 {
        sim.step_one_tick(&chat);
        assert!(
            !matches!(
                sim.world.cell(sim.brain.workers[0].pos).map(|c| c.surface),
                Some(SurfaceTile::Water)
            ),
            "worker stepped into Water instead of using Wooden Bridge!"
        );
        if sim.brain.workers[0].pos == corner_island {
            crossed = true;
            break;
        }
    }
    assert!(
        crossed,
        "expected Isako to cross the Wooden Bridge onto the corner island!"
    );

    // 4. Clearing a rock/boulder yields conserved stone (+ iron for boulder).
    let rock_pos = sim
        .world
        .find_nearest_rock(start_main)
        .ok_or("expected a natural rock to harvest")?;
    let stone_before = sim.brain.workers[0].count(sim.catalog.stone_item);
    sim.brain.workers[0].pos = Pos::new(rock_pos.x.saturating_sub(1), rock_pos.y);
    sim.brain.workers[0].stack.clear();
    sim.brain.workers[0].stack.push(Task::RemoveEntity {
        pos: rock_pos,
        ticks_left: 2,
    });
    for _ in 0..6 {
        sim.step_one_tick(&chat);
    }
    assert!(
        sim.brain.workers[0].count(sim.catalog.stone_item) >= stone_before + 3,
        "expected clearing rock to yield >= 3 stone"
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;

    // 5. Leisure swimming sets `WorkerView::swimming == true` while resting in a Water tile!
    let swim_tile = sim
        .world
        .find_swim_water_tile()
        .ok_or("expected a reachable bank-adjacent swim Water tile")?;
    sim.brain.mode = DirectorMode::LifeAndUpkeep;
    sim.brain.workers[0].pos = Pos::new(swim_tile.x.saturating_add(1), swim_tile.y);
    sim.brain.workers[0].stack.clear();
    sim.brain.workers[0].stack.push(Task::Rest {
        pos: swim_tile,
        bark: Some(crate::factory::catalog::BarkEvent::RiverSwim),
        ticks_left: 8,
    });
    sim.brain.workers[0].stack.push(Task::MoveTo(swim_tile));
    let mut saw_swimming = false;
    for _ in 0..12 {
        sim.step_one_tick(&chat);
        let snap = sim.snapshot_view();
        if snap.workers[0].swimming {
            saw_swimming = true;
            assert_eq!(snap.action_chain, "Swim in River");
            break;
        }
    }
    assert!(
        saw_swimming,
        "expected WorkerView::swimming == true during leisure river swim"
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn river_curves_southeast_down_to_action_line_after_resize() -> Result<(), String> {
    use crate::factory::world::DEFAULT_BUILD_LOG_FOOTER_H;

    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    let expected_bottom_y = 34u16 - 1 - DEFAULT_BUILD_LOG_FOOTER_H;

    // Case 1: Fresh workshop initialized at 48×24 (like FactoryOverlay::new) then grown
    // on frame 1 to 78×34 — river must re-anchor at the bottom-left down to `expected_bottom_y`,
    // NOT stay stranded mid-screen at y=14..22!
    let mut sim_fresh = FactorySim::new(301, 48, 24).map_err(|e| e.0)?;
    sim_fresh.step(&SimInput {
        viewport: (78, 34),
        now_ms: SIM_TICK_MS,
        chat_rows: chat.clone(),
        active: true,
    });
    let water_ys_fresh: Vec<(u16, u16)> = (0..sim_fresh.world.height)
        .flat_map(|y| (0..sim_fresh.world.width).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            matches!(
                sim_fresh.world.cell(Pos::new(x, y)).map(|c| c.surface),
                Some(SurfaceTile::Water)
            )
        })
        .collect();
    let max_y_fresh = water_ys_fresh.iter().map(|&(_, y)| y).max().unwrap_or(0);
    let min_y_fresh = water_ys_fresh.iter().map(|&(_, y)| y).min().unwrap_or(99);
    assert_eq!(
        max_y_fresh, expected_bottom_y,
        "fresh-resize river must reach bottom_y={expected_bottom_y}, got max_y={max_y_fresh}"
    );
    assert!(
        min_y_fresh >= expected_bottom_y.saturating_sub(8),
        "fresh-resize river must re-anchor near bottom, not stay stranded at min_y={min_y_fresh}"
    );
    // Verify south-east bend: bottom water columns are east of top water columns, continuous every row!
    for y in min_y_fresh..=max_y_fresh {
        assert!(
            water_ys_fresh.iter().any(|&(_, wy)| wy == y),
            "fresh-resize river has a vertical gap at row y={y}"
        );
    }
    let top_x_fresh = water_ys_fresh
        .iter()
        .filter(|&&(_, y)| y == min_y_fresh)
        .map(|&(x, _)| x)
        .min()
        .unwrap_or(99);
    let bot_x_fresh = water_ys_fresh
        .iter()
        .filter(|&&(_, y)| y == max_y_fresh)
        .map(|&(x, _)| x)
        .max()
        .unwrap_or(0);
    assert!(
        bot_x_fresh > top_x_fresh,
        "river must curve south-east (top_x={top_x_fresh}, bot_x={bot_x_fresh})"
    );
    sim_fresh.assert_conservation().map_err(|e| e.to_string())?;

    // Case 2: Workshop with a placed Burner Smelter grown vertically 48×24 -> 78×34 —
    // existing river must extend continuously south-east down to `expected_bottom_y`!
    let mut sim_built = FactorySim::new(302, 48, 24).map_err(|e| e.0)?;
    let smelter_id = sim_built
        .catalog
        .machine_id("burner_smelter")
        .ok_or("missing burner_smelter")?;
    let smelter_item = sim_built.catalog.machine(smelter_id).item;
    let smelter_pos = Pos::new(14, 6);
    assert!(
        sim_built
            .world
            .place_machine_raw(&sim_built.catalog, smelter_id, smelter_pos, None, None)
            .is_some()
    );
    *sim_built
        .world
        .ledger
        .recipe_out
        .entry(smelter_item)
        .or_insert(0) += 1;
    sim_built.step(&SimInput {
        viewport: (78, 34),
        now_ms: SIM_TICK_MS,
        chat_rows: chat,
        active: true,
    });
    let water_ys_built: Vec<(u16, u16)> = (0..sim_built.world.height)
        .flat_map(|y| (0..sim_built.world.width).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            matches!(
                sim_built.world.cell(Pos::new(x, y)).map(|c| c.surface),
                Some(SurfaceTile::Water)
            )
        })
        .collect();
    let min_y_built = water_ys_built.iter().map(|&(_, y)| y).min().unwrap_or(99);
    let max_y_built = water_ys_built.iter().map(|&(_, y)| y).max().unwrap_or(0);
    assert_eq!(
        max_y_built, expected_bottom_y,
        "mid-game-resize river must extend down to bottom_y={expected_bottom_y}, got max_y={max_y_built}"
    );
    for y in min_y_built..=max_y_built {
        assert!(
            water_ys_built.iter().any(|&(_, wy)| wy == y),
            "extended river has a vertical gap at row y={y}"
        );
    }
    let bot_x_built = water_ys_built
        .iter()
        .filter(|&&(_, y)| y == max_y_built)
        .map(|&(x, _)| x)
        .max()
        .unwrap_or(0);
    let top_x_built = water_ys_built
        .iter()
        .filter(|&&(_, y)| y == min_y_built)
        .map(|&(x, _)| x)
        .min()
        .unwrap_or(99);
    assert!(
        bot_x_built > top_x_built,
        "extended river must bend south-east (top_x={top_x_built}, bot_x={bot_x_built})"
    );
    sim_built.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn cosmetic_catalog_edit_preserves_save_restore() -> Result<(), String> {
    let mut sim = FactorySim::new(401, 72, 32).map_err(|e| e.0)?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..120 {
        sim.step_one_tick(&chat);
    }
    let saved = sim.save_base64().map_err(|e| e.to_string())?;

    // Cosmetic catalog.ron edit: rename display name & tweak a bark line (same slugs & footprints!).
    let edited_ron = crate::factory::catalog::DEFAULT_CATALOG_RON
        .replace("name: \"Assembler\"", "name: \"Auto-Assembler\"")
        .replace(
            "\"Factory's nominal. Taking a dip.\"",
            "\"Factory's humming. Quick river dip.\"",
        );
    assert_ne!(edited_ron, crate::factory::catalog::DEFAULT_CATALOG_RON);
    let edited_cat = Catalog::from_ron(&edited_ron).map_err(|e| e.0)?;
    assert_eq!(
        edited_cat.hash, sim.catalog.hash,
        "cosmetic display-name and bark edits must NOT change structural Catalog::hash"
    );

    let mut restored = FactorySim::restore_base64(&saved, edited_cat).map_err(|e| e.to_string())?;
    assert_eq!(restored.world.tick, sim.world.tick);
    assert_eq!(restored.world.machines.len(), sim.world.machines.len());
    for _ in 0..20 {
        restored.step_one_tick(&chat);
    }
    restored.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

/// Anything may be added anywhere in `catalog.ron`: a workshop saved before still
/// loads, with every item, machine, recipe, prop and milestone it had.
#[test]
fn saves_survive_catalog_additions() -> Result<(), String> {
    let mut sim = FactorySim::new(401, 78, 34).map_err(|e| e.0)?;
    let mut chat = Vec::new();
    for tick in 0..14_400u64 {
        if tick % 180 == 0 {
            chat = evening_chat(tick);
            sim.quarry.sync_rows(&chat);
        }
        sim.step_one_tick(&chat);
    }
    assert!(sim.world.machines.len() > 3 && !sim.world.living_props.is_empty());
    assert!(
        sim.world.macro_project.is_some(),
        "no project after an hour"
    );
    let saved = sim.save_base64().map_err(|e| e.to_string())?;

    // Every table gets a new first entry: a copy of an existing one.
    let mut edited = crate::factory::catalog::DEFAULT_CATALOG_RON.to_string();
    for (table, copied) in [
        ("items", "folded_rag"),
        ("recipes", "craft_folded_rag"),
        ("living_props", "folded_rag"),
        ("milestones", "relay_stage_4"),
    ] {
        let start = edited.find(&format!("\n    {table}: [")).ok_or(table)?;
        let line = edited[start..]
            .lines()
            .find(|l| l.contains(&format!("(slug: \"{copied}\"")))
            .ok_or(copied)?
            .replace("folded_rag", "new_rag")
            .replace("relay_stage_4", "new_stage");
        edited = edited.replacen(
            &format!("\n    {table}: ["),
            &format!("\n    {table}: [\n{line}"),
            1,
        );
    }
    let from = edited.find("slug: \"storage_crate\",\n").ok_or("crate")?;
    let start = edited[..from].rfind('(').ok_or("crate start")?;
    let end = start + edited[start..].find("\n        ),").ok_or("crate end")? + 11;
    let machine = edited[start..end].replacen("storage_crate", "new_crate", 1);
    edited = edited.replacen(
        "\n    machines: [",
        &format!("\n    machines: [\n{machine}"),
        1,
    );

    let catalog = Catalog::from_ron(&edited).map_err(|e| e.0)?;
    assert_ne!(catalog.item_id("stone"), sim.catalog.item_id("stone"));
    let mut restored = FactorySim::restore_base64(&saved, catalog).map_err(|e| e.to_string())?;

    let names = |s: &FactorySim| {
        let cat = &s.catalog;
        let project = s.world.macro_project.as_ref();
        (
            s.world
                .machines
                .values()
                .map(|m| {
                    let held: std::collections::BTreeMap<_, _> = m
                        .inputs
                        .iter()
                        .map(|(&i, &q)| (cat.item(i).slug.clone(), q))
                        .collect();
                    (
                        cat.machine(m.kind).slug.clone(),
                        m.recipe.map(|r| cat.recipe(r).slug.clone()),
                        held,
                    )
                })
                .collect::<Vec<_>>(),
            s.world
                .living_props
                .values()
                .map(|&p| cat.prop(p).slug.clone())
                .collect::<Vec<_>>(),
            project.map(|p| cat.milestone(p.milestone).slug.clone()),
        )
    };
    assert_eq!(names(&restored), names(&sim));
    restored.assert_conservation().map_err(|e| e.to_string())?;
    restored
        .world
        .assert_footprint_integrity(&restored.catalog)?;
    for _ in 0..2_000 {
        restored.step_one_tick(&chat);
        restored.assert_conservation().map_err(|e| e.to_string())?;
    }

    // Something the workshop uses is gone: that can't be loaded.
    let gone =
        crate::factory::catalog::DEFAULT_CATALOG_RON.replace("\"cogwheel\"", "\"gearwheel\"");
    let gone = Catalog::from_ron(&gone).map_err(|e| e.0)?;
    match FactorySim::restore_base64(&saved, gone) {
        Err(crate::factory::PersistError::CatalogChanged { missing }) => {
            assert!(missing.contains("cogwheel"), "{missing}");
            Ok(())
        }
        other => Err(format!("expected CatalogChanged, got {:?}", other.err())),
    }
}

#[test]
fn save_header_classifies_legacy_newer_catalog_and_corrupt_errors() -> Result<(), String> {
    use crate::factory::persist::{
        FACTORY_SAVE_HEADER_LEN, FACTORY_SAVE_MAGIC, FACTORY_SAVE_VERSION, FactorySaveEnvelope,
        PersistError,
    };
    use base64::Engine as _;

    let cat = Catalog::load_default().map_err(|e| e.0)?;

    // 1. Pre-DSF1 legacy postcard save -> IncompatibleLegacy, MUST NOT preserve on disk!
    let legacy_b64 =
        base64::engine::general_purpose::STANDARD.encode(b"\x07\x00legacy_postcard_blob");
    let Err(err_legacy) = FactorySaveEnvelope::decode_base64(&legacy_b64, &cat) else {
        return Err("legacy blob must fail decode".to_string());
    };
    assert!(
        matches!(err_legacy, PersistError::IncompatibleLegacy { .. }),
        "expected IncompatibleLegacy, got {err_legacy:?}"
    );
    assert!(!err_legacy.should_preserve_existing_save());

    // 2. Older DSF1 version (< FACTORY_SAVE_VERSION) -> IncompatibleLegacy, NOT preserved!
    let mut old_hdr = Vec::with_capacity(FACTORY_SAVE_HEADER_LEN);
    old_hdr.extend_from_slice(&FACTORY_SAVE_MAGIC);
    old_hdr.extend_from_slice(&(FACTORY_SAVE_VERSION - 1).to_le_bytes());
    let old_b64 = base64::engine::general_purpose::STANDARD.encode(&old_hdr);
    let Err(err_old) = FactorySaveEnvelope::decode_base64(&old_b64, &cat) else {
        return Err("older version must fail decode".to_string());
    };
    assert!(matches!(err_old, PersistError::IncompatibleLegacy { .. }));
    assert!(!err_old.should_preserve_existing_save());

    // 3. Future DSF1 version (FACTORY_SAVE_VERSION + 1) -> NewerVersion, MUST preserve!
    let mut newer_hdr = Vec::with_capacity(FACTORY_SAVE_HEADER_LEN);
    newer_hdr.extend_from_slice(&FACTORY_SAVE_MAGIC);
    newer_hdr.extend_from_slice(&(FACTORY_SAVE_VERSION + 1).to_le_bytes());
    let newer_b64 = base64::engine::general_purpose::STANDARD.encode(&newer_hdr);
    let Err(err_newer) = FactorySaveEnvelope::decode_base64(&newer_b64, &cat) else {
        return Err("future version must fail decode".to_string());
    };
    assert_eq!(
        err_newer,
        PersistError::NewerVersion {
            found: FACTORY_SAVE_VERSION + 1,
            supported: FACTORY_SAVE_VERSION,
        }
    );
    assert!(err_newer.should_preserve_existing_save());

    // 4. Matching header, garbage deflate body -> Corrupt, NOT preserved!
    let mut corrupt = Vec::with_capacity(FACTORY_SAVE_HEADER_LEN + 4);
    corrupt.extend_from_slice(&FACTORY_SAVE_MAGIC);
    corrupt.extend_from_slice(&FACTORY_SAVE_VERSION.to_le_bytes());
    corrupt.extend_from_slice(b"\xff\xfe\xfd\xfc");
    let corrupt_b64 = base64::engine::general_purpose::STANDARD.encode(&corrupt);
    let Err(err_corrupt) = FactorySaveEnvelope::decode_base64(&corrupt_b64, &cat) else {
        return Err("corrupt body must fail decode".to_string());
    };
    assert!(matches!(err_corrupt, PersistError::Corrupt(_)));
    assert!(!err_corrupt.should_preserve_existing_save());
    Ok(())
}

#[test]
fn rich_midgame_world_roundtrips_and_tolerates_missing_defaulted_ron_fields() -> Result<(), String>
{
    use crate::factory::persist::FACTORY_SAVE_HEADER_LEN;
    use base64::Engine as _;
    use flate2::Compression;
    use flate2::read::DeflateDecoder;
    use flate2::write::DeflateEncoder;
    use std::io::{Read, Write};

    let mut sim = FactorySim::new(402, 78, 34).map_err(|e| e.0)?;
    let chat = scan_lines(&[
        "alice: iron. coal. stone... ok. fine. done.",
        "bob: build. press. smelter... belt. wood. gears.",
        "carol: wind. sail. logs... trade. scrip. power.",
    ]);
    sim.quarry.sync_rows(&chat);
    for _ in 0..2_400 {
        sim.step_one_tick(&chat);
    }
    // Also place a conserved Wooden Bridge over the river so every terrain variant is exercised!
    if let Some(span) = sim.world.find_river_bridge_span() {
        let bridge_item = sim.catalog.bridge_item;
        for p in &span {
            if let Some(c) = sim.world.cell_mut(*p) {
                c.surface = SurfaceTile::Bridge {
                    backing_item: bridge_item,
                };
            }
        }
        *sim.world.ledger.recipe_out.entry(bridge_item).or_insert(0) += span.len() as u64;
    }
    sim.assert_conservation().map_err(|e| e.to_string())?;
    sim.world.assert_footprint_integrity(&sim.catalog)?;

    let saved = sim.save_base64().map_err(|e| e.to_string())?;
    assert!(
        saved.len() < 20_480,
        "deflated RON save too large: {} bytes",
        saved.len()
    );

    // 1. Exact round-trip restore & continued stepping with conservation + footprint integrity!
    let mut restored =
        FactorySim::restore_base64(&saved, sim.catalog.clone()).map_err(|e| e.to_string())?;
    assert_eq!(restored.world.tick, sim.world.tick);
    assert_eq!(restored.world.machines.len(), sim.world.machines.len());
    assert_eq!(restored.world.tree_count(), sim.world.tree_count());
    assert_eq!(
        restored.world.recent_builds.len(),
        sim.world.recent_builds.len()
    );
    assert_eq!(
        restored.quarry.depleted_masks(),
        sim.quarry.depleted_masks()
    );
    assert_eq!(
        restored.brain.active_goal_label,
        sim.brain.active_goal_label
    );
    for _ in 0..120 {
        restored.step_one_tick(&chat);
    }
    restored.assert_conservation().map_err(|e| e.to_string())?;
    restored
        .world
        .assert_footprint_integrity(&restored.catalog)?;

    // 2. Additive `#[serde(default)]` forward-compatibility test: strip defaulted fields
    //    (`active_provision_name`, `prev_in_living`, `threshold_ticks`) from the RON payload
    //    and confirm it STILL decodes cleanly!
    let raw = base64::engine::general_purpose::STANDARD
        .decode(saved.trim())
        .map_err(|e| e.to_string())?;
    let mut dec = DeflateDecoder::new(&raw[FACTORY_SAVE_HEADER_LEN..]);
    let mut ron_text = String::new();
    dec.read_to_string(&mut ron_text)
        .map_err(|e| e.to_string())?;
    let stripped = ron_text
        .replace("active_provision_name:None,", "")
        .replace("prev_in_living:false,", "")
        .replace("prev_in_living:true,", "")
        .replace("threshold_ticks:0,", "");
    assert_ne!(
        stripped, ron_text,
        "expected defaulted fields to be present and stripped from RON payload"
    );
    let mut rebuilt = raw[..FACTORY_SAVE_HEADER_LEN].to_vec();
    let mut enc = DeflateEncoder::new(&mut rebuilt, Compression::default());
    enc.write_all(stripped.as_bytes())
        .map_err(|e| e.to_string())?;
    enc.finish().map_err(|e| e.to_string())?;
    let stripped_b64 = base64::engine::general_purpose::STANDARD.encode(&rebuilt);

    let restored_stripped = FactorySim::restore_base64(&stripped_b64, sim.catalog.clone())
        .map_err(|e| e.to_string())?;
    assert_eq!(restored_stripped.world.tick, sim.world.tick);
    assert_eq!(
        restored_stripped.world.machines.len(),
        sim.world.machines.len()
    );
    restored_stripped
        .assert_conservation()
        .map_err(|e| e.to_string())?;
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: proptest_cases(64),
        .. ProptestConfig::default()
    })]

    /// The Living Space has walls: whoever goes in or out (Isako or a Mojo),
    /// from and to anywhere, does it on foot through the drawn hatch.
    #[test]
    fn proptest_workers_cross_living_walls_only_through_the_hatch(
        seed in any::<u64>(),
        w in 45u16..=100,
        h in 20u16..=50,
        room_tier in 1u8..=3,
        wid in 0usize..=1,
        outside in (any::<prop::sample::Index>(), any::<prop::sample::Index>()),
        inside in any::<prop::sample::Index>(),
    ) {
        use crate::factory::brain::Task;
        use crate::factory::world::compute_zones;

        let cat = Catalog::load_default().map_err(|e| TestCaseError::fail(e.0))?;
        let mut sim = FactorySim::with_catalog(cat, seed, w, h);
        sim.world.zones = compute_zones(&sim.catalog, w, h, room_tier);
        let zones = sim.world.zones;
        let l = zones.living;
        let hatch = Pos::new(l.x + l.w / 2, l.bottom() - 1);

        // Stay on the home bank: whether the river can be crossed is another test's business.
        let floor: Vec<Pos> = (1..h)
            .flat_map(|y| (w / 3..w).map(move |x| Pos::new(x, y)))
            .filter(|&p| crate::factory::brain::can_walk(p, zones.threshold, &sim.world))
            .filter(|&p| {
                !l.contains(p)
                    && zones.hud.is_none_or(|b| !b.contains(p))
                    && !matches!(
                        sim.world.cell(p).map(|c| c.surface),
                        Some(SurfaceTile::Water | SurfaceTile::Pond { .. })
                    )
            })
            .collect();
        let room: Vec<Pos> = (l.y + 1..l.bottom() - 1)
            .flat_map(|y| (l.x + 1..l.right() - 1).map(move |x| Pos::new(x, y)))
            .collect();
        let start = *outside.0.get(&floor);
        let end = *outside.1.get(&floor);
        let rest = *inside.get(&room);

        sim.brain.workers[wid].pos = start;
        for goal in [rest, end] {
            sim.brain.workers[wid].stack = vec![
                Task::Rest { pos: goal, bark: None, ticks_left: 200 },
                Task::MoveTo(goal),
            ];
            // Room for a dumb Mojo's half-speed waddle.
            for _ in 0..usize::from(w + h) * 4 {
                let prev = sim.brain.workers[wid].pos;
                if prev == goal {
                    break;
                }
                sim.step_one_tick(&[]);
                let cur = sim.brain.workers[wid].pos;
                prop_assert!(
                    prev.x.abs_diff(cur.x) <= 1 && prev.y.abs_diff(cur.y) <= 1,
                    "jumped {prev:?} -> {cur:?}"
                );
                let on_wall = l.contains(cur) && !room.contains(&cur);
                prop_assert!(!on_wall || cur == hatch, "in the wall at {cur:?}, hatch {hatch:?}");
                if l.contains(prev) != l.contains(cur) {
                    prop_assert!(
                        prev == hatch || cur == hatch,
                        "crossed the wall {prev:?} -> {cur:?}, hatch {hatch:?}"
                    );
                    prop_assert_eq!(prev.x, cur.x, "squeezed diagonally past the door jamb");
                }
            }
            prop_assert_eq!(sim.brain.workers[wid].pos, goal, "never arrived");
        }
    }

    /// The HUD column is `Recent` plus, only if there is space, `Inventory` directly
    /// on top of it, clear of the Living Space at every room size.
    #[test]
    fn proptest_hud_column_fits_every_canvas(w in 20u16..=160, h in 12u16..=80, tier in 1u8..=3) {
        use crate::factory::world::{
            DEFAULT_BUILD_LOG_FOOTER_H, INVENTORY_H, compute_build_log_rect, compute_zones,
        };
        let cat = Catalog::load_default().map_err(|e| TestCaseError::fail(e.0))?;
        let zones = compute_zones(&cat, w, h, tier);
        let recent = compute_build_log_rect(w, h, DEFAULT_BUILD_LOG_FOOTER_H);
        prop_assert_eq!(zones.hud.is_some(), recent.is_some());
        if let (Some(hud), Some(recent)) = (zones.hud, recent) {
            prop_assert_eq!((hud.x, hud.w, hud.bottom()), (recent.x, recent.w, recent.bottom()));
            let inventory_h = recent.y - hud.y;
            prop_assert!(inventory_h == 0 || inventory_h >= INVENTORY_H);
            if inventory_h > 0 {
                prop_assert!(zones.east_dock.h >= 5, "no room for a dock: {zones:?}");
                prop_assert!(zones.east_dock.y > zones.living.bottom());
                prop_assert!(zones.east_dock.bottom() < hud.y);
                prop_assert_eq!(zones.hud, compute_zones(&cat, w, h, 1).hud, "moves with the room");
            }
        }
    }

    /// `Inventory` only takes floor nobody has built on, wherever that leaves it.
    #[test]
    fn proptest_inventory_never_covers_what_is_already_built(
        w in 56u16..=100,
        h in 34u16..=60,
        spots in prop::collection::vec(
            (any::<prop::sample::Index>(), any::<prop::sample::Index>(), any::<bool>()), 0..4),
    ) {
        use crate::factory::world::{Rect, compute_zones};
        let cat = Catalog::load_default().map_err(|e| TestCaseError::fail(e.0))?;
        let mut sim = FactorySim::with_catalog(cat, 7, w, h);
        let full = compute_zones(&sim.catalog, w, h, 1).hud
            .ok_or_else(|| TestCaseError::fail("no HUD"))?;
        let crate_kind = sim.catalog.machine_id("storage_crate")
            .ok_or_else(|| TestCaseError::fail("no crate"))?;
        // A workshop from before there was an Inventory box.
        sim.world.zones.hud = None;
        for (ix, iy, ghost) in spots {
            let pos = Pos::new(
                full.x + ix.index(usize::from(full.w)) as u16,
                full.y + iy.index(usize::from(full.h - 7 - 3)) as u16,
            );
            if !sim.world.can_place_machine(&sim.catalog, crate_kind, pos) {
                continue;
            }
            if ghost {
                sim.world.ghosts.insert(pos, crate::factory::world::GhostOp::BuildMachine {
                    kind: crate_kind, recipe: None, target_ore: None,
                });
            } else {
                sim.world.place_machine_raw(&sim.catalog, crate_kind, pos, None, None);
            }
        }
        let ghosts = sim.world.ghosts.clone();
        crate::factory::layout::handle_resize(&sim.catalog, &mut sim.world, w, h);
        let zones = sim.world.zones;
        let hud = zones.hud.ok_or_else(|| TestCaseError::fail("no HUD"))?;
        let recent_y = full.bottom() - 7;
        let sz = sim.catalog.machine(crate_kind).effective_size(sim.world.scale);
        for pos in sim.world.machines.values().map(|m| m.pos).chain(ghosts.keys().copied()) {
            // (`Recent` itself always shows, as before.)
            let m = Rect::new(pos.x, pos.y, u16::from(sz.0), u16::from(sz.1));
            let hit = (hud.y..recent_y)
                .any(|y| (hud.x..hud.right()).any(|x| m.contains(Pos::new(x, y))));
            prop_assert!(!hit, "{hud:?} covers {m:?}");
        }
        crate::factory::layout::handle_resize(&sim.catalog, &mut sim.world, w, h);
        prop_assert_eq!(sim.world.zones, zones, "a steady viewport must settle at once");
    }
}

/// Isako never holds more than her pockets take, scrip aside.
fn assert_pockets_within_limits(sim: &FactorySim) -> Result<(), String> {
    use crate::factory::brain::{POCKET_ITEMS, POCKET_KINDS};
    let isako = &sim.brain.workers[0];
    let held: Vec<_> = isako.pockets(&sim.catalog).collect();
    let total: u32 = held.iter().map(|&(_, q)| q).sum();
    if held.len() > POCKET_KINDS || total > POCKET_ITEMS {
        return Err(format!(
            "tick {}: carrying {held:?} during {:?}",
            sim.world.tick, isako.stack
        ));
    }
    Ok(())
}

/// The upper third of a chat that moves on by a line every 45 seconds.
fn evening_chat(tick: u64) -> Vec<crate::factory::chat_mine::ChatScanRow> {
    let lines: Vec<String> = (0..8)
        .map(|row| {
            let n = tick / 180 + row;
            let text = SAMPLE_WATCH_CHAT[n as usize * 7 % SAMPLE_WATCH_CHAT.len()];
            format!("{text} {n}.")
        })
        .collect();
    scan_lines(&lines.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Within her carry limit she must still get everything built, and keep supplying
/// projects. (She used to stop for good an hour in, holding a batch of parts too
/// small to be collected.)
#[test]
fn isako_keeps_supplying_projects_with_what_she_can_carry() -> Result<(), String> {
    let evening = |seed: u64, w: u16, h: u16| -> Result<(), String> {
        let mut sim = FactorySim::new(seed, w, h).map_err(|e| e.0)?;
        let mut chat = Vec::new();
        for tick in 0..5 * 14_400u64 {
            if tick % 180 == 0 {
                chat = evening_chat(tick);
                sim.quarry.sync_rows(&chat);
            }
            sim.step_one_tick(&chat);
            assert_pockets_within_limits(&sim)?;
            let space = sim.world.shelf_space(&sim.catalog);
            if tick % 20 == 0 && space > 0 {
                let (catalog, world) = (&sim.catalog, &sim.world);
                let book = catalog.book_item;
                let loose = crate::factory::brain::total_available_stock(
                    catalog,
                    world,
                    &sim.brain.workers,
                    book,
                );
                let books = u64::from(world.shelved_books) + loose;
                assert!(books <= u64::from(space), "{books} books for {space}");
            }
        }
        sim.assert_conservation().map_err(|e| e.to_string())?;
        assert!(sim.world.has_bench_or_ghost(), "({w}x{h}) no bench");
        assert!(
            sim.world.completed_milestones.len() >= 2,
            "({w}x{h}) only {} projects done after 5 hours; now: {}",
            sim.world.completed_milestones.len(),
            sim.brain.action_chain(&sim.catalog, &sim.world)
        );
        Ok(())
    };
    std::thread::scope(|scope| {
        let runs = [(42, 78, 34), (1234, 48, 24), (3, 48, 34), (5, 100, 50)]
            .map(|(seed, w, h)| scope.spawn(move || evening(seed, w, h)));
        runs.into_iter()
            .try_for_each(|run| run.join().unwrap_or_else(|_| Err("panicked".to_string())))
    })
}

/// A sawmill takes 20 parts of four kinds: more than she can carry in one go.
#[test]
fn big_crafts_are_staged_in_the_alcove() -> Result<(), String> {
    use crate::factory::brain::Task;
    let mut sim = FactorySim::new(7, 78, 40).map_err(|e| e.0)?;
    let recipe = sim
        .catalog
        .recipes
        .iter()
        .find(|r| r.slug == "craft_sawmill")
        .ok_or("no sawmill recipe")?
        .clone();
    for &(id, qty) in &recipe.inputs {
        *sim.world.ledger.recipe_out.entry(id).or_insert(0) += u64::from(qty);
        let in_pocket = qty.min(2);
        sim.brain.workers[0].add_item(id, in_pocket);
        let catalog = sim.catalog.clone();
        sim.world.store_in_alcove(&catalog, id, qty - in_pocket);
    }
    let wb = sim.world.workbench_pos(&sim.catalog);
    sim.brain.workers[0].stack = vec![Task::HandCraft { recipe: recipe.id }, Task::MoveTo(wb)];
    let sawmill = recipe.outputs[0].0;
    for _ in 0..200 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.brain.workers[0].count(sawmill) == 1 {
            return Ok(());
        }
    }
    Err("the sawmill was never crafted".to_string())
}

/// Workshops from before the limit have her holding everything she ever mined. She
/// has to walk it to the alcove: nothing may vanish, and nothing may teleport.
#[test]
fn overfull_pockets_are_emptied_into_the_alcove_on_foot() -> Result<(), String> {
    let mut sim = FactorySim::new(7, 78, 40).map_err(|e| e.0)?;
    for slug in [
        "stone",
        "coal",
        "iron_ore",
        "zinc_ore",
        "copper_ore",
        "leather",
    ] {
        let id = sim.catalog.item_id(slug).ok_or("no such item")?;
        sim.brain.workers[0].add_item(id, 30);
        *sim.world.ledger.mined.entry(id).or_insert(0) += 30;
    }
    // She was out at the chat seam, on the other side of the workshop.
    let far_away = Pos::new(4, 14);
    sim.brain.workers[0].pos = far_away;
    sim.brain.workers[0].stack.clear();
    let mut sim = FactorySim::restore_base64(
        &sim.save_base64().map_err(|e| e.to_string())?,
        sim.catalog.clone(),
    )
    .map_err(|e| e.to_string())?;
    let coal = sim.catalog.coal_item;
    let bench = sim.world.workbench_pos(&sim.catalog);
    assert!(far_away.manhattan(bench) > 20);
    for _ in 0..400 {
        let (stock, pos) = (
            sim.world.alcove_stock(&sim.catalog, coal),
            sim.brain.workers[0].pos,
        );
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        let now = sim.brain.workers[0].pos;
        assert!(pos.manhattan(now) <= 2, "jumped from {pos:?} to {now:?}");
        if sim.world.alcove_stock(&sim.catalog, coal) > stock {
            assert!(
                now.manhattan(bench) <= 1,
                "stored coal from {now:?}, but the bench is at {bench:?}"
            );
        }
        if assert_pockets_within_limits(&sim).is_ok() {
            return Ok(());
        }
    }
    assert_pockets_within_limits(&sim)
}

/// The HUD may land on a rock when the terminal grows. She must neither pick it
/// nor keep walking up to one she had already picked.
#[test]
fn rocks_under_the_hud_are_left_alone() -> Result<(), String> {
    use crate::factory::brain::Task;
    let mut sim = FactorySim::new(7, 78, 40).map_err(|e| e.0)?;
    let hud = sim.world.zones.hud.ok_or("no HUD")?;
    let buried = Pos::new(hud.x + hud.w / 2, hud.y + hud.h / 2);
    sim.world.cell_mut(buried).ok_or("out of bounds")?.surface =
        SurfaceTile::Rock { boulder: false };
    assert_ne!(sim.world.find_nearest_rock(buried), Some(buried));

    let job = Task::RemoveEntity {
        pos: buried,
        ticks_left: 4,
    };
    sim.brain.workers[0].stack = vec![job.clone(), Task::MoveTo(buried)];
    for _ in 0..200 {
        sim.step_one_tick(&[]);
    }
    assert!(
        !sim.brain.workers[0].stack.iter().any(|t| matches!(
        t, Task::RemoveEntity { pos, .. } if *pos == buried)),
        "stuck on a buried rock"
    );
    Ok(())
}

/// Less dock is left once the HUD has its `Inventory` box; crates that no longer
/// fit must stay near the dock, not land in the opposite corner.
#[test]
fn overflowing_dock_machines_stay_near_the_dock() -> Result<(), String> {
    let mut sim = FactorySim::new(7, 78, 34).map_err(|e| e.0)?;
    let slot = sim.catalog.machine_id("storage_crate").ok_or("no crate")?;
    let node = crate::factory::layout::PlannedNode {
        kind: slot,
        recipe: None,
        target_ore: None,
        layer: 0,
    };
    let belt = sim.catalog.item_id("belt_segment").ok_or("no belt")?;
    crate::factory::layout::plan_blueprint(&sim.catalog, &mut sim.world, vec![node; 4], &[], belt);
    let spots: Vec<Pos> = sim.world.ghosts.keys().copied().collect();
    assert_eq!(spots.len(), 4);
    assert!(
        spots.iter().all(|p| p.x > 78 / 2),
        "crates strayed from the dock: {spots:?}"
    );
    Ok(())
}

/// A workshop with a smelter full of ore and no fuel, `coal` in a pile out by the
/// chat, and Isako having a long rest at home.
fn cold_smelter(coal: u32) -> Result<(FactorySim, u32), String> {
    let mut sim = FactorySim::new(9, 78, 34).map_err(|e| e.0)?;
    let smelter = sim.catalog.machine_id("burner_smelter").ok_or("smelter")?;
    let smelter_item = sim.catalog.machine(smelter).item;
    let iron = sim.catalog.item_id("iron_ore").ok_or("iron")?;
    let recipe = sim
        .catalog
        .recipes
        .iter()
        .find(|r| r.slug == "smelt_iron_raw")
        .map(|r| r.id);
    let uid = sim
        .world
        .place_machine_raw(&sim.catalog, smelter, Pos::new(30, 12), recipe, None)
        .ok_or("no space for the smelter")?;
    let coal_item = sim.catalog.coal_item;
    let dropped = sim.world.drop_floor_pile(Pos::new(3, 8), coal_item, coal);
    assert_eq!(dropped, coal);
    if let Some(m) = sim.world.machines.get_mut(&uid) {
        m.inputs.insert(iron, 16);
    }
    *sim.world.ledger.recipe_out.entry(smelter_item).or_insert(0) += 1;
    *sim.world.ledger.mined.entry(coal_item).or_insert(0) += u64::from(coal);
    *sim.world.ledger.mined.entry(iron).or_insert(0) += 16;
    let home = sim.world.workbench_pos(&sim.catalog);
    sim.brain.workers[0].pos = home;
    sim.brain.workers[0].stack = vec![crate::factory::brain::Task::Rest {
        pos: home,
        bark: None,
        ticks_left: 5_000,
    }];
    Ok((sim, uid))
}

/// Keeping the furnaces lit is the Mojos' job, wherever Isako is and however little
/// coal there is.
#[test]
fn mojos_carry_coal_from_the_chat_to_a_cold_smelter() -> Result<(), String> {
    let (mut sim, uid) = cold_smelter(4)?;
    for _ in 0..1_500 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.world.machines[&uid].outputs.values().sum::<u32>() > 0 {
            return Ok(());
        }
    }
    Err("the smelter was never lit".to_string())
}

/// If the Mojos can't be bothered either, Isako does get up and light it herself.
#[test]
fn isako_lights_a_cold_smelter_once_her_patience_runs_out() -> Result<(), String> {
    let (mut sim, uid) = cold_smelter(8)?;
    sim.brain.workers[0].stack.clear();
    for mojo in &mut sim.brain.workers[1..] {
        mojo.stack = vec![crate::factory::brain::Task::Rest {
            pos: mojo.pos,
            bark: None,
            ticks_left: 60_000,
        }];
    }
    for tick in 0..14_400 {
        sim.step_one_tick(&[]);
        let m = &sim.world.machines[&uid];
        if m.fuel_qty > 0 || m.fuel_ticks_left > 0 {
            assert!(tick > 400, "that's the Mojos' job: gave in at tick {tick}");
            return Ok(());
        }
    }
    Err("an hour in the cold".to_string())
}

/// Two Mojos never set out for the same single thing on the floor.
#[test]
fn mojos_split_the_work_between_them() -> Result<(), String> {
    use crate::factory::brain::Task;
    let (mut sim, _) = cold_smelter(1)?;
    let leather = sim.catalog.leather_item;
    for pos in [Pos::new(20, 14), Pos::new(24, 20)] {
        assert_eq!(sim.world.drop_floor_pile(pos, leather, 1), 1);
        *sim.world.ledger.depot_imported.entry(leather).or_insert(0) += 1;
    }
    let mut hauls = 0;
    for _ in 0..2_000 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        let from: Vec<Pos> = sim.brain.workers[1..]
            .iter()
            .filter_map(|w| match w.stack.as_slice() {
                [
                    _,
                    _,
                    Task::Transfer {
                        machine_uid: None, ..
                    },
                    Task::MoveTo(pile),
                ] => Some(*pile),
                _ => None,
            })
            .collect();
        hauls = hauls.max(from.len());
        assert!(
            from.len() < 2 || from[0] != from[1],
            "both are off to {:?}",
            from[0]
        );
    }
    assert_eq!(hauls, 2, "the Mojos never worked at the same time");
    assert_eq!(sim.world.floor_pile_count(), 0, "something was left lying");
    Ok(())
}

/// Isako leaves coal by the chat, where it stays until a furnace needs it.
#[test]
fn isako_piles_up_coal_by_the_chat_and_nobody_tidies_it_away() -> Result<(), String> {
    use crate::factory::chores::Chore;
    let (mut sim, uid) = cold_smelter(1)?;
    let coal = sim.catalog.coal_item;
    // Nothing to burn it on: the furnace is full.
    if let Some(m) = sim.world.machines.get_mut(&uid) {
        m.fuel_item = Some(coal);
        m.fuel_qty = 100;
        m.inputs.clear();
    }
    sim.world.take_floor_pile(Pos::new(3, 8), coal, 1);
    sim.brain.workers[0].stack.clear();
    let mut heaped_at = None;
    for tick in 0..2_400u32 {
        sim.step_one_tick(&[]);
        let heap = sim.world.coal_heap.and_then(|p| {
            sim.world
                .floor_piles()
                .find(|&(at, item, _)| at == p && item == coal)
        });
        match (heap, heaped_at) {
            (Some((pos, _, qty)), None) => {
                assert!(pos.x <= 13, "that's not by the chat: {pos:?}");
                assert!(qty >= 4, "only {qty}");
                heaped_at = Some(tick);
            }
            (None, Some(since)) => {
                return Err(format!("the heap from tick {since} was gone by {tick}"));
            }
            _ => {}
        }
        if heaped_at.is_none() {
            assert!(
                !matches!(sim.brain.whims.doing, Some(Chore::Tidy)),
                "tidying before there's any coal"
            );
        }
    }
    heaped_at.map(|_| ()).ok_or("no coal heap".to_string())
}

/// She's twelve. With a project waiting for parts, she still goes for a swim now and
/// then, and still gets most of the evening's work done.
#[test]
fn isako_takes_time_off_with_work_left_to_do() -> Result<(), String> {
    use crate::factory::chores::Chore;
    for (seed, w, h) in [(42, 78, 34), (1234, 48, 24)] {
        let mut sim = FactorySim::new(seed, w, h).map_err(|e| e.0)?;
        let (mut swims, mut off, mut last) = (0u32, 0u32, None);
        let ticks = 3 * 14_400u32;
        let mut chat = Vec::new();
        for tick in 0..ticks {
            if tick % 180 == 0 {
                chat = evening_chat(u64::from(tick));
                sim.quarry.sync_rows(&chat);
            }
            sim.step_one_tick(&chat);
            if tick % 20 == 0 {
                assert_can_get_home(&sim)?;
            }
            let doing = sim.brain.whims.doing;
            if doing != last && doing == Some(Chore::Swim) && sim.world.macro_project.is_some() {
                swims += 1;
            }
            last = doing;
            off += u32::from(doing.is_some_and(Chore::is_leisure));
        }
        let saved = sim.save_base64().map_err(|e| e.to_string())?;
        let restored =
            FactorySim::restore_base64(&saved, sim.catalog.clone()).map_err(|e| e.to_string())?;
        assert_eq!(restored.brain.whims.bored, sim.brain.whims.bored);
        assert_eq!(restored.brain.whims.doing, sim.brain.whims.doing);
        assert_eq!(restored.world.coal_heap, sim.world.coal_heap);
        assert!(swims >= 3, "({w}x{h}) only {swims} swims in 3 hours");
        assert!(
            off < ticks * 3 / 10,
            "({w}x{h}) took {}% of the time off",
            off * 100 / ticks
        );
    }
    Ok(())
}

/// Wherever she is, there's a way home on foot. Otherwise she would be stuck for good.
fn assert_can_get_home(sim: &FactorySim) -> Result<(), String> {
    let from = sim.brain.workers[0].pos;
    let home = sim.world.zones.threshold;
    if crate::factory::brain::can_walk(from, home, &sim.world) {
        return Ok(());
    }
    Err(format!(
        "no way home to {home:?} from {from:?} ({:?}) at tick {}",
        sim.world.cell(from).map(|c| c.surface),
        sim.world.tick
    ))
}

/// A workshop with a finished bridge and everything she needs to sit outdoors.
fn riverside(w: u16, h: u16) -> Result<FactorySim, String> {
    let mut sim = FactorySim::new(77, w, h).map_err(|e| e.0)?;
    let bridge = sim.catalog.bridge_item;
    let span = sim.world.find_river_bridge_span().ok_or("no river")?;
    for &p in &span {
        if let Some(c) = sim.world.cell_mut(p) {
            c.surface = SurfaceTile::Bridge {
                backing_item: bridge,
            };
        }
        *sim.world.ledger.recipe_out.entry(bridge).or_insert(0) += 1;
    }
    sim.world.wear_paths();
    Ok(sim)
}

fn hand(sim: &mut FactorySim, item: ItemId, qty: u32) {
    sim.world.store_in_alcove(&sim.catalog, item, qty);
    *sim.world.ledger.depot_imported.entry(item).or_insert(0) += u64::from(qty);
}

fn furnish(sim: &mut FactorySim, slug: &str) -> Result<(), String> {
    let id = sim.catalog.prop_id(slug).ok_or("prop")?;
    let prop = sim.catalog.prop(id);
    sim.world.living_props.insert(prop.slot, id);
    *sim.world.ledger.recipe_out.entry(prop.item).or_insert(0) += 1;
    Ok(())
}

/// Both ends of the bridge get a path. The bench goes on the far side, which there is
/// no other way to, off the path, and she can walk to it.
#[test]
fn the_bridge_gets_paths_and_a_bench_on_the_far_side() -> Result<(), String> {
    use crate::factory::brain::can_walk;
    use crate::factory::world::Seat;
    for (w, h) in [(48, 24), (72, 32), (78, 34), (78, 44), (100, 50), (120, 60)] {
        let mut sim = riverside(w, h)?;
        let (near, far) = sim.world.bridge_ends().ok_or("no bridge")?;
        for end in [near, far] {
            let surface = sim.world.cell(end).map(|c| c.surface);
            assert_eq!(surface, Some(SurfaceTile::Path), "({w}x{h}) at {end:?}");
        }
        let home = sim.world.zones.threshold;
        let mut unbridged = sim.world.clone();
        for c in &mut unbridged.cells {
            if matches!(c.surface, SurfaceTile::Bridge { .. }) {
                c.surface = SurfaceTile::Water;
            }
        }
        assert!(can_walk(home, near, &unbridged), "({w}x{h})");
        assert!(
            !can_walk(home, far, &unbridged),
            "({w}x{h}) that's no far side"
        );

        let plank = sim.catalog.wood_plank_item;
        hand(&mut sim, plank, 12);
        sim.world.unlocked_machines.clear();
        let mut seat = None;
        for _ in 0..4_000 {
            sim.step_one_tick(&[]);
            sim.assert_conservation().map_err(|e| e.to_string())?;
            seat = sim
                .world
                .seats()
                .find(|&(_, s)| s == Seat::Bench)
                .map(|(p, _)| p);
            if seat.is_some() {
                break;
            }
        }
        let seat = seat.ok_or(format!("({w}x{h}) no bench"))?;
        assert!(can_walk(home, seat, &sim.world));
        assert!(
            !can_walk(home, seat, &unbridged),
            "({w}x{h}) on the near side"
        );
    }
    Ok(())
}

/// A new book is read once and goes on the shelf. She only takes one down again when
/// the shelf is full, and then buys no more.
#[test]
fn a_book_is_read_once_until_the_shelf_is_full() -> Result<(), String> {
    use crate::factory::brain::{Pastime, Task};
    use crate::factory::chores::Chore;
    let mut sim = riverside(78, 34)?;
    furnish(&mut sim, "plank_bookshelf")?;
    let (book, bench) = (sim.catalog.book_item, sim.catalog.bench_item);
    let space = sim.world.shelf_space(&sim.catalog);
    assert_eq!(space, 4);
    *sim.world.ledger.recipe_out.entry(bench).or_insert(0) += 1;
    let spot = *sim
        .world
        .bench_spots()
        .first()
        .ok_or("no room for a bench")?;
    assert!(sim.world.place_bench(spot, bench));
    hand(&mut sim, book, space);

    let (mut reads, mut reading) = (0, false);
    for tick in 0..60_000 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        let isako = &sim.brain.workers[0];
        let now = matches!(isako.stack.last(), Some(Task::Laze { pos, pastime: Pastime::Read, .. }) if *pos == isako.pos);
        if now && !reading {
            assert_eq!(isako.count(book), 1, "reading without a book");
            // The books on the shelf are the ones she's read, one for each time so far.
            if reads < space {
                assert_eq!(sim.world.shelved_books, reads, "tick {tick}");
            } else {
                assert_eq!(sim.world.shelved_books, space - 1, "tick {tick}");
            }
            reads += 1;
        }
        reading = now;
        if sim.world.shelved_books == space {
            assert_ne!(sim.brain.whims.doing, Some(Chore::BuyBook));
        }
        if reads > space + 1 && !now {
            return Ok(());
        }
    }
    Err(format!("only {reads} reads"))
}

/// Without a shelf there's no reading.
#[test]
fn she_needs_a_shelf_before_she_buys_or_reads_books() -> Result<(), String> {
    use crate::factory::chores::Chore;
    let mut sim = riverside(78, 34)?;
    let book = sim.catalog.book_item;
    hand(&mut sim, book, 1);
    for _ in 0..8_000 {
        sim.step_one_tick(&[]);
        let doing = sim.brain.whims.doing;
        assert!(!matches!(doing, Some(Chore::Read | Chore::BuyBook)));
        if sim.world.shelf_space(&sim.catalog) > 0 {
            break;
        }
    }
    Ok(())
}

/// Once the workshop makes brass, and there's a room for it, the plank shelf makes way
/// for the big one. The books move over.
#[test]
fn the_plank_shelf_is_replaced_when_there_is_brass() -> Result<(), String> {
    let mut sim = riverside(78, 34)?;
    for slug in [
        "plank_bookshelf",
        "coal_oil_lamp",
        "bedroll_pallet",
        "folded_rag",
    ] {
        furnish(&mut sim, slug)?;
    }
    let book = sim.catalog.book_item;
    sim.world.shelved_books = 3;
    *sim.world.ledger.depot_imported.entry(book).or_insert(0) += 3;
    for slug in ["wood_plank", "andesite_alloy", "brass_ingot"] {
        let item = sim.catalog.item_id(slug).ok_or("item")?;
        hand(&mut sim, item, 40);
    }
    sim.world.room_tier = 2;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..40_000 {
        sim.step_one_tick(&chat);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.world.shelf_space(&sim.catalog) == 12 {
            assert!(sim.world.shelved_books >= 3);
            return Ok(());
        }
    }
    Err("still the plank shelf".to_string())
}

/// She may drop off under a tree. Nobody saws it down over her head.
#[test]
fn the_tree_she_sleeps_under_is_left_standing() -> Result<(), String> {
    use crate::factory::brain::{Pastime, Task};
    use crate::factory::world::Seat;
    let mut sim = riverside(78, 34)?;
    let seed = sim.catalog.tree_seed_item;
    for _ in 0..6 {
        let pos = sim
            .world
            .find_grove_plant_pos()
            .ok_or("no room for a tree")?;
        *sim.world.ledger.mined.entry(seed).or_insert(0) += 1;
        assert!(sim.world.plant_tree(pos));
        if let Some(c) = sim.world.cell_mut(pos) {
            c.surface = SurfaceTile::Tree {
                stage: 2,
                grow_ticks: 0,
            };
        }
    }
    let (seat, tree) = sim
        .world
        .seats()
        .find_map(|(p, s)| match s {
            Seat::Tree(t) => Some((p, t)),
            Seat::Bench => None,
        })
        .ok_or("nowhere to sit")?;
    sim.brain.workers[0].stack = vec![
        Task::Laze {
            pos: seat,
            pastime: Pastime::Nap,
            ticks_left: 160,
        },
        Task::MoveTo(seat),
    ];
    let mut slept = 0;
    for _ in 0..400 {
        sim.step_one_tick(&[]);
        let view = sim.snapshot_view();
        if view.workers[0].lazing == Some(Pastime::Nap) {
            slept += 1;
            assert_eq!(view.action_chain, "Doze under a Tree");
            // What a sawmill does whenever it has room.
            while let Some(p) = sim.world.find_mature_tree() {
                assert_ne!(p, tree);
                sim.world.chop_mature_tree(&sim.catalog, p);
            }
        }
    }
    assert!(slept > 100, "slept for {slept} ticks");
    assert_eq!(sim.world.shade, None, "still reserved after she left");
    assert!(sim.world.find_mature_tree().is_some());
    Ok(())
}

/// Swimming, she drifts along the bank a tile at a time, stays in the water, and can
/// always get out.
#[test]
fn isako_drifts_along_the_bank_as_she_swims() -> Result<(), String> {
    use crate::factory::brain::{Task, can_walk};
    for (w, h) in [(48, 24), (78, 34), (100, 50)] {
        for bridged in [false, true] {
            let mut sim = if bridged {
                riverside(w, h)?
            } else {
                FactorySim::new(77, w, h).map_err(|e| e.0)?
            };
            let water = sim.world.find_swim_water_tile().ok_or("no water")?;
            sim.brain.workers[0].pos = water;
            sim.brain.workers[0].stack = vec![Task::Rest {
                pos: water,
                bark: None,
                ticks_left: 2_000,
            }];
            let mut been = std::collections::BTreeSet::new();
            let mut at = water;
            for _ in 0..1_900 {
                sim.step_one_tick(&[]);
                let view = sim.snapshot_view();
                let now = view.workers[0].pos;
                assert!(now.manhattan(at) <= 2, "jumped {at:?} -> {now:?}");
                assert!(view.workers[0].swimming, "ashore at {now:?}");
                assert_eq!(view.action_chain, "Swim in River");
                assert!(can_walk(now, sim.world.zones.threshold, &sim.world));
                been.insert(now);
                at = now;
            }
            assert!(been.len() >= 4, "({w}x{h}) only {been:?}");
        }
    }
    Ok(())
}

/// A terminal that grows mid-game makes the river longer, which may cut off what has
/// been built west of it. She works on regardless, and doesn't get stuck out there.
#[test]
fn a_growing_river_does_not_stop_the_workshop() -> Result<(), String> {
    for (seed, hours_before) in [(3, 1), (4, 3)] {
        let mut sim = FactorySim::new(seed, 48, 24).map_err(|e| e.0)?;
        let mut chat = Vec::new();
        let mut before = 0;
        for tick in 0..(hours_before + 4) * 14_400u64 {
            if tick % 180 == 0 {
                chat = evening_chat(tick);
                sim.quarry.sync_rows(&chat);
            }
            if tick == hours_before * 14_400 {
                before = sim.world.completed_milestones.len();
                let (catalog, world) = (&sim.catalog, &mut sim.world);
                crate::factory::layout::handle_resize(catalog, world, 100, 50);
            }
            sim.step_one_tick(&chat);
            if tick % 20 == 0 {
                assert_can_get_home(&sim)?;
            }
        }
        sim.assert_conservation().map_err(|e| e.to_string())?;
        let after = sim.world.completed_milestones.len();
        assert!(after > before, "nothing finished: {before} -> {after}");
    }
    Ok(())
}

/// The nearest rock may be across the river. She goes for the nearest she can get to.
#[test]
fn a_rock_across_the_river_does_not_stop_her_from_breaking_others() -> Result<(), String> {
    use crate::factory::brain::can_walk;
    let mut sim = riverside(78, 34)?;
    let (here, across) = sim.world.bridge_ends().ok_or("no bridge")?;
    let rock = (0..sim.world.cells.len())
        .map(|i| sim.world.cells[i].surface)
        .find(|s| matches!(s, SurfaceTile::Rock { .. }))
        .ok_or("no rock at home")?;
    for c in &mut sim.world.cells {
        if matches!(c.surface, SurfaceTile::Bridge { .. }) {
            c.surface = SurfaceTile::Water;
        }
    }
    if let Some(c) = sim.world.cell_mut(across) {
        c.surface = rock;
    }
    assert!(sim.world.is_harvestable_rock(across));
    assert!(!can_walk(here, across, &sim.world));
    let chosen = sim.world.find_nearest_rock(here).ok_or("no rock")?;
    assert!(
        can_walk(here, chosen, &sim.world),
        "chose {chosen:?} from {here:?}"
    );
    Ok(())
}

/// The world's idea of what's out of reach agrees with her feet, bridge or no bridge,
/// also after the window has grown and the river with it.
#[test]
fn what_is_cut_off_is_what_she_cannot_walk_to() -> Result<(), String> {
    use crate::factory::brain::can_walk;
    let check = |sim: &FactorySim, what: &str| {
        let world = &sim.world;
        let cut_off = world.cut_off();
        let mut across = 0;
        for y in 1..world.height {
            for x in 0..world.width {
                let p = Pos::new(x, y);
                let skip = matches!(
                    world.cell(p).map(|c| c.surface),
                    Some(SurfaceTile::Water | SurfaceTile::Pond { .. })
                ) || world.zones.living.contains(p)
                    || world.zones.hud.is_some_and(|hud| hud.contains(p));
                if !skip {
                    let walks = can_walk(world.zones.threshold, p, world);
                    assert_eq!(cut_off.contains(p), !walks, "{what} at {p:?}");
                    // The strip below the river, under the status line, is of no use.
                    across += u32::from(!walks && y < world.height - 2);
                }
            }
        }
        across
    };
    for (w, h) in [(48, 24), (78, 34), (100, 50), (120, 60)] {
        let sim = FactorySim::new(5, w, h).map_err(|e| e.0)?;
        assert!(check(&sim, &format!("{w}x{h}")) > 0);
        assert_eq!(check(&riverside(w, h)?, &format!("{w}x{h} bridged")), 0);
    }
    let mut sim = FactorySim::new(5, 48, 24).map_err(|e| e.0)?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..14_400 {
        sim.step_one_tick(&chat);
    }
    crate::factory::layout::handle_resize(&sim.catalog, &mut sim.world, 100, 50);
    check(&sim, "grown");
    Ok(())
}

/// Logs on the far bank are neither counted nor fetched.
#[test]
fn a_pile_across_the_river_is_left_alone_until_there_is_a_bridge() -> Result<(), String> {
    use crate::factory::brain::total_available_stock;
    let mut sim = riverside(78, 34)?;
    let (_, across) = sim.world.bridge_ends().ok_or("no bridge")?;
    let log = sim.catalog.wood_log_item;
    if let Some(c) = sim.world.cell_mut(across) {
        c.surface = SurfaceTile::FloorPile {
            item: log,
            count: 5,
        };
    }
    let stock =
        |sim: &FactorySim| total_available_stock(&sim.catalog, &sim.world, &sim.brain.workers, log);
    assert_eq!(stock(&sim), 5);
    assert_eq!(sim.world.find_floor_pile_for_item(log), Some((across, 5)));
    for c in &mut sim.world.cells {
        if matches!(c.surface, SurfaceTile::Bridge { .. }) {
            c.surface = SurfaceTile::Water;
        }
    }
    assert_eq!(stock(&sim), 0);
    assert_eq!(sim.world.find_floor_pile_for_item(log), None);
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: proptest_cases(32),
        .. ProptestConfig::default()
    })]

    /// Whatever the size of the window, there's room for the bridge's paths and a bench,
    /// also after she has planted trees wherever she can.
    #[test]
    fn proptest_there_is_room_for_a_bench_across_the_bridge(
        w in 44u16..=130,
        h in 22u16..=64,
    ) {
        let mut sim = riverside(w, h).map_err(TestCaseError::fail)?;
        while let Some(p) = sim.world.find_grove_plant_pos() {
            prop_assert!(sim.world.plant_tree(p));
        }
        let ends = sim.world.bridge_ends();
        prop_assert!(ends.is_some(), "no bridge ends");
        for end in ends.map_or([None; 2], |(a, b)| [Some(a), Some(b)]).into_iter().flatten() {
            prop_assert_eq!(sim.world.cell(end).map(|c| c.surface), Some(SurfaceTile::Path));
        }
        let spots = sim.world.bench_spots();
        prop_assert!(!spots.is_empty(), "no room for a bench");
        for c in &mut sim.world.cells {
            if matches!(c.surface, SurfaceTile::Bridge { .. }) {
                c.surface = SurfaceTile::Water;
            }
        }
        let cut_off = sim.world.cut_off();
        prop_assert!(spots.iter().all(|&p| cut_off.contains(p)), "on the near side");
    }

    /// The window may change size while she sits across the river. She gets home, and
    /// nothing is lost.
    #[test]
    fn proptest_resizing_while_she_sits_on_the_bench(
        w in 48u16..=100,
        h in 24u16..=50,
        to in (40u16..=130, 20u16..=64),
        back in any::<bool>(),
    ) {
        use crate::factory::brain::{Pastime, Task};
        let mut sim = riverside(w, h).map_err(TestCaseError::fail)?;
        let bench = sim.catalog.bench_item;
        let spot = sim.world.bench_spots()[0];
        prop_assert!(sim.world.place_bench(spot, bench));
        *sim.world.ledger.recipe_out.entry(bench).or_insert(0) += 1;
        let seat = Pos::new(spot.x + 1, spot.y - 1);
        sim.brain.workers[0].pos = seat;
        sim.brain.workers[0].stack = vec![Task::Laze {
            pos: seat,
            pastime: Pastime::SpaceOut,
            ticks_left: 200,
        }];
        let chat = scan_lines(SAMPLE_WATCH_CHAT);
        let mut been = std::collections::BTreeSet::new();
        for (ticks, size) in [(40u32, (w, h)), (400, to), (1200, if back { (w, h) } else { to })] {
            for _ in 0..ticks {
                let now_ms = sim.world.tick * SIM_TICK_MS + SIM_TICK_MS;
                sim.step(&SimInput { viewport: size, now_ms, chat_rows: chat.clone(), active: true });
                assert_can_get_home(&sim).map_err(TestCaseError::fail)?;
                been.insert(sim.brain.workers[0].pos);
            }
            let c = sim.assert_conservation();
            prop_assert!(c.is_ok(), "{:?}", c);
        }
        prop_assert!(been.len() > 20, "she hardly moved: {:?}", been);
    }
}

/// Edge-to-edge terrain biome, reusable pond stamp with fish, and clearable bushes
/// that yield cleanly to factory construction.
#[test]
fn terrain_covers_outdoor_pane_with_pond_and_clearable_bushes() -> Result<(), String> {
    use crate::factory::terrain::{FeatureBounds, GroundTile, stamp_pond_at};
    use crate::factory::world::Rect;

    let sim = FactorySim::new(11, 78, 34).map_err(|e| e.0)?;
    let mut ground_kinds = std::collections::BTreeSet::new();
    let mut pond_tiles = 0usize;
    let mut fish_tiles = 0usize;
    let mut bush_pos: Option<Pos> = None;

    for y in 1..32 {
        for x in 0..78 {
            let p = Pos::new(x, y);
            if sim.world.zones.living.contains(p)
                || sim.world.zones.hud.is_some_and(|h| h.contains(p))
            {
                continue;
            }
            let c = sim.world.cell(p).ok_or("missing cell")?;
            ground_kinds.insert(c.ground);
            match c.surface {
                SurfaceTile::Pond { fish } => {
                    pond_tiles += 1;
                    if fish {
                        fish_tiles += 1;
                    }
                }
                SurfaceTile::Bush => {
                    bush_pos.get_or_insert(p);
                }
                _ => {}
            }
        }
    }

    assert!(
        ground_kinds.contains(&GroundTile::Meadow)
            && ground_kinds.contains(&GroundTile::Dirt)
            && ground_kinds.contains(&GroundTile::Pebble)
            && ground_kinds.contains(&GroundTile::Reed),
        "expected rich ground cover across pane, got {ground_kinds:?}"
    );
    assert!(pond_tiles >= 6, "expected pond tiles, got {pond_tiles}");
    assert!(fish_tiles >= 1, "expected fish tiles in pond");
    assert!(
        sim.world.find_pond_fishing_spot().is_some(),
        "expected walkable fishing bank next to pond"
    );

    // Clearable bush: machines/belts can build directly over it.
    if let Some(bp) = bush_pos {
        assert!(sim.world.is_open(bp), "bush must be buildable-over");
    }

    // Reusable Phase-4 destination stamp: `stamp_pond_at` works on an arbitrary canvas.
    let mut dest = FactorySim::new(99, 48, 24).map_err(|e| e.0)?;
    for c in &mut dest.world.cells {
        if !matches!(c.surface, SurfaceTile::MachinePart { .. }) {
            c.surface = SurfaceTile::Empty;
            c.ground = GroundTile::Dirt;
        }
    }
    let bounds = FeatureBounds {
        area: Rect::new(2, 2, 40, 18),
        keep_out: vec![dest.world.zones.living],
    };
    let pond_rect = stamp_pond_at(&mut dest.world, &bounds, Pos::new(8, 8), 5, 3, 42);
    assert!(pond_rect.is_some(), "reusable pond stamp must succeed");
    assert!(dest.world.find_pond_fishing_spot().is_some());
    Ok(())
}

/// Isako crafts a fishing rod from wood planks, walks to the pond bank, casts her
/// line (`WorkerView::fishing`), catches & releases, returns the rod to her alcove,
/// and conserves mass on every tick.
#[test]
fn isako_crafts_a_fishing_rod_and_fishes_at_the_pond() -> Result<(), String> {
    use crate::factory::brain::WorkerKind;
    let mut sim = riverside(78, 34)?;
    let plank = sim.catalog.wood_plank_item;
    hand(&mut sim, plank, 8);
    let chat = scan_lines(SAMPLE_WATCH_CHAT);

    let mut saw_fishing = false;
    let mut saw_rod = false;
    let rod = sim.catalog.fishing_rod_item;
    for _ in 0..24_000 {
        sim.step_one_tick(&chat);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.total_in_world(rod) > 0 {
            saw_rod = true;
        }
        let view = sim.snapshot_view();
        if view
            .workers
            .iter()
            .any(|w| w.kind == WorkerKind::Isako && w.fishing.is_some())
        {
            saw_fishing = true;
            break;
        }
    }
    assert!(saw_rod, "expected Isako to craft a fishing rod");
    assert!(saw_fishing, "expected Isako to fish at the pond");
    // Let her finish fishing and put the rod away without losing mass.
    for _ in 0..400 {
        sim.step_one_tick(&chat);
        sim.assert_conservation().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Isako starts on bare dirt in her alcove, lays wooden floorboards tile-by-tile
/// (1:1 conserved `wood_plank`), extends them when her room grows, and refunds any
/// out-of-bounds planks into alcove storage if the viewport shrinks.
#[test]
fn isako_lays_wooden_planks_tile_by_tile_and_refunds_on_shrink() -> Result<(), String> {
    let mut sim = riverside(78, 34)?;
    assert!(
        sim.world.living_planks.is_empty(),
        "alcove must start with bare dirt"
    );
    // Give her a Press + Assembler + spare planks so Chore::Flooring is eligible.
    let prod = sim.world.zones.production;
    for slug in ["mechanical_press", "deployer_assembler"] {
        let mid = sim.catalog.machine_id(slug).ok_or(slug)?;
        let item = sim.catalog.machine(mid).item;
        let mut placed = false;
        'find_spot: for y in prod.y..prod.bottom() {
            for x in prod.x..prod.right() {
                let p = Pos::new(x, y);
                if sim
                    .world
                    .place_machine_raw(&sim.catalog, mid, p, None, None)
                    .is_some()
                {
                    *sim.world.ledger.recipe_out.entry(item).or_insert(0) += 1;
                    placed = true;
                    break 'find_spot;
                }
            }
        }
        assert!(placed, "failed to place {slug}");
    }
    let plank = sim.catalog.wood_plank_item;
    hand(&mut sim, plank, 48);
    let chat = scan_lines(SAMPLE_WATCH_CHAT);

    for _ in 0..16_000 {
        sim.step_one_tick(&chat);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.world.living_planks.len() >= 6 {
            break;
        }
    }
    let laid = sim.world.living_planks.len();
    assert!(
        laid >= 6,
        "expected Isako to lay >= 6 floor planks, got {laid}"
    );

    // Shrinking the viewport so the Living Space shifts must refund any out-of-bounds
    // planks 1:1 back to alcove storage with zero conservation delta.
    crate::factory::layout::handle_resize(&sim.catalog, &mut sim.world, 48, 24);
    let inner = sim.world.living_inner_rect();
    assert!(
        sim.world.living_planks.keys().all(|&p| inner.contains(p)),
        "no floor plank may remain outside living_inner_rect after shrink"
    );
    sim.assert_conservation().map_err(|e| e.to_string())?;
    Ok(())
}

/// Furniture lands in preferred non-overlapping alcove spots (never overlapping the
/// workbench or hatch doorway), and Isako physically rearranges misplaced props
/// when her room expands.
#[test]
fn isako_prefers_alcove_spots_and_rearranges_furniture() -> Result<(), String> {
    use crate::factory::catalog::LivingSlot;

    let mut sim = riverside(78, 34)?;
    for slug in [
        "crate_planning_table",
        "bedroll_pallet",
        "coal_oil_lamp",
        "plank_bookshelf",
    ] {
        let pid = sim.catalog.prop_id(slug).ok_or("prop")?;
        let item = sim.catalog.prop(pid).item;
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += 1;
        let old = sim.world.install_living_prop(&sim.catalog, pid, None);
        assert!(old.is_none());
    }
    sim.assert_conservation().map_err(|e| e.to_string())?;

    let inner = sim.world.living_inner_rect();
    let light_pos = sim.world.living_prop_pos[&LivingSlot::Light];
    let books_pos = sim.world.living_prop_pos[&LivingSlot::Books];
    let bed_pos = sim.world.living_prop_pos[&LivingSlot::Bed];
    let desk_pos = sim.world.living_prop_pos[&LivingSlot::Desk];
    assert_eq!(light_pos.y, inner.y, "Light should hug back wall");
    assert_eq!(books_pos.y, inner.y, "Bookshelf should hug back wall");
    assert!(bed_pos.x >= desk_pos.x, "Bed should sit right of Desk");

    // Expand room to Studio (Tier 2): Bed & Bookshelf should want to move into the
    // newly opened Studio corners, and Isako moves them while conserving mass.
    sim.world.room_tier = 2;
    sim.world.zones = sim.world.fitted_zones(&sim.catalog);
    sim.world.relocate_workbench_into_living(&sim.catalog);
    let pending = sim.world.find_prop_to_rearrange(&sim.catalog);
    assert!(
        pending.is_some(),
        "expanding to Studio should prompt furniture rearrangement"
    );
    let (moved_slot, old_pos, _target_pos) = pending.ok_or("pending move")?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    let mut moved = false;
    for _ in 0..8_000 {
        sim.step_one_tick(&chat);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.world.living_prop_pos.get(&moved_slot).copied() != Some(old_pos) {
            moved = true;
            break;
        }
    }
    assert!(
        moved,
        "expected Isako to move {moved_slot:?} out of {old_pos:?}"
    );
    Ok(())
}

/// Regression (live trace Baughn 2026-12-25): Pain-ROI must not treat a Tier-2
/// `hand_ticks: None` alternate recipe (`craft_belt_synthetic`) as a 999-tick
/// machine-only unlock when the output already has a T1 hand-craftable recipe.
/// Day 1 must build `mechanical_press` before `deployer_assembler` and configure
/// the Assembler to a T1 continuous intermediate, not `craft_belt_synthetic`.
#[test]
fn pain_roi_builds_press_before_assembler_and_picks_t1_intermediate_recipe() -> Result<(), String> {
    use crate::factory::GhostOp;
    use crate::factory::catalog::PlaceableKind;

    let mut sim = FactorySim::new(42, 82, 33).map_err(|e| e.to_string())?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    let press_id = sim
        .catalog
        .machine_id("mechanical_press")
        .ok_or("missing mechanical_press")?;
    let asm_id = sim
        .catalog
        .machine_id("deployer_assembler")
        .ok_or("missing deployer_assembler")?;

    let mut press_first_seen: Option<u64> = None;
    let mut asm_first_seen: Option<u64> = None;
    let mut asm_initial_recipe: Option<String> = None;

    for tick in 1..=14_400u64 {
        sim.step_one_tick(&chat);
        let press_present = sim.world.machine_count(press_id) > 0
            || sim
                .world
                .ghosts
                .values()
                .any(|g| matches!(g, GhostOp::BuildMachine { kind, .. } if *kind == press_id));
        if press_present && press_first_seen.is_none() {
            press_first_seen = Some(tick);
        }
        let asm_ghost_recipe = sim.world.ghosts.values().find_map(|g| match g {
            GhostOp::BuildMachine { kind, recipe, .. } if *kind == asm_id => *recipe,
            _ => None,
        });
        let asm_built_recipe = sim
            .world
            .machines
            .values()
            .find(|m| m.kind == asm_id)
            .and_then(|m| m.recipe);
        if (asm_ghost_recipe.is_some() || asm_built_recipe.is_some()) && asm_first_seen.is_none() {
            asm_first_seen = Some(tick);
            asm_initial_recipe = asm_ghost_recipe
                .or(asm_built_recipe)
                .map(|rid| sim.catalog.recipe(rid).slug.clone());
        }
        if press_first_seen.is_some() && asm_first_seen.is_some() {
            break;
        }
    }

    let press_t = press_first_seen.ok_or("Mechanical Press never queued/built in Night 1")?;
    let asm_t = asm_first_seen.ok_or("Assembler never queued/built in Night 1")?;
    assert!(
        press_t < asm_t,
        "Mechanical Press (tick {press_t}) must be queued before Assembler (tick {asm_t})"
    );
    let slug = asm_initial_recipe.ok_or("Assembler had no initial recipe")?;
    assert_ne!(
        slug, "craft_belt_synthetic",
        "Assembler must not default to T2 craft_belt_synthetic on Day 1"
    );
    let rid = sim
        .catalog
        .recipes
        .iter()
        .find(|r| r.slug == slug)
        .ok_or("recipe missing")?;
    assert_eq!(
        rid.tier, 1,
        "Assembler initial Day-1 recipe '{slug}' must be Tier 1"
    );
    let out_item = sim.catalog.item(rid.outputs[0].0);
    assert!(
        !matches!(
            out_item.placeable,
            Some(PlaceableKind::Machine(_) | PlaceableKind::LivingProp(_))
        ),
        "Assembler initial recipe '{slug}' must be an intermediate, not a one-off building/prop"
    );
    Ok(())
}

/// Regression (class fix for all multi-recipe processors): an idle, powered
/// Assembler / Mechanical Press / Burner Smelter configured to another recipe
/// must be retargeted on demand when Isako needs a different item with the same
/// `craft_tag`, instead of sitting starved while she hand-crafts or stalls.
#[test]
fn idle_multi_recipe_processors_retarget_and_craft_requested_items() -> Result<(), String> {
    use crate::factory::world::KineticTile;

    let mut sim = FactorySim::new(7, 78, 34).map_err(|e| e.to_string())?;
    let cat = sim.catalog.clone();

    let windmill = cat.machine_id("windmill").ok_or("windmill")?;
    let asm_id = cat.machine_id("deployer_assembler").ok_or("assembler")?;
    let press_id = cat.machine_id("mechanical_press").ok_or("press")?;
    let smelter_id = cat.machine_id("burner_smelter").ok_or("smelter")?;
    let trade_id = cat.machine_id("trade_post").ok_or("trade_post")?;
    let crate_id = cat.machine_id("storage_crate").ok_or("storage_crate")?;

    let synth_belt = cat
        .recipes
        .iter()
        .find(|r| r.slug == "craft_belt_synthetic")
        .map(|r| r.id);
    let press_iron = cat
        .recipes
        .iter()
        .find(|r| r.slug == "press_iron_sheet")
        .map(|r| r.id);
    let smelt_iron = cat
        .recipes
        .iter()
        .find(|r| r.slug == "smelt_iron_raw")
        .map(|r| r.id);

    // Place Windmill + Assembler + Press connected by underfloor shafts, plus a fueled Smelter,
    // Trade Post, Storage Crate, and 1 belt so the Director emits zero unrelated build ghosts.
    let wind_pos = Pos::new(10, 4);
    let wind2_pos = Pos::new(16, 4);
    let asm_pos = Pos::new(10, 8);
    let press_pos = Pos::new(16, 8);
    let smelter_pos = Pos::new(22, 8);
    let trade_pos = Pos::new(30, 8);
    let crate_pos = Pos::new(36, 8);

    // Clear area so placement always succeeds cleanly.
    for y in 3..14 {
        for x in 9..42 {
            if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
                c.surface = SurfaceTile::Empty;
                c.kinetic = KineticTile::None;
            }
        }
    }
    let grant = |sim: &mut FactorySim, item: ItemId, qty: u32| {
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += u64::from(qty);
    };

    for &(mid, pos, rec) in &[
        (windmill, wind_pos, None),
        (windmill, wind2_pos, None),
        (asm_id, asm_pos, synth_belt),
        (press_id, press_pos, press_iron),
        (smelter_id, smelter_pos, smelt_iron),
        (trade_id, trade_pos, None),
        (crate_id, crate_pos, None),
    ] {
        grant(&mut sim, cat.machine(mid).item, 1);
        let uid = sim
            .world
            .place_machine_raw(&cat, mid, pos, rec, None)
            .ok_or_else(|| format!("failed to place {}", cat.machine(mid).slug))?;
        if mid == smelter_id {
            grant(&mut sim, cat.coal_item, 16);
            if let Some(m) = sim.world.machines.get_mut(&uid) {
                m.fuel_item = Some(cat.coal_item);
                m.fuel_qty = 16;
            }
        }
    }
    // One belt tile so Director doesn't queue Day-1 `Route Smelter -> Press Belt`.
    grant(&mut sim, cat.belt_t1_item, 1);
    if let Some(c) = sim.world.cell_mut(Pos::new(10, 12)) {
        c.surface = SurfaceTile::Belt {
            dir: crate::factory::catalog::Dir::East,
            tier: 1,
            backing_item: cat.belt_t1_item,
            item: None,
        };
    }
    // Connect Windmill south kinetic port (12, 6) to Assembler north (12, 8) and Press north (18, 8).
    let shaft_cells = [
        (12, 7, true, true),
        (13, 7, true, false),
        (14, 7, true, false),
        (15, 7, true, false),
        (16, 7, true, false),
        (17, 7, true, false),
        (18, 7, true, true),
    ];
    for (x, y, horiz, vert) in shaft_cells {
        grant(&mut sim, cat.shaft_item, 1);
        if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
            c.kinetic = KineticTile::Shaft {
                horiz,
                vert,
                backing_item: cat.shaft_item,
            };
        }
    }
    sim.world.recompute_kinetics(&cat);

    // Stock alcove workbench with raw inputs ONLY (zero copper_ingot!) so Isako MUST
    // retarget: Assembler -> assemble_cogwheel, Smelter -> smelt_copper_raw, Press -> press_copper_sheet.
    let plank = cat.item_id("wood_plank").ok_or("wood_plank")?;
    let alloy = cat.item_id("andesite_alloy").ok_or("andesite_alloy")?;
    let copper_ore = cat.item_id("copper_ore").ok_or("copper_ore")?;
    let copper_sheet = cat.item_id("copper_sheet").ok_or("copper_sheet")?;
    let cogwheel = cat.item_id("cogwheel").ok_or("cogwheel")?;

    let wb_uid = sim.world.alcove_storage(&cat).ok_or("missing workbench")?.0;
    for &(it, q) in &[(plank, 8), (alloy, 8), (copper_ore, 24)] {
        grant(&mut sim, it, q);
        if let Some(wb) = sim.world.machines.get_mut(&wb_uid) {
            *wb.inputs.entry(it).or_insert(0) += q;
        }
    }

    let mut required = std::collections::BTreeMap::new();
    required.insert(cogwheel, 2);
    required.insert(copper_sheet, 2);
    sim.world.macro_project = Some(crate::factory::world::ProjectEscrow {
        milestone: cat.milestones[0].id,
        required,
        delivered: std::collections::BTreeMap::new(),
        site_pos: sim.world.workbench_pos(&cat),
    });

    let asm_uid = sim
        .world
        .machines
        .values()
        .find(|m| m.kind == asm_id)
        .ok_or("asm")?
        .uid;
    let press_uid = sim
        .world
        .machines
        .values()
        .find(|m| m.kind == press_id)
        .ok_or("press")?
        .uid;
    let smelter_uid = sim
        .world
        .machines
        .values()
        .find(|m| m.kind == smelter_id)
        .ok_or("smelter")?
        .uid;

    let mut asm_crafted_cog = false;
    let mut press_crafted_cu_sheet = false;
    let mut smelter_crafted_cu_ingot = false;

    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..4_800 {
        sim.step_one_tick(&chat);
        if let Some(m) = sim.world.machines.get(&asm_uid)
            && let Some(ac) = &m.active_craft
            && cat.recipe(ac.recipe).slug == "assemble_cogwheel"
        {
            asm_crafted_cog = true;
        }
        if let Some(m) = sim.world.machines.get(&press_uid)
            && let Some(ac) = &m.active_craft
            && cat.recipe(ac.recipe).slug == "press_copper_sheet"
        {
            press_crafted_cu_sheet = true;
        }
        if let Some(m) = sim.world.machines.get(&smelter_uid)
            && let Some(ac) = &m.active_craft
            && cat.recipe(ac.recipe).slug == "smelt_copper_raw"
        {
            smelter_crafted_cu_ingot = true;
        }
        if asm_crafted_cog && press_crafted_cu_sheet && smelter_crafted_cu_ingot {
            break;
        }
    }

    sim.assert_conservation().map_err(|e| e.to_string())?;
    let press_m = sim.world.machines.get(&press_uid);
    let smelter_m = sim.world.machines.get(&smelter_uid);
    let asm_m = sim.world.machines.get(&asm_uid);
    assert!(
        asm_crafted_cog,
        "idle Assembler (initially craft_belt_synthetic) must retarget to assemble_cogwheel (press_cu={press_crafted_cu_sheet}, smelter_cu={smelter_crafted_cu_ingot}, goal={:?}, doing={:?}, ghosts={}, asm={:?}, isako={:?}, alcove={:?})",
        sim.brain.active_goal_label,
        sim.brain.whims.doing,
        sim.world.total_ghosts(),
        asm_m.map(|m| (m.recipe.map(|r| &cat.recipe(r).slug), &m.inputs, &m.outputs)),
        (&sim.brain.workers[0].inventory, &sim.brain.workers[0].stack),
        sim.world.machines.get(&wb_uid).map(|m| &m.inputs),
    );
    assert!(
        press_crafted_cu_sheet,
        "idle Mechanical Press (initially press_iron_sheet) must retarget to press_copper_sheet (smelter_cu={smelter_crafted_cu_ingot}, goal={:?}, doing={:?}, ghosts={}, press={:?}, smelter={:?}, asm={:?}, nets={:?})",
        sim.brain.active_goal_label,
        sim.brain.whims.doing,
        sim.world.ghosts.len(),
        press_m.map(|m| (
            m.recipe.map(|r| &cat.recipe(r).slug),
            &m.inputs,
            &m.outputs,
            m.disabled,
            m.network_id
        )),
        smelter_m.map(|m| (
            m.recipe.map(|r| &cat.recipe(r).slug),
            &m.inputs,
            &m.outputs,
            m.fuel_qty
        )),
        asm_m.map(|m| (m.recipe.map(|r| &cat.recipe(r).slug), &m.inputs, &m.outputs)),
        sim.world.networks,
    );
    assert!(
        smelter_crafted_cu_ingot,
        "idle Burner Smelter (initially smelt_iron_raw) must retarget to smelt_copper_raw"
    );
    Ok(())
}

/// Regression: if an Assembler was retargeted to a one-off building recipe
/// (like `craft_storage_crate`), `Chore::Tend` must NOT speculatively feed it
/// to mass-produce unwanted extra buildings when no ghost asks for them.
#[test]
fn tend_chore_does_not_speculatively_mass_produce_one_off_machines() -> Result<(), String> {
    use crate::factory::world::KineticTile;

    let mut sim = FactorySim::new(13, 78, 34).map_err(|e| e.to_string())?;
    let cat = sim.catalog.clone();
    let windmill = cat.machine_id("windmill").ok_or("windmill")?;
    let asm_id = cat.machine_id("deployer_assembler").ok_or("assembler")?;
    let crate_id = cat.machine_id("storage_crate").ok_or("storage_crate")?;
    let crate_recipe = cat
        .recipes
        .iter()
        .find(|r| r.slug == "craft_storage_crate")
        .map(|r| r.id)
        .ok_or("craft_storage_crate")?;
    let crate_item = cat.item_id("storage_crate").ok_or("storage_crate")?;
    let plank = cat.item_id("wood_plank").ok_or("wood_plank")?;
    let alloy = cat.item_id("andesite_alloy").ok_or("andesite_alloy")?;

    for y in 3..13 {
        for x in 9..24 {
            if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
                c.surface = SurfaceTile::Empty;
                c.kinetic = KineticTile::None;
            }
        }
    }
    let grant = |sim: &mut FactorySim, item: ItemId, qty: u32| {
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += u64::from(qty);
    };
    grant(&mut sim, cat.machine(windmill).item, 1);
    sim.world
        .place_machine_raw(&cat, windmill, Pos::new(10, 4), None, None)
        .ok_or("place windmill")?;
    grant(&mut sim, cat.machine(asm_id).item, 1);
    sim.world
        .place_machine_raw(&cat, asm_id, Pos::new(10, 8), Some(crate_recipe), None)
        .ok_or("place asm")?;
    // Already have a Storage Crate so the Director does NOT queue a `storage_crate` ghost.
    grant(&mut sim, cat.machine(crate_id).item, 1);
    sim.world
        .place_machine_raw(&cat, crate_id, Pos::new(18, 8), None, None)
        .ok_or("place crate")?;
    grant(&mut sim, cat.shaft_item, 1);
    if let Some(c) = sim.world.cell_mut(Pos::new(12, 7)) {
        c.kinetic = KineticTile::Shaft {
            horiz: false,
            vert: true,
            backing_item: cat.shaft_item,
        };
    }
    sim.world.recompute_kinetics(&cat);

    // Stock plenty of planks & alloy in the alcove; no ghost wants a storage_crate.
    let wb_uid = sim.world.alcove_storage(&cat).ok_or("wb")?.0;
    grant(&mut sim, plank, 24);
    grant(&mut sim, alloy, 12);
    if let Some(wb) = sim.world.machines.get_mut(&wb_uid) {
        *wb.inputs.entry(plank).or_insert(0) += 24;
        *wb.inputs.entry(alloy).or_insert(0) += 12;
    }

    // Clear all ghosts and suppress director auto-blueprints by calling Chore::Tend directly.
    sim.world.ghosts.clear();
    sim.world.kinetic_ghosts.clear();
    let crates_before = sim
        .world
        .ledger
        .recipe_out
        .get(&crate_item)
        .copied()
        .unwrap_or(0);
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..400 {
        // Keep ghosts clear so Isako spends time on Tend/idle chores rather than building.
        sim.world.ghosts.clear();
        sim.world.kinetic_ghosts.clear();
        sim.step_one_tick(&chat);
    }
    let crates_after = sim
        .world
        .ledger
        .recipe_out
        .get(&crate_item)
        .copied()
        .unwrap_or(0);
    assert_eq!(
        crates_after, crates_before,
        "Chore::Tend must not speculatively craft extra storage_crates in an idle Assembler"
    );
    Ok(())
}

/// Regression (from Baughn's 2026-12-26 trace): `andesite_alloy`, `cured_belt_strip`,
/// and `wood_plank` must have slow Assembler fallback recipes so Isako repurposes an
/// idle Assembler on the floor instead of walking across the map to hand-craft them,
/// while dedicated machines (Sawmill, Bulk Washer, Heated Mixer) beat the slow
/// Assembler fallback once built.
#[test]
fn assembler_crafts_missing_tier_ingredients_slowly_and_dedicated_machine_beats_it()
-> Result<(), String> {
    use crate::factory::world::KineticTile;

    let mut sim = FactorySim::new(29, 82, 33).map_err(|e| e.to_string())?;
    let cat = sim.catalog.clone();
    let windmill = cat.machine_id("windmill").ok_or("windmill")?;
    let asm_id = cat.machine_id("deployer_assembler").ok_or("assembler")?;
    let press_id = cat.machine_id("mechanical_press").ok_or("press")?;
    let smelter_id = cat.machine_id("burner_smelter").ok_or("smelter")?;
    let trade_id = cat.machine_id("trade_post").ok_or("trade_post")?;
    let crate_id = cat.machine_id("storage_crate").ok_or("storage_crate")?;
    let cog_rec = cat
        .recipes
        .iter()
        .find(|r| r.slug == "assemble_cogwheel")
        .map(|r| r.id)
        .ok_or("assemble_cogwheel")?;
    let press_iron = cat
        .recipes
        .iter()
        .find(|r| r.slug == "press_iron_sheet")
        .map(|r| r.id);
    let smelt_iron = cat
        .recipes
        .iter()
        .find(|r| r.slug == "smelt_iron_raw")
        .map(|r| r.id);

    for y in 3..14 {
        for x in 9..36 {
            if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
                c.surface = SurfaceTile::Empty;
                c.kinetic = KineticTile::None;
            }
        }
    }
    let grant = |sim: &mut FactorySim, item: ItemId, qty: u32| {
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += u64::from(qty);
    };
    for &(mid, pos, rec) in &[
        (windmill, Pos::new(10, 4), None),
        (windmill, Pos::new(16, 4), None),
        (asm_id, Pos::new(10, 8), Some(cog_rec)),
        (press_id, Pos::new(16, 8), press_iron),
        (smelter_id, Pos::new(22, 8), smelt_iron),
        (crate_id, Pos::new(28, 8), None),
        (trade_id, Pos::new(77, 11), None),
    ] {
        grant(&mut sim, cat.machine(mid).item, 1);
        let uid = sim
            .world
            .place_machine_raw(&cat, mid, pos, rec, None)
            .ok_or_else(|| format!("place {}", cat.machine(mid).slug))?;
        if mid == smelter_id {
            grant(&mut sim, cat.coal_item, 16);
            if let Some(m) = sim.world.machines.get_mut(&uid) {
                m.fuel_item = Some(cat.coal_item);
                m.fuel_qty = 16;
            }
        }
    }
    grant(&mut sim, cat.belt_t1_item, 1);
    if let Some(c) = sim.world.cell_mut(Pos::new(10, 12)) {
        c.surface = SurfaceTile::Belt {
            dir: crate::factory::catalog::Dir::East,
            tier: 1,
            backing_item: cat.belt_t1_item,
            item: None,
        };
    }
    for (x, y, horiz, vert) in [
        (12, 7, true, true),
        (13, 7, true, false),
        (14, 7, true, false),
        (15, 7, true, false),
        (16, 7, true, false),
        (17, 7, true, false),
        (18, 7, true, true),
    ] {
        grant(&mut sim, cat.shaft_item, 1);
        if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
            c.kinetic = KineticTile::Shaft {
                horiz,
                vert,
                backing_item: cat.shaft_item,
            };
        }
    }
    sim.world.recompute_kinetics(&cat);

    // Put stone + iron_ingot right inside the nearby floor Storage Crate.
    let stone = cat.stone_item;
    let ingot = cat.item_id("iron_ingot").ok_or("iron_ingot")?;
    let alloy = cat.item_id("andesite_alloy").ok_or("andesite_alloy")?;
    let crate_uid = sim
        .world
        .machines
        .values()
        .find(|m| m.kind == crate_id)
        .ok_or("crate")?
        .uid;
    grant(&mut sim, stone, 24);
    grant(&mut sim, ingot, 12);
    if let Some(c) = sim.world.machines.get_mut(&crate_uid) {
        *c.inputs.entry(stone).or_insert(0) += 24;
        *c.inputs.entry(ingot).or_insert(0) += 12;
    }

    // Mark Night-1 living basics & floorboards already done (mirroring a settled T1
    // workshop like Baughn's) so Isako goes straight to `Project(andesite_alloy)`!
    for slug in [
        "crate_planning_table",
        "bedroll_pallet",
        "coal_oil_lamp",
        "corner_provision_stack",
        "plank_bookshelf",
    ] {
        if let Some(pid) = cat.prop_id(slug) {
            let item = cat.prop(pid).item;
            grant(&mut sim, item, 1);
            let _ = sim.world.install_living_prop(&cat, pid, None);
        }
    }
    while let Some(tile) = sim.world.next_unplanked_living_tile() {
        grant(&mut sim, cat.wood_plank_item, 1);
        sim.world.living_planks.insert(tile, cat.wood_plank_item);
    }

    let mut required = std::collections::BTreeMap::new();
    required.insert(alloy, 12);
    sim.world.macro_project = Some(crate::factory::world::ProjectEscrow {
        milestone: cat.milestones[0].id,
        required,
        delivered: std::collections::BTreeMap::new(),
        site_pos: sim.world.workbench_pos(&cat),
    });

    let asm_uid = sim
        .world
        .machines
        .values()
        .find(|m| m.kind == asm_id)
        .ok_or("asm")?
        .uid;

    let mut asm_crafted_alloy = 0u32;
    let mut hand_crafted_alloy = 0u32;
    let mut prev_asm_active = false;
    let mut prev_hand_active = false;
    let mut took_break_while_running = false;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..4_800 {
        sim.step_one_tick(&chat);
        let asm_now = sim.world.machines.get(&asm_uid).is_some_and(|m| {
            m.active_craft.as_ref().is_some_and(|ac| {
                cat.recipe(ac.recipe)
                    .outputs
                    .iter()
                    .any(|&(o, _)| o == alloy)
            })
        });
        if asm_now && !prev_asm_active {
            asm_crafted_alloy += 1;
        }
        if asm_now && sim.brain.whims.doing.is_some_and(|c| c.is_leisure()) {
            took_break_while_running = true;
        }
        prev_asm_active = asm_now;

        let hand_now = sim.brain.workers[0]
            .active_craft
            .as_ref()
            .is_some_and(|ac| {
                cat.recipe(ac.recipe)
                    .outputs
                    .iter()
                    .any(|&(o, _)| o == alloy)
            });
        if hand_now && !prev_hand_active {
            hand_crafted_alloy += 1;
        }
        prev_hand_active = hand_now;
    }

    sim.assert_conservation().map_err(|e| e.to_string())?;
    assert!(
        asm_crafted_alloy >= 2,
        "Assembler must be repurposed to craft andesite_alloy (asm={asm_crafted_alloy}, hand={hand_crafted_alloy}, doing={:?}, goal={:?}, ghosts={}, isako={:?}, asm={:?})",
        sim.brain.whims.doing,
        sim.brain.active_goal_label,
        sim.world.total_ghosts(),
        (&sim.brain.workers[0].inventory, &sim.brain.workers[0].stack),
        sim.world.machines.get(&asm_uid).map(|m| (
            m.recipe.map(|r| &cat.recipe(r).slug),
            &m.inputs,
            &m.outputs,
            m.disabled,
            m.network_id
        )),
    );
    assert_eq!(
        hand_crafted_alloy, 0,
        "Isako must not walk home to hand-craft andesite_alloy while an Assembler is available"
    );
    let _ = took_break_while_running;

    // Now verify that when a dedicated faster `heated_mixer` (6t) is placed & powered,
    // `alloy_hand_or_mix` (6t) beats the slow `assemble_andesite_alloy` (16t)!
    let mixer_id = cat.machine_id("heated_mixer").ok_or("heated_mixer")?;
    let mixer_pos = Pos::new(22, 12);
    for y in 11..16 {
        for x in 18..28 {
            if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
                c.surface = SurfaceTile::Empty;
                c.kinetic = KineticTile::None;
            }
        }
    }
    grant(&mut sim, cat.machine(mixer_id).item, 1);
    let mixer_uid = sim
        .world
        .place_machine_raw(&cat, mixer_id, mixer_pos, None, None)
        .ok_or("place heated_mixer")?;
    grant(&mut sim, cat.coal_item, 16);
    if let Some(m) = sim.world.machines.get_mut(&mixer_uid) {
        m.fuel_item = Some(cat.coal_item);
        m.fuel_qty = 16;
    }
    // Power mixer from existing shaft network at (18, 7) -> (24, 12) north port.
    for (x, y, horiz, vert) in [
        (19, 7, true, false),
        (20, 7, true, false),
        (21, 7, true, false),
        (22, 7, true, false),
        (23, 7, true, false),
        (24, 7, true, true),
        (24, 8, false, true),
        (24, 9, false, true),
        (24, 10, false, true),
        (24, 11, false, true),
    ] {
        grant(&mut sim, cat.shaft_item, 1);
        if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
            c.kinetic = KineticTile::Shaft {
                horiz,
                vert,
                backing_item: cat.shaft_item,
            };
        }
    }
    sim.world.recompute_kinetics(&cat);
    // Restock crate + set a fresh escrow requiring only `andesite_alloy` (preserving
    // conservation of any prior delivered escrow items!) so Isako goes straight to alloy.
    if let Some(prev) = sim.world.macro_project.take() {
        for (id, qty) in prev.delivered {
            *sim.world.ledger.recipe_in.entry(id).or_insert(0) += u64::from(qty);
        }
    }
    sim.world.ghosts.clear();
    sim.world.kinetic_ghosts.clear();
    grant(&mut sim, stone, 16);
    grant(&mut sim, ingot, 8);
    if let Some(c) = sim.world.machines.get_mut(&crate_uid) {
        *c.inputs.entry(stone).or_insert(0) += 16;
        *c.inputs.entry(ingot).or_insert(0) += 8;
    }
    let mut req2 = std::collections::BTreeMap::new();
    req2.insert(alloy, 12);
    sim.world.macro_project = Some(crate::factory::world::ProjectEscrow {
        milestone: cat.milestones[0].id,
        required: req2,
        delivered: std::collections::BTreeMap::new(),
        site_pos: sim.world.workbench_pos(&cat),
    });
    let mut mixer_crafted_alloy = false;
    for _ in 0..800 {
        sim.step_one_tick(&chat);
        if sim.world.machines.get(&mixer_uid).is_some_and(|m| {
            m.active_craft
                .as_ref()
                .is_some_and(|ac| cat.recipe(ac.recipe).slug == "alloy_hand_or_mix")
        }) {
            mixer_crafted_alloy = true;
            break;
        }
    }
    sim.assert_conservation().map_err(|e| e.to_string())?;
    assert!(
        mixer_crafted_alloy,
        "Dedicated Heated Mixer (6t) must be chosen over slow Assembler fallback (16t) once built (doing={:?}, goal={:?}, ghosts={}, mixer={:?}, asm={:?}, nets={:?})",
        sim.brain.whims.doing,
        sim.brain.active_goal_label,
        sim.world.total_ghosts(),
        sim.world.machines.get(&mixer_uid),
        sim.world.machines.get(&asm_uid),
        sim.world.networks,
    );
    Ok(())
}

/// Regression: final craft of a hand-craftable machine (like a `storage_crate` or
/// `sawmill`) stays handmade at the alcove workbench instead of retargeting the
/// Assembler away from ingredient production.
#[test]
fn handcraftable_one_off_machine_is_crafted_at_workbench_not_assembler() -> Result<(), String> {
    use crate::factory::world::{GhostOp, KineticTile};

    let mut sim = FactorySim::new(31, 78, 34).map_err(|e| e.to_string())?;
    let cat = sim.catalog.clone();
    let windmill = cat.machine_id("windmill").ok_or("windmill")?;
    let asm_id = cat.machine_id("deployer_assembler").ok_or("assembler")?;
    let crate_id = cat.machine_id("storage_crate").ok_or("storage_crate")?;
    let cog_rec = cat
        .recipes
        .iter()
        .find(|r| r.slug == "assemble_cogwheel")
        .map(|r| r.id)
        .ok_or("assemble_cogwheel")?;

    for y in 3..14 {
        for x in 9..28 {
            if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
                c.surface = SurfaceTile::Empty;
                c.kinetic = KineticTile::None;
            }
        }
    }
    let grant = |sim: &mut FactorySim, item: ItemId, qty: u32| {
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += u64::from(qty);
    };
    grant(&mut sim, cat.machine(windmill).item, 1);
    sim.world
        .place_machine_raw(&cat, windmill, Pos::new(10, 4), None, None)
        .ok_or("windmill")?;
    grant(&mut sim, cat.machine(asm_id).item, 1);
    let asm_uid = sim
        .world
        .place_machine_raw(&cat, asm_id, Pos::new(10, 8), Some(cog_rec), None)
        .ok_or("asm")?;
    grant(&mut sim, cat.shaft_item, 1);
    if let Some(c) = sim.world.cell_mut(Pos::new(12, 7)) {
        c.kinetic = KineticTile::Shaft {
            horiz: false,
            vert: true,
            backing_item: cat.shaft_item,
        };
    }
    sim.world.recompute_kinetics(&cat);

    // Stock exact ingredients for a storage_crate in the alcove + queue one ghost.
    let plank = cat.wood_plank_item;
    let alloy = cat.item_id("andesite_alloy").ok_or("andesite_alloy")?;
    let wb_uid = sim.world.alcove_storage(&cat).ok_or("wb")?.0;
    grant(&mut sim, plank, 8);
    grant(&mut sim, alloy, 4);
    if let Some(wb) = sim.world.machines.get_mut(&wb_uid) {
        *wb.inputs.entry(plank).or_insert(0) += 8;
        *wb.inputs.entry(alloy).or_insert(0) += 4;
    }

    let ghost_pos = Pos::new(18, 8);
    sim.world.ghosts.clear();
    sim.world.kinetic_ghosts.clear();
    sim.world.ghosts.insert(
        ghost_pos,
        GhostOp::BuildMachine {
            kind: crate_id,
            recipe: None,
            target_ore: None,
        },
    );
    sim.world.record_ghost_pos(ghost_pos);

    let mut hand_crafted_crate = false;
    let mut asm_retargeted_to_crate = false;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..400 {
        sim.step_one_tick(&chat);
        if sim.brain.workers[0]
            .active_craft
            .as_ref()
            .is_some_and(|ac| cat.recipe(ac.recipe).slug == "craft_storage_crate")
        {
            hand_crafted_crate = true;
        }
        if sim.world.machines.get(&asm_uid).is_some_and(|m| {
            m.recipe
                .is_some_and(|r| cat.recipe(r).slug == "craft_storage_crate")
        }) {
            asm_retargeted_to_crate = true;
        }
        if sim.world.machine_count(crate_id) > 0 {
            break;
        }
    }

    sim.assert_conservation().map_err(|e| e.to_string())?;
    assert!(
        hand_crafted_crate,
        "Isako should hand-craft one-off storage_crate at her workbench"
    );
    assert!(
        !asm_retargeted_to_crate,
        "Assembler must not be retargeted to craft a hand-craftable one-off machine"
    );
    Ok(())
}

/// Regression (from Baughn's 2026-12-26 trace): a powered Sawmill holding
/// passively harvested `wood_log` + `tree_seed` in its outputs must convert
/// its own logs into `wood_plank` instead of permanently deadlocking with
/// `starved_ticks` climbing while Isako hand-crafts planks across the map.
#[test]
fn sawmill_saws_harvested_logs_without_self_blocking() -> Result<(), String> {
    use crate::factory::world::KineticTile;

    let mut sim = FactorySim::new(37, 78, 34).map_err(|e| e.to_string())?;
    let cat = sim.catalog.clone();
    let windmill = cat.machine_id("windmill").ok_or("windmill")?;
    let saw_id = cat.machine_id("sawmill").ok_or("sawmill")?;
    let saw_rec = cat
        .recipes
        .iter()
        .find(|r| r.slug == "saw_wood_planks")
        .map(|r| r.id)
        .ok_or("saw_wood_planks")?;

    for y in 3..13 {
        for x in 9..20 {
            if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
                c.surface = SurfaceTile::Empty;
                c.kinetic = KineticTile::None;
            }
        }
    }
    let grant = |sim: &mut FactorySim, item: ItemId, qty: u32| {
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += u64::from(qty);
    };
    grant(&mut sim, cat.machine(windmill).item, 1);
    sim.world
        .place_machine_raw(&cat, windmill, Pos::new(10, 4), None, None)
        .ok_or("windmill")?;
    grant(&mut sim, cat.machine(saw_id).item, 1);
    let saw_uid = sim
        .world
        .place_machine_raw(&cat, saw_id, Pos::new(10, 8), Some(saw_rec), None)
        .ok_or("sawmill")?;
    grant(&mut sim, cat.shaft_item, 1);
    if let Some(c) = sim.world.cell_mut(Pos::new(12, 7)) {
        c.kinetic = KineticTile::Shaft {
            horiz: false,
            vert: true,
            backing_item: cat.shaft_item,
        };
    }
    sim.world.recompute_kinetics(&cat);

    // Mirror Baughn's live M#09 state: 5 tree_seed + 20 wood_log sitting in outputs!
    grant(&mut sim, cat.tree_seed_item, 5);
    grant(&mut sim, cat.wood_log_item, 20);
    if let Some(m) = sim.world.machines.get_mut(&saw_uid) {
        m.outputs.insert(cat.tree_seed_item, 5);
        m.outputs.insert(cat.wood_log_item, 20);
    }

    for _ in 0..80 {
        sim.world.step_machines_and_belts(&cat);
    }

    sim.assert_conservation().map_err(|e| e.to_string())?;
    let planks = sim
        .world
        .machines
        .get(&saw_uid)
        .and_then(|m| m.outputs.get(&cat.wood_plank_item).copied())
        .unwrap_or(0);
    assert!(
        planks >= 4,
        "Sawmill must saw its own harvested wood_logs into wood_planks (got {planks}, m={:?})",
        sim.world.machines.get(&saw_uid)
    );
    Ok(())
}

/// Regression: when the Assembler is placed and the only existing Storage Crate is
/// far away in EastDock (as in Baughn's wide-terminal save), the Director must plan
/// a workshop floor Storage Crate close to the Assembler so Isako has a box nearby.
#[test]
fn director_places_floor_storage_crate_near_assembler() -> Result<(), String> {
    use crate::factory::world::{GhostOp, KineticTile};

    let mut sim = FactorySim::new(41, 82, 33).map_err(|e| e.to_string())?;
    let cat = sim.catalog.clone();
    let windmill = cat.machine_id("windmill").ok_or("windmill")?;
    let asm_id = cat.machine_id("deployer_assembler").ok_or("assembler")?;
    let press_id = cat.machine_id("mechanical_press").ok_or("press")?;
    let smelter_id = cat.machine_id("burner_smelter").ok_or("smelter")?;
    let trade_id = cat.machine_id("trade_post").ok_or("trade_post")?;
    let crate_id = cat.machine_id("storage_crate").ok_or("storage_crate")?;
    let cog_rec = cat
        .recipes
        .iter()
        .find(|r| r.slug == "assemble_cogwheel")
        .map(|r| r.id);
    let press_iron = cat
        .recipes
        .iter()
        .find(|r| r.slug == "press_iron_sheet")
        .map(|r| r.id);
    let smelt_iron = cat
        .recipes
        .iter()
        .find(|r| r.slug == "smelt_iron_raw")
        .map(|r| r.id);

    for y in 1..15 {
        for x in 5..30 {
            if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
                c.surface = SurfaceTile::Empty;
                c.kinetic = KineticTile::None;
            }
        }
    }
    let grant = |sim: &mut FactorySim, item: ItemId, qty: u32| {
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += u64::from(qty);
    };
    let asm_pos = Pos::new(16, 6);
    for &(mid, pos, rec) in &[
        (windmill, Pos::new(5, 1), None),
        (windmill, Pos::new(12, 1), None),
        (smelter_id, Pos::new(7, 6), smelt_iron),
        (asm_id, asm_pos, cog_rec),
        (press_id, Pos::new(7, 11), press_iron),
        (trade_id, Pos::new(77, 11), None),
        (crate_id, Pos::new(71, 9), None),
    ] {
        grant(&mut sim, cat.machine(mid).item, 1);
        sim.world
            .place_machine_raw(&cat, mid, pos, rec, None)
            .ok_or_else(|| format!("place {}", cat.machine(mid).slug))?;
    }
    grant(&mut sim, cat.belt_t1_item, 1);
    if let Some(c) = sim.world.cell_mut(Pos::new(12, 8)) {
        c.surface = SurfaceTile::Belt {
            dir: crate::factory::catalog::Dir::South,
            tier: 1,
            backing_item: cat.belt_t1_item,
            item: None,
        };
    }
    // Connect Windmills (5,1 -> south port 7,3; 12,1 -> south port 14,3) to
    // Assembler (16,6 -> north port 18,6) and Press (7,11 -> north port 9,11).
    let shafts = [
        (7, 4, false, true),
        (7, 5, true, true),
        (8, 5, true, false),
        (9, 5, true, true),
        (9, 6, false, true),
        (9, 7, false, true),
        (9, 8, false, true),
        (9, 9, false, true),
        (9, 10, false, true),
        (10, 5, true, false),
        (11, 5, true, false),
        (12, 5, true, false),
        (13, 5, true, false),
        (14, 4, false, true),
        (14, 5, true, true),
        (15, 5, true, false),
        (16, 5, true, false),
        (17, 5, true, false),
        (18, 5, true, true),
    ];
    for (x, y, horiz, vert) in shafts {
        grant(&mut sim, cat.shaft_item, 1);
        if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
            c.kinetic = KineticTile::Shaft {
                horiz,
                vert,
                backing_item: cat.shaft_item,
            };
        }
    }
    sim.world.recompute_kinetics(&cat);

    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..80 {
        sim.step_one_tick(&chat);
        if sim
            .world
            .ghosts
            .values()
            .any(|g| matches!(g, GhostOp::BuildMachine { kind, .. } if *kind == crate_id))
        {
            break;
        }
    }

    let crate_ghost_pos = sim.world.ghosts.iter().find_map(|(&p, g)| match g {
        GhostOp::BuildMachine { kind, .. } if *kind == crate_id => Some(p),
        _ => None,
    });
    let pos = crate_ghost_pos.ok_or("Director must queue a nearby floor storage_crate ghost")?;
    let dist = pos.manhattan(asm_pos);
    assert!(
        dist <= 24,
        "floor storage_crate ghost at {pos:?} should be near Assembler {asm_pos:?} (dist={dist})"
    );
    Ok(())
}

/// Regression: once Isako repurposes and feeds the Assembler a batch for an active
/// project part, she releases the chore to go laze (swim/fish/daydream) while the
/// Assembler runs and Mojos haul finished goods to the nearby floor Storage Crate.
#[test]
fn isako_feeds_assembler_and_laxes_while_mojos_haul_to_nearby_crate() -> Result<(), String> {
    use crate::factory::world::KineticTile;

    let mut sim = FactorySim::new(43, 82, 33).map_err(|e| e.to_string())?;
    let cat = sim.catalog.clone();
    let windmill = cat.machine_id("windmill").ok_or("windmill")?;
    let asm_id = cat.machine_id("deployer_assembler").ok_or("assembler")?;
    let press_id = cat.machine_id("mechanical_press").ok_or("press")?;
    let smelter_id = cat.machine_id("burner_smelter").ok_or("smelter")?;
    let trade_id = cat.machine_id("trade_post").ok_or("trade_post")?;
    let crate_id = cat.machine_id("storage_crate").ok_or("storage_crate")?;
    let cog_rec = cat
        .recipes
        .iter()
        .find(|r| r.slug == "assemble_cogwheel")
        .map(|r| r.id);
    let press_iron = cat
        .recipes
        .iter()
        .find(|r| r.slug == "press_iron_sheet")
        .map(|r| r.id);
    let smelt_iron = cat
        .recipes
        .iter()
        .find(|r| r.slug == "smelt_iron_raw")
        .map(|r| r.id);

    for y in 3..14 {
        for x in 9..34 {
            if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
                c.surface = SurfaceTile::Empty;
                c.kinetic = KineticTile::None;
            }
        }
    }
    let grant = |sim: &mut FactorySim, item: ItemId, qty: u32| {
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += u64::from(qty);
    };
    for &(mid, pos, rec) in &[
        (windmill, Pos::new(10, 4), None),
        (windmill, Pos::new(16, 4), None),
        (asm_id, Pos::new(10, 8), cog_rec),
        (press_id, Pos::new(16, 8), press_iron),
        (smelter_id, Pos::new(22, 8), smelt_iron),
        (crate_id, Pos::new(28, 8), None),
        (trade_id, Pos::new(77, 11), None),
    ] {
        grant(&mut sim, cat.machine(mid).item, 1);
        let uid = sim
            .world
            .place_machine_raw(&cat, mid, pos, rec, None)
            .ok_or("place")?;
        if mid == smelter_id {
            grant(&mut sim, cat.coal_item, 16);
            if let Some(m) = sim.world.machines.get_mut(&uid) {
                m.fuel_item = Some(cat.coal_item);
                m.fuel_qty = 16;
            }
        }
    }
    grant(&mut sim, cat.belt_t1_item, 1);
    if let Some(c) = sim.world.cell_mut(Pos::new(10, 12)) {
        c.surface = SurfaceTile::Belt {
            dir: crate::factory::catalog::Dir::East,
            tier: 1,
            backing_item: cat.belt_t1_item,
            item: None,
        };
    }
    for (x, y, horiz, vert) in [
        (12, 7, true, true),
        (13, 7, true, false),
        (14, 7, true, false),
        (15, 7, true, false),
        (16, 7, true, false),
        (17, 7, true, false),
        (18, 7, true, true),
    ] {
        grant(&mut sim, cat.shaft_item, 1);
        if let Some(c) = sim.world.cell_mut(Pos::new(x, y)) {
            c.kinetic = KineticTile::Shaft {
                horiz,
                vert,
                backing_item: cat.shaft_item,
            };
        }
    }
    sim.world.recompute_kinetics(&cat);

    // Settled Night-1 living space so she focuses on the project + leisure.
    for slug in [
        "crate_planning_table",
        "bedroll_pallet",
        "coal_oil_lamp",
        "corner_provision_stack",
        "plank_bookshelf",
    ] {
        if let Some(pid) = cat.prop_id(slug) {
            grant(&mut sim, cat.prop(pid).item, 1);
            let _ = sim.world.install_living_prop(&cat, pid, None);
        }
    }
    while let Some(tile) = sim.world.next_unplanked_living_tile() {
        grant(&mut sim, cat.wood_plank_item, 1);
        sim.world.living_planks.insert(tile, cat.wood_plank_item);
    }

    let stone = cat.stone_item;
    let ingot = cat.item_id("iron_ingot").ok_or("iron_ingot")?;
    let alloy = cat.item_id("andesite_alloy").ok_or("andesite_alloy")?;
    let crate_uid = sim
        .world
        .machines
        .values()
        .find(|m| m.kind == crate_id)
        .ok_or("crate")?
        .uid;
    let asm_uid = sim
        .world
        .machines
        .values()
        .find(|m| m.kind == asm_id)
        .ok_or("asm")?
        .uid;
    // Pre-fill reserve (8 alloys) in the nearby crate plus plenty of stone & iron_ingot
    // so every newly assembled alloy sweeps straight into ProjectEscrow.
    grant(&mut sim, alloy, 8);
    grant(&mut sim, stone, 40);
    grant(&mut sim, ingot, 20);
    if let Some(c) = sim.world.machines.get_mut(&crate_uid) {
        *c.inputs.entry(alloy).or_insert(0) += 8;
        *c.inputs.entry(stone).or_insert(0) += 40;
        *c.inputs.entry(ingot).or_insert(0) += 20;
    }

    let mut required = std::collections::BTreeMap::new();
    required.insert(alloy, 24);
    sim.world.macro_project = Some(crate::factory::world::ProjectEscrow {
        milestone: cat.milestones[0].id,
        required,
        delivered: std::collections::BTreeMap::new(),
        site_pos: sim.world.workbench_pos(&cat),
    });

    let mut asm_alloy_crafts = 0u32;
    let mut prev_asm_active = false;
    let mut leisure_ticks = 0u32;
    let mut hand_alloy_crafts = 0u32;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    for _ in 0..1_200 {
        sim.step_one_tick(&chat);
        let asm_now = sim.world.machines.get(&asm_uid).is_some_and(|m| {
            m.active_craft
                .as_ref()
                .is_some_and(|ac| cat.recipe(ac.recipe).slug == "assemble_andesite_alloy")
        });
        if asm_now && !prev_asm_active {
            asm_alloy_crafts += 1;
        }
        prev_asm_active = asm_now;
        if sim.brain.whims.doing.is_some_and(|c| c.is_leisure()) {
            leisure_ticks += 1;
        }
        if sim.brain.workers[0]
            .active_craft
            .as_ref()
            .is_some_and(|ac| cat.recipe(ac.recipe).slug == "alloy_hand_or_mix")
        {
            hand_alloy_crafts += 1;
        }
    }

    sim.assert_conservation().map_err(|e| e.to_string())?;
    let delivered = sim
        .world
        .macro_project
        .as_ref()
        .and_then(|e| e.delivered.get(&alloy).copied())
        .unwrap_or(24);
    assert!(
        asm_alloy_crafts >= 4,
        "Assembler should run at least 4 alloy crafts (got {asm_alloy_crafts})"
    );
    assert_eq!(
        hand_alloy_crafts, 0,
        "Isako must not hand-craft andesite_alloy when Assembler is available"
    );
    assert!(
        delivered >= 4,
        "Mojos + nearby floor crate must deliver alloys into ProjectEscrow (delivered={delivered})"
    );
    assert!(
        leisure_ticks >= 40,
        "Isako should release the project chore to take breaks after feeding the Assembler (leisure_ticks={leisure_ticks})"
    );
    Ok(())
}

/// The flowerbed sits on the southwest side of the river (across the bridge), and
/// Isako buys cheap flower seeds at the Trade Post to plant and maintain it while
/// conserving mass on every tick.
#[test]
fn flowerbed_sits_on_southwest_bank_and_is_planted_with_cheap_traded_seeds() -> Result<(), String> {
    use crate::factory::terrain::GroundTile;
    use crate::factory::world::{Pos, SurfaceTile};

    let mut sim = riverside(78, 34)?;
    let bench = sim.catalog.bench_item;
    *sim.world.ledger.recipe_out.entry(bench).or_insert(0) += 1;
    let spot = *sim
        .world
        .bench_spots()
        .first()
        .ok_or("no room for a bench")?;
    assert!(sim.world.place_bench(spot, bench));

    // Place a Trade Post and give her a little scrip (seeds are 4c for 4).
    let tp_id = sim.catalog.machine_id("trade_post").ok_or("trade_post")?;
    let tp_item = sim.catalog.machine(tp_id).item;
    *sim.world.ledger.recipe_out.entry(tp_item).or_insert(0) += 1;
    let tp_pos = Pos::new(
        sim.world.zones.production.x + 2,
        sim.world.zones.production.y + 1,
    );
    sim.world
        .place_machine_raw(&sim.catalog, tp_id, tp_pos, None, None)
        .ok_or("place trade_post")?;
    let credit = sim.catalog.credit_item;
    hand(&mut sim, credit, 40);

    // Ensure flowerbed appears on the southwest bank, never overlapping water/bench/path.
    sim.world.ensure_flowerbed();
    assert!(
        sim.world.has_flowerbed(),
        "flowerbed should be stamped on SW bank"
    );

    // Verify every flowerbed cell sits strictly west of the river on its row (SW bank).
    let mut bed_cells = Vec::new();
    for y in 1..sim.world.height {
        let river_left = (0..sim.world.width).find(|&x| {
            matches!(
                sim.world.cell(Pos::new(x, y)).map(|c| c.surface),
                Some(SurfaceTile::Water | SurfaceTile::Bridge { .. })
            )
        });
        for x in 0..sim.world.width {
            let p = Pos::new(x, y);
            if sim.world.cell(p).map(|c| c.ground) == Some(GroundTile::Flowerbed) {
                bed_cells.push(p);
                let rl = river_left.ok_or_else(|| format!("flowerbed row {y} has no river"))?;
                assert!(
                    x < rl,
                    "flowerbed tile {p:?} must be on the southwest side of the river (river starts at x={rl})"
                );
            }
        }
    }
    assert!(
        bed_cells.len() >= 6,
        "expected a real flowerbed, got {} tiles",
        bed_cells.len()
    );

    // Craving beauty nudges her to buy cheap seeds and plant the whole bed.
    sim.brain.whims.beauty_need = 900;
    let mut bought_seeds = false;
    for _ in 0..8_000 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim
            .world
            .ledger
            .recipe_out
            .get(&sim.catalog.flower_seed_item)
            .copied()
            .unwrap_or(0)
            > 0
        {
            bought_seeds = true;
        }
        let summary = sim.world.flowerbed_summary();
        if summary.planted == summary.bed_tiles
            && summary.blooming == summary.bed_tiles
            && summary.species_count >= 3
            && sim.world.flowerbed_work().is_none()
        {
            break;
        }
    }

    let summary = sim.world.flowerbed_summary();
    assert!(
        bought_seeds,
        "Isako should buy cheap flower seeds at the Trade Post"
    );
    assert_eq!(
        summary.planted, summary.bed_tiles,
        "Isako should plant the entire flowerbed ({summary:?})"
    );
    assert!(
        summary.species_count >= 3,
        "flowerbed should have multiple varieties ({summary:?})"
    );
    assert!(
        summary.beauty >= 75,
        "planted blooming flowerbed should have high beauty ({summary:?})"
    );
    // Seeds are kept off the export market so she never sells them back.
    assert!(
        !sim.catalog.item(sim.catalog.flower_seed_item).tradeable,
        "flower_seed must not be sold back as tradeable surplus"
    );
    Ok(())
}

/// Flowers being flowers: when left unmaintained, they slowly spread into empty soil,
/// spill onto adjacent grass on the southwest bank (never crossing the river), and
/// vigorous species (Daisy) slowly outcompete delicate ones (Bellflower).
#[test]
fn unmaintained_flowers_slowly_spread_and_outcompete_each_other() -> Result<(), String> {
    use crate::factory::terrain::GroundTile;
    use crate::factory::world::{FlowerSpecies, Pos, SurfaceTile};

    let mut sim = riverside(78, 34)?;
    sim.world.ensure_flowerbed();
    let bed: Vec<Pos> = (1..sim.world.height)
        .flat_map(|y| (0..sim.world.width).map(move |x| Pos::new(x, y)))
        .filter(|&p| sim.world.cell(p).map(|c| c.ground) == Some(GroundTile::Flowerbed))
        .collect();
    assert!(bed.len() >= 6);

    // Seed half the bed with vigorous Daisies, a few delicate Bellflowers beside them,
    // and leave the rest bare soil so we can watch both spreading and competition.
    let split = bed.len() / 2;
    for (idx, &p) in bed.iter().enumerate() {
        if let Some(c) = sim.world.cell_mut(p) {
            if idx < 2 {
                c.surface = SurfaceTile::Flower {
                    species: FlowerSpecies::Daisy,
                    stage: 2,
                    grow_ticks: 0,
                };
            } else if idx < split {
                c.surface = SurfaceTile::Flower {
                    species: FlowerSpecies::Bellflower,
                    stage: 2,
                    grow_ticks: 0,
                };
            }
        }
    }
    let initial_planted = sim.world.flowerbed_summary().planted;

    // Slowly: after just 15 seconds (60 ticks), the bed hasn't instantly exploded.
    for _ in 0..60 {
        sim.world.tick += 1;
        sim.world.step_flowers();
    }
    assert!(
        sim.world.flowerbed_summary().planted < bed.len() as u16,
        "flowers should spread slowly, not instantaneously"
    );

    // Over ~3 hours of neglect, daisies slowly spread across bare soil, spill strays
    // onto adjacent grass, and crowd out the delicate bellflowers.
    for _ in 0..48_000 {
        sim.world.tick += 1;
        sim.world.step_flowers();
    }
    let after = sim.world.flowerbed_summary();
    assert!(
        after.planted > initial_planted,
        "unmaintained flowers should spread into bare bed soil ({after:?})"
    );
    assert!(
        after.strays > 0,
        "unmaintained flowers should eventually spill stray blooms outside the bed ({after:?})"
    );
    assert!(
        after.by_species[FlowerSpecies::Daisy.index()] > 2,
        "vigorous daisies should multiply and outcompete neighbours ({after:?})"
    );
    assert!(
        sim.world.flowerbed_work().is_some(),
        "an overgrown bed with strays should need maintenance"
    );

    // Verify no stray flower ever jumped across the river onto the northeast bank!
    for y in 1..sim.world.height {
        let river_left = (0..sim.world.width).find(|&x| {
            matches!(
                sim.world.cell(Pos::new(x, y)).map(|c| c.surface),
                Some(SurfaceTile::Water | SurfaceTile::Bridge { .. })
            )
        });
        for x in 0..sim.world.width {
            let p = Pos::new(x, y);
            if matches!(
                sim.world.cell(p).map(|c| c.surface),
                Some(SurfaceTile::Flower { .. })
            ) {
                let rl = river_left.ok_or_else(|| format!("stray flower on non-river row {y}"))?;
                assert!(
                    x < rl,
                    "flower at {p:?} must never cross the river (river starts at x={rl})"
                );
            }
        }
    }
    Ok(())
}

/// Environmental beauty drive:
/// - Being in an organised living space or beside a blooming flowerbed fulfills beauty,
///   while the factory floor across the river does not.
/// - When the flowerbed is already in order and beauty need is high, Isako knows that
///   reading a book on her bench beside the flowerbed will fulfill it!
#[test]
fn beauty_drive_prefers_reading_by_flowerbed_when_already_in_order() -> Result<(), String> {
    use crate::factory::brain::{Pastime, Task};
    use crate::factory::chores::Chore;
    use crate::factory::terrain::GroundTile;
    use crate::factory::world::{FlowerSpecies, Pos, Seat, SurfaceTile};

    let mut sim = riverside(78, 34)?;
    // Give her a running T1 workshop (which a bridged riverside always has) plus an
    // active project so factory work genuinely competes with her beauty drive.
    for (idx, slug) in [
        "trade_post",
        "burner_smelter",
        "storage_crate",
        "windmill",
        "mechanical_press",
        "deployer_assembler",
    ]
    .into_iter()
    .enumerate()
    {
        let mid = sim.catalog.machine_id(slug).ok_or(slug)?;
        let item = sim.catalog.machine(mid).item;
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += 1;
        let pos = Pos::new(
            sim.world.zones.production.x + 1 + (idx as u16 % 3) * 7,
            sim.world.zones.production.y + 1 + (idx as u16 / 3) * 5,
        );
        sim.world
            .place_machine_raw(&sim.catalog, mid, pos, None, None)
            .ok_or_else(|| format!("place {slug}"))?;
    }
    // Keep the workshop's belts/ghosts quiet so she's weighing steady-state factory work
    // (projects, tending, coal, leisure) against her beauty drive.
    sim.world.ghosts.clear();
    sim.world.kinetic_ghosts.clear();

    // Properly install living props in their preferred spots so her alcove is already organised.
    for slug in [
        "plank_bookshelf",
        "coal_oil_lamp",
        "bedroll_pallet",
        "crate_planning_table",
    ] {
        let id = sim.catalog.prop_id(slug).ok_or("prop")?;
        let item = sim.catalog.prop(id).item;
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += 1;
        let pref = sim
            .world
            .preferred_prop_pos(&sim.catalog, sim.catalog.prop(id).slot, None)
            .map(|(p, _)| p);
        assert!(
            sim.world
                .install_living_prop(&sim.catalog, id, pref)
                .is_none()
        );
    }
    assert!(
        sim.world.find_prop_to_rearrange(&sim.catalog).is_none(),
        "living space props should already be in order"
    );

    // Plank the alcove so living_beauty is high and no flooring/rearrange chores compete.
    let plank = sim.catalog.wood_plank_item;
    while let Some(tile) = sim.world.next_unplanked_living_tile() {
        *sim.world.ledger.recipe_out.entry(plank).or_insert(0) += 1;
        assert!(sim.world.lay_living_plank(tile, plank));
    }
    let living_center = Pos::new(
        sim.world.zones.living.x + sim.world.zones.living.w / 2,
        sim.world.zones.living.y + sim.world.zones.living.h / 2,
    );
    assert!(
        sim.world.beauty_at(&sim.catalog, living_center) >= 50,
        "organised living space should have environmental beauty"
    );

    // Place riverside bench and a neat, fully blooming, 4-species flowerbed beside it.
    let bench = sim.catalog.bench_item;
    *sim.world.ledger.recipe_out.entry(bench).or_insert(0) += 1;
    let spot = *sim
        .world
        .bench_spots()
        .first()
        .ok_or("no room for a bench")?;
    assert!(sim.world.place_bench(spot, bench));
    sim.world.ensure_flowerbed();

    let bed: Vec<Pos> = (1..sim.world.height)
        .flat_map(|y| (0..sim.world.width).map(move |x| Pos::new(x, y)))
        .filter(|&p| sim.world.cell(p).map(|c| c.ground) == Some(GroundTile::Flowerbed))
        .collect();
    assert!(bed.len() >= 4);
    for (idx, &p) in bed.iter().enumerate() {
        if let Some(c) = sim.world.cell_mut(p) {
            c.surface = SurfaceTile::Flower {
                species: FlowerSpecies::ALL[idx % FlowerSpecies::ALL.len()],
                stage: 2,
                grow_ticks: 0,
            };
        }
    }
    assert!(
        sim.world.flowerbed_work().is_none(),
        "flowerbed should already be in order"
    );
    assert!(
        sim.world.flowerbed_beauty() >= 90,
        "neat blooming 4-species bed should score >= 90 beauty (got {})",
        sim.world.flowerbed_beauty()
    );

    // Sitting on the bench beside the bed receives the flowerbed's environmental beauty,
    // while standing on the factory floor does not.
    let bench_seat = Pos::new(spot.x + 1, spot.y - 1);
    assert_eq!(sim.world.seat_at(bench_seat), Some(Seat::Bench));
    assert_eq!(
        sim.world.beauty_at(&sim.catalog, bench_seat),
        sim.world.flowerbed_beauty(),
        "bench beside the flowerbed must share its environmental beauty"
    );
    let factory_pos = Pos::new(
        sim.world.zones.production.x + sim.world.zones.production.w / 2,
        sim.world.zones.production.y + 1,
    );
    assert_eq!(
        sim.world.beauty_at(&sim.catalog, factory_pos),
        0,
        "factory floor must not soak up flowerbed beauty across the river"
    );

    // Give her an unread book and high beauty need while on the factory floor.
    let book = sim.catalog.book_item;
    hand(&mut sim, book, 1);
    sim.brain.workers[0].pos = factory_pos;
    sim.brain.whims.beauty_need = 950;

    let mut read_on_bench = false;
    let mut picked_read = false;
    for _ in 0..1_200 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.brain.whims.doing == Some(Chore::Read) {
            picked_read = true;
        }
        let isako = &sim.brain.workers[0];
        if matches!(
            isako.stack.last(),
            Some(Task::Laze { pos, pastime: Pastime::Read, .. })
                if *pos == isako.pos && *pos == bench_seat
        ) {
            read_on_bench = true;
        }
        if read_on_bench && sim.brain.whims.beauty_need < 350 {
            break;
        }
    }

    assert!(
        picked_read,
        "when flowerbed is already in order and beauty need is high, Isako should choose to read (doing={:?}, beauty_need={}, ghosts={})",
        sim.brain.whims.doing,
        sim.brain.whims.beauty_need,
        sim.world.total_ghosts()
    );
    assert!(
        read_on_bench,
        "Isako should pick the bench beside her blooming flowerbed to read"
    );
    assert!(
        sim.brain.whims.beauty_need < 350,
        "reading beside her blooming flowerbed should fulfill her beauty drive (left={})",
        sim.brain.whims.beauty_need
    );
    Ok(())
}

/// Flowerbed tiles, flower species/stages, and beauty_need survive save/load round-trips.
#[test]
fn flowerbed_and_beauty_drive_persist_across_save_roundtrip() -> Result<(), String> {
    use crate::factory::terrain::GroundTile;
    use crate::factory::world::{FlowerSpecies, Pos, SurfaceTile};

    let mut sim = riverside(78, 34)?;
    sim.world.ensure_flowerbed();
    let bed_pos = (1..sim.world.height)
        .flat_map(|y| (0..sim.world.width).map(move |x| Pos::new(x, y)))
        .find(|&p| sim.world.cell(p).map(|c| c.ground) == Some(GroundTile::Flowerbed))
        .ok_or("no flowerbed")?;
    if let Some(c) = sim.world.cell_mut(bed_pos) {
        c.surface = SurfaceTile::Flower {
            species: FlowerSpecies::Bellflower,
            stage: 2,
            grow_ticks: 17,
        };
    }
    sim.brain.whims.beauty_need = 642;

    let blob = sim.save_base64().map_err(|e| e.to_string())?;
    let restored =
        FactorySim::restore_base64(&blob, Catalog::load_default().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    restored.assert_conservation().map_err(|e| e.to_string())?;

    let cell = restored.world.cell(bed_pos).ok_or("missing cell")?;
    assert_eq!(cell.ground, GroundTile::Flowerbed);
    assert_eq!(
        cell.surface,
        SurfaceTile::Flower {
            species: FlowerSpecies::Bellflower,
            stage: 2,
            grow_ticks: 17,
        }
    );
    assert_eq!(restored.brain.whims.beauty_need, 642);
    Ok(())
}

/// A messy Living Space (piled-up overlapping props on the workbench + bare dirt floor)
/// scores low beauty (does NOT soothe her beauty drive just by walking inside!), and the
/// beauty drive pushes Isako to actually rearrange every overlapping prop into a clean
/// non-overlapping layout and lay wooden floorboards — even if her flowerbed outside is
/// already blooming and in order!
#[test]
fn beauty_drive_fixes_giant_mess_in_living_space() -> Result<(), String> {
    use crate::factory::catalog::LivingSlot;
    use crate::factory::terrain::GroundTile;
    use crate::factory::world::{FlowerSpecies, Pos, SurfaceTile};

    let mut sim = riverside(78, 34)?;
    // Give her a running T1 workshop so she's not in Day-1 zero-machine bootstrap.
    for (idx, slug) in [
        "trade_post",
        "burner_smelter",
        "storage_crate",
        "windmill",
        "mechanical_press",
        "deployer_assembler",
    ]
    .into_iter()
    .enumerate()
    {
        let mid = sim.catalog.machine_id(slug).ok_or(slug)?;
        let item = sim.catalog.machine(mid).item;
        *sim.world.ledger.recipe_out.entry(item).or_insert(0) += 1;
        let pos = Pos::new(
            sim.world.zones.production.x + 1 + (idx as u16 % 3) * 7,
            sim.world.zones.production.y + 1 + (idx as u16 / 3) * 5,
        );
        sim.world
            .place_machine_raw(&sim.catalog, mid, pos, None, None)
            .ok_or_else(|| format!("place {slug}"))?;
    }
    sim.world.ghosts.clear();
    sim.world.kinetic_ghosts.clear();

    // Put a neat blooming flowerbed + bench + book outside too — her messy alcove must
    // still take priority over wandering off to read!
    let bench = sim.catalog.bench_item;
    *sim.world.ledger.recipe_out.entry(bench).or_insert(0) += 1;
    let spot = *sim
        .world
        .bench_spots()
        .first()
        .ok_or("no room for a bench")?;
    assert!(sim.world.place_bench(spot, bench));
    sim.world.ensure_flowerbed();
    for y in 1..sim.world.height {
        for x in 0..sim.world.width {
            let p = Pos::new(x, y);
            if sim.world.cell(p).map(|c| c.ground) == Some(GroundTile::Flowerbed)
                && let Some(c) = sim.world.cell_mut(p)
            {
                c.surface = SurfaceTile::Flower {
                    species: FlowerSpecies::ALL[usize::from(x + y) % FlowerSpecies::ALL.len()],
                    stage: 2,
                    grow_ticks: 0,
                };
            }
        }
    }

    // Create a genuine giant mess in her 16×7 Mezzanine Alcove:
    // 7 props installed, several piled right on top of the workbench `(inner.x, inner.y)`,
    // others blocking each other's ideal spots, and 100% bare dirt floor!
    let inner = sim.world.living_inner_rect();
    for slug in [
        "crate_planning_table",
        "bedroll_pallet",
        "coal_oil_lamp",
        "corner_provision_stack",
        "chalk_wallboard",
        "plank_bookshelf",
        "folded_rag",
    ] {
        let pid = sim.catalog.prop_id(slug).ok_or(slug)?;
        let prop = sim.catalog.prop(pid);
        *sim.world.ledger.recipe_out.entry(prop.item).or_insert(0) += 1;
        sim.world.living_props.insert(prop.slot, pid);
    }
    // Pile Desk, Pantry, Wall, and Light onto `(inner.x, inner.y)` (overlapping the workbench!),
    // and stick Bed/Books/Pet in awkward blocking spots.
    sim.world
        .living_prop_pos
        .insert(LivingSlot::Desk, Pos::new(inner.x, inner.y));
    sim.world
        .living_prop_pos
        .insert(LivingSlot::Pantry, Pos::new(inner.x, inner.y));
    sim.world
        .living_prop_pos
        .insert(LivingSlot::Wall, Pos::new(inner.x, inner.y));
    sim.world
        .living_prop_pos
        .insert(LivingSlot::Light, Pos::new(inner.x + 6, inner.y));
    sim.world
        .living_prop_pos
        .insert(LivingSlot::Books, Pos::new(inner.x + 9, inner.y));
    sim.world
        .living_prop_pos
        .insert(LivingSlot::Bed, Pos::new(inner.x + 9, inner.y + 3));
    sim.world
        .living_prop_pos
        .insert(LivingSlot::Pet, Pos::new(inner.x + 1, inner.y + 3));

    // A giant mess must NOT be considered beautiful!
    assert!(
        sim.world.living_beauty(&sim.catalog) < 20,
        "a piled-up bare-dirt living space must not soothe beauty (got {})",
        sim.world.living_beauty(&sim.catalog)
    );
    assert!(
        sim.world.invalid_living_prop_count(&sim.catalog) >= 3,
        "expected stacked props to be flagged invalid"
    );
    // All 7 props must fit in the clean ideal layout with zero overlaps.
    let ideal = sim.world.ideal_living_layout(&sim.catalog);
    assert_eq!(
        ideal.len(),
        7,
        "all 7 Mezzanine Alcove props must have valid non-overlapping ideal spots: {ideal:?}"
    );

    // Give her planks + an unread book + high beauty need.
    let plank = sim.catalog.wood_plank_item;
    let book = sim.catalog.book_item;
    hand(&mut sim, plank, 80);
    hand(&mut sim, book, 1);
    sim.brain.whims.beauty_need = 950;

    for _ in 0..4_000 {
        sim.step_one_tick(&[]);
        sim.assert_conservation().map_err(|e| e.to_string())?;
        if sim.world.invalid_living_prop_count(&sim.catalog) == 0
            && sim.world.find_prop_to_rearrange(&sim.catalog).is_none()
            && sim.world.living_planks.len() >= 20
        {
            break;
        }
    }

    assert_eq!(
        sim.world.invalid_living_prop_count(&sim.catalog),
        0,
        "Isako must unstack every overlapping/invalid prop in her alcove (pos={:?})",
        sim.world.living_prop_pos
    );
    assert!(
        sim.world.find_prop_to_rearrange(&sim.catalog).is_none(),
        "Isako must finish rearranging all misplaced props (pos={:?})",
        sim.world.living_prop_pos
    );
    assert!(
        sim.world.living_planks.len() >= 20,
        "beauty drive should push Isako to lay wooden floorboards over bare dirt (laid={})",
        sim.world.living_planks.len()
    );
    assert!(
        sim.world.living_beauty(&sim.catalog) >= 40,
        "cleaning up the alcove must substantially raise living_beauty (got {})",
        sim.world.living_beauty(&sim.catalog)
    );
    Ok(())
}
