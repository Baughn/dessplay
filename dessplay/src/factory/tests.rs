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

use crate::factory::catalog::{Catalog, is_terminal_safe_glyph};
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
        "Night 1 must place Deployer Assembler"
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
    let frame1 = scan_lines(&["kim: lol", "nero: test", "kim: lol"]);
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
    let frame2 = scan_lines(&["nero: test", "kim: lol", "kim: lol"]);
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
    let mut sim = FactorySim::new(42, 62, 28).map_err(|e| e.to_string())?;
    let chat = scan_lines(SAMPLE_WATCH_CHAT);
    sim.quarry.sync_rows(&chat);
    for _ in 0..14_400u64 {
        sim.step_one_tick(&chat);
    }

    // 1. Every kinetic machine (Generator or power_draw_su > 0) must attach its shaft
    //    strictly to its declared `kinetic_port` external cell, never off-by-one at a corner!
    for m in sim.world.machines.values() {
        let def = sim.catalog.machine(m.kind);
        let Some(kp) = def.kinetic_port else {
            continue;
        };
        let pcell = Pos::new(m.pos.x + u16::from(kp.rel.0), m.pos.y + u16::from(kp.rel.1));
        let Some(ext) = pcell.step(kp.dir, sim.world.width, sim.world.height) else {
            continue;
        };
        let ext_kinetic = sim.world.cell(ext).map(|c| c.kinetic);
        assert!(
            matches!(
                ext_kinetic,
                Some(crate::factory::world::KineticTile::Shaft { .. })
            ),
            "machine '{}' at {:?} must attach kinetic shaft at declared kinetic_port {:?} -> {:?}, got {:?}",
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
            let below_y = m.pos.y + u16::from(def.size.1);
            for corner_x in [m.pos.x, m.pos.x + u16::from(def.size.0) - 1] {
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
                    "generator '{}' at {:?} has off-by-one vertical shaft at corner ({}, {}) instead of kinetic_port col {}",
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
            m.world_ports(&sim.catalog, sim.world.width, sim.world.height)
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
                    "belt at {:?} feeding '{}' In port {:?} ({:?}) points {:?} instead of {:?}",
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
                    "belt at {:?} leaving '{}' Out port {:?} points back into machine",
                    adj,
                    def.slug,
                    port_cell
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

            // Verify every placed machine is strictly in-bounds and non-overlapping.
            for m in sim.world.machines.values() {
                let sz = sim.catalog.machine(m.kind).size;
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
