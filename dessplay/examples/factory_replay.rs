//! Deterministic time-travel trace replay & inspector for Houseguest v2
//! ("Isako's Workshop").
//!
//! Usage:
//!   cargo run -p dessplay --example factory_replay -- --demo
//!   cargo run -p dessplay --example factory_replay -- <trace.bin> [--at <wall_ms>] [--step <n>] [--export-test]

use std::collections::{BTreeMap, BTreeSet};

use dessplay::factory::catalog::Catalog;
use dessplay::factory::chat_mine::{ChatScanCell, ChatScanRow};
use dessplay::factory::depot::{FactoryDepotManifest, RemoteSyncSnapshot, RoleClaim};
use dessplay::factory::trace::{RawTraceChunk, ReplayInspector, TraceReplayer};
use dessplay::factory::{FactorySim, SIM_TICK_MS, SimInput};
use dessplay::ui::factory_view::{TraceFile, render_sim_frame};
use tuirealm::ratatui::Terminal;
use tuirealm::ratatui::backend::TestBackend;
use tuirealm::ratatui::layout::Rect;

fn build_demo_chunks() -> Result<Vec<RawTraceChunk>, String> {
    let mut sim = FactorySim::new(0x0001_5A40, 62, 28).map_err(|e| e.to_string())?;
    let mut chunks = Vec::new();
    let sample_lines = [
        "kim: episode 03 is 1080p!!",
        "nero: iron copper coal stone",
        "baughn: WHAT?! that twist!!",
        "quickshot: 1080p zinc veins!",
    ];
    let chat_rows: Vec<ChatScanRow> = sample_lines
        .iter()
        .enumerate()
        .map(|(i, line)| ChatScanRow {
            hash64: (i as u64 + 1) * 0x9E37_79B9,
            cells: line
                .chars()
                .enumerate()
                .map(|(col, ch)| ChatScanCell {
                    col: col as u8,
                    ch,
                    width: 1,
                    in_upper_run: ch.is_ascii_uppercase(),
                })
                .collect(),
        })
        .collect();

    let base_ms: u64 = 1_700_000_000_000;
    for step in 0..160u64 {
        let now_ms = base_ms + step * SIM_TICK_MS;
        if step == 40 {
            sim.set_focus_punch(Some((0, 10, 62, 8)));
        } else if step == 80 {
            sim.set_focus_punch(None);
            let mut manifests = BTreeMap::new();
            manifests.insert(
                "nero".to_string(),
                FactoryDepotManifest {
                    tech_tier: 1,
                    last_active_sec: now_ms / 1_000,
                    wanted: vec!["copper_ingot".to_string()],
                    role_claim: Some(RoleClaim {
                        item_slug: "iron_sheet".to_string(),
                        has_running_line: true,
                        bid_bucket: 850,
                        claimed_since_sec: (now_ms / 1_000).saturating_sub(60),
                    }),
                    ..FactoryDepotManifest::default()
                },
            );
            manifests.insert(
                "baughn".to_string(),
                FactoryDepotManifest {
                    tech_tier: 1,
                    last_active_sec: now_ms / 1_000,
                    role_claim: Some(RoleClaim {
                        item_slug: "iron_sheet".to_string(),
                        has_running_line: false,
                        bid_bucket: 300,
                        claimed_since_sec: (now_ms / 1_000).saturating_sub(30),
                    }),
                    ..FactoryDepotManifest::default()
                },
            );
            let sync = RemoteSyncSnapshot {
                self_user: "kim".to_string(),
                sync_adopted: true,
                shared_now_sec: now_ms / 1_000,
                present_peers: BTreeSet::from([
                    "kim".to_string(),
                    "nero".to_string(),
                    "baughn".to_string(),
                ]),
                manifests,
            };
            sim.apply_remote_sync(&sync, now_ms);
        }
        let _ = sim.step(&SimInput {
            viewport: (62, 28),
            now_ms,
            chat_rows: chat_rows.clone(),
            active: true,
        });
        if let Some(chunk) = sim.take_trace_batch(now_ms, false) {
            chunks.push(chunk);
        }
    }
    if let Some(chunk) = sim.take_trace_batch(base_ms + 160 * SIM_TICK_MS, true) {
        chunks.push(chunk);
    }
    Ok(chunks)
}

fn render_to_string(
    sim: &FactorySim,
    viewport: (u16, u16),
    punch: Option<(u16, u16, u16, u16)>,
) -> Result<String, String> {
    let w = viewport.0.max(20);
    let h = viewport.1.max(10);
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).map_err(|e| e.to_string())?;
    let canvas = Rect::new(0, 0, w, h);
    let focus_punch = punch.map(|(x, y, pw, ph)| Rect::new(x, y, pw, ph));
    terminal
        .draw(|frame| {
            render_sim_frame(frame.buffer_mut(), sim, canvas, focus_punch, true);
        })
        .map_err(|e| e.to_string())?;
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        for x in 0..w {
            if let Some(cell) = buf.cell((x, y)) {
                out.push_str(cell.symbol());
            }
        }
        out.push('\n');
    }
    Ok(out)
}

fn print_inspector(info: &ReplayInspector) {
    println!(
        "=== Replay Inspector ===\n\
         sim_tick:    {}\n\
         wall_ms:     {}\n\
         viewport:    {}x{}\n\
         focus_punch: {:?}\n\
         mode:        {:?}\n\
         goal:        {}\n\
         top_task:    {}\n\
         machines:    {} | ghosts: {} | kinetic_nets: {}",
        info.sim_tick,
        info.wall_ms,
        info.viewport.0,
        info.viewport.1,
        info.focus_punch,
        info.mode,
        info.goal,
        info.top_task.as_deref().unwrap_or("<idle>"),
        info.machines,
        info.ghosts,
        info.networks.len(),
    );
    if !info.recent_marks.is_empty() {
        println!("recent_marks:");
        for mark in &info.recent_marks {
            println!("  - {mark}");
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "Usage:\n  \
             factory_replay --demo [--export-test]\n  \
             factory_replay <trace.bin> [--at <wall_ms>] [--step <n>] [--export-test]"
        );
        return Ok(());
    }

    let mut demo = false;
    let mut trace_path: Option<String> = None;
    let mut at_ms: Option<u64> = None;
    let mut steps: u64 = 0;
    let mut export_test = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--demo" => demo = true,
            "--export-test" => export_test = true,
            "--at" => {
                i += 1;
                let raw = args.get(i).ok_or("--at requires a millisecond timestamp")?;
                at_ms = Some(raw.parse()?);
            }
            "--step" => {
                i += 1;
                let raw = args.get(i).ok_or("--step requires a tick count")?;
                steps = raw.parse()?;
            }
            other if !other.starts_with('-') && trace_path.is_none() => {
                trace_path = Some(other.to_string());
            }
            other => return Err(format!("unrecognized argument: {other}").into()),
        }
        i += 1;
    }

    let (label, chunks) = if demo {
        ("demo (synthetic Night 1)".to_string(), build_demo_chunks()?)
    } else {
        let path = trace_path.ok_or("pass --demo or a <trace.bin> file")?;
        let bytes = std::fs::read(&path)?;
        let file: TraceFile = postcard::from_bytes(&bytes)?;
        (
            format!("{} ({} chunks)", file.target, file.chunks.len()),
            file.chunks,
        )
    };

    let catalog = Catalog::load_default()?;
    let mut replayer = TraceReplayer::load_chunks(catalog, &chunks)?;
    let (start_ms, end_ms) = replayer
        .time_bounds()
        .ok_or("trace contains no replayable records")?;
    let target_ms = at_ms.unwrap_or(end_ms);
    println!(
        "Loaded trace: {label} | bounds: [{start_ms}..={end_ms}] ms | seeking to {target_ms} ms"
    );

    let _ = replayer.seek_to(target_ms)?;
    for _ in 0..steps {
        let _ = replayer.step_one_tick();
    }

    if let Some(info) = replayer.inspect_summary() {
        print_inspector(&info);
        if let Some(sim) = replayer.sim() {
            println!(
                "\n=== Rendered Frame ({}x{}) ===",
                info.viewport.0, info.viewport.1
            );
            print!(
                "{}",
                render_to_string(sim, info.viewport, info.focus_punch)?
            );
            sim.assert_conservation()?;
            println!("conservation: OK");
        }
    }

    if export_test
        && let Some(snippet) = replayer.export_regression_test_snippet("replayed_trace_regression")
    {
        println!("\n=== Exported Regression Test ===\n{snippet}");
    }

    Ok(())
}
