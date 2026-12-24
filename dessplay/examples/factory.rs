//! Standalone visual stage for Houseguest v2 ("Isako's Workshop").
//!
//! Runs `FactoryOverlay` headlessly across both:
//! - Realistic **Spacious** (`78×34` right-column canvas, matching a `156×38`
//!   terminal) frames across Night 1 (`5m`, `20m`, `45m` with Users punch-through,
//!   and `60m`) showing `5×3` labeled machines (`WND`/`SML`/`PRS`/`ASM`/`BOX`),
//!   clean unbroken Living Space border, and the bottom-right `Recent` log;
//! - A **Compact** (`48×24` right-column canvas) frame showing the `3×2`
//!   small-terminal fallback.
//!
//! Run: `cargo run -p dessplay --example factory [-- --height ROWS]`

use dessplay::config::HouseguestMode;
use dessplay::factory::SIM_TICK_MS;
use dessplay::ui::factory_view::{FactoryOverlay, FactoryView};
use tuirealm::ratatui::Terminal;
use tuirealm::ratatui::backend::TestBackend;
use tuirealm::ratatui::layout::Rect;
use tuirealm::ratatui::style::Style;
use tuirealm::ratatui::widgets::{Block, Borders, Paragraph};

const SYNTHETIC_CHAT: &[&str] = &[
    "kim: episode 03 is 1080p...",
    "nero: iron copper coal stone.",
    "baughn: WHAT?! that twist...",
    "quickshot: lol nice sakuga.",
    "kim: 12:34 timestamp check...",
    "nero: wait pause? no keep on.",
    "baughn: crafting belts + cogs.",
    "quickshot: 1080p zinc veins...",
    "kim: AMAZING animation here.",
    "nero: andesite smelter gooo...",
];

#[derive(Clone, Copy)]
struct StageSize {
    total_w: u16,
    total_h: u16,
    chat_w: u16,
}

fn render_mock_ui(
    terminal: &mut Terminal<TestBackend>,
    overlay: &mut FactoryOverlay,
    size: StageSize,
    now_ms: u64,
    chat_offset: usize,
    focus_users: bool,
) -> Result<String, std::convert::Infallible> {
    let StageSize {
        total_w,
        total_h,
        chat_w,
    } = size;
    let chat = Rect::new(0, 0, chat_w, total_h);
    let right_w = total_w.saturating_sub(chat_w);
    let series_h = total_h / 3;
    let users_h = (total_h / 4).max(6);
    let series = Rect::new(chat_w, 0, right_w, series_h);
    let users = Rect::new(chat_w, series_h, right_w, users_h);
    let playlist = Rect::new(
        chat_w,
        series_h + users_h,
        right_w,
        total_h.saturating_sub(series_h + users_h),
    );
    let canvas = series.union(users).union(playlist);

    let mut chat_text = String::new();
    for i in 0..(total_h.saturating_sub(2) as usize) {
        let line = SYNTHETIC_CHAT[(chat_offset + i) % SYNTHETIC_CHAT.len()];
        chat_text.push_str(line);
        chat_text.push('\n');
    }

    let view = FactoryView {
        mode: HouseguestMode::FactoryOnPlay,
        playing: true,
        suppressed: false,
        canvas,
        focus_punch: focus_users.then_some(users),
        chat,
        chat_mining_paused: false,
        chat_skip_rects: Vec::new(),
        truecolor: true,
    };

    terminal.draw(|frame| {
        frame.render_widget(
            Paragraph::new(chat_text.as_str())
                .block(Block::default().title("Chat").borders(Borders::ALL)),
            chat,
        );
        frame.render_widget(
            Paragraph::new("Frieren S01\nDennou Coil\nAzumanga Daioh")
                .block(Block::default().title("The List").borders(Borders::ALL)),
            series,
        );
        frame.render_widget(
            Paragraph::new("kim      ready\nnero     ready\nbaughn   ready\nquickshot ready")
                .block(
                    Block::default()
                        .title("Users (focused)")
                        .borders(Borders::ALL)
                        .border_style(Style::default()),
                ),
            users,
        );
        frame.render_widget(
            Paragraph::new("▸ 01 Dennou Coil - 03.mkv\n  02 Dennou Coil - 04.mkv")
                .block(Block::default().title("Playlist").borders(Borders::ALL)),
            playlist,
        );
        overlay.paint(frame.buffer_mut(), &view, now_ms);
    })?;

    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..total_h {
        for x in 0..total_w {
            if let Some(cell) = buf.cell((x, y)) {
                out.push_str(cell.symbol());
            }
        }
        out.push('\n');
    }
    Ok(out)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(pos) = args.iter().position(|a| a == "--export-living-png") {
        let out_path = args
            .get(pos + 1)
            .ok_or("--export-living-png requires an output PNG path")?;
        dessplay::ui::factory_view::export_sanctum_preview_png(std::path::Path::new(out_path))?;
        println!("Exported Encoder Sanctum Living Space preview to {out_path}");
        return Ok(());
    }

    // 1. Spacious stage: 78×34 workshop canvas (simulating a 156×38 terminal's right half).
    let height = match args.iter().position(|a| a == "--height") {
        Some(pos) => args
            .get(pos + 1)
            .ok_or("--height requires a row count")?
            .parse()?,
        None => 34,
    };
    let spacious = StageSize {
        total_w: 42 + 78,
        total_h: height,
        chat_w: 42,
    };
    let mut terminal = Terminal::new(TestBackend::new(spacious.total_w, spacious.total_h))?;
    let Some(mut overlay) = FactoryOverlay::new(0x0001_5A40) else {
        return Err("failed to initialize FactoryOverlay".into());
    };

    let checkpoints: &[(u64, &str, bool)] = &[
        (
            24,
            "Spacious 78x34 | t = 6s (Isako Invading Chat Box + Starter Recent)",
            false,
        ),
        (
            5 * 60 * 4,
            "Spacious 78x34 | t = 5m (Early Smelter & Gofer)",
            false,
        ),
        (
            20 * 60 * 4,
            "Spacious 78x34 | t = 20m (Press, Windmill & First Belts)",
            false,
        ),
        (
            45 * 60 * 4,
            "Spacious 78x34 | t = 45m (Expanding Line + Focused Users Punch-Through)",
            true,
        ),
        (
            60 * 60 * 4,
            "Spacious 78x34 | t = 60m (End of Night 1)",
            false,
        ),
    ];

    let mut current_tick: u64 = 0;
    for &(target_tick, label, focus_users) in checkpoints {
        while current_tick < target_tick {
            current_tick += 1;
            let chat_offset = (current_tick / 120) as usize;
            let _ = render_mock_ui(
                &mut terminal,
                &mut overlay,
                spacious,
                current_tick * SIM_TICK_MS,
                chat_offset,
                false,
            )?;
        }
        let chat_offset = (current_tick / 120) as usize;
        let frame = render_mock_ui(
            &mut terminal,
            &mut overlay,
            spacious,
            current_tick * SIM_TICK_MS,
            chat_offset,
            focus_users,
        )?;
        let sim = overlay.sim();
        println!(
            "=== {label} | scale={:?} | machines={} | living_props={} | ghosts={} | recent_builds={} ===",
            sim.grid_scale(),
            sim.world.machines.len(),
            sim.world.living_props.len(),
            sim.world.total_ghosts(),
            sim.recent_builds().len(),
        );
        println!("{frame}");
    }

    // 2. Compact stage: 48×24 small-terminal fallback (3×2 machine footprints).
    let compact = StageSize {
        total_w: 32 + 48,
        total_h: 24,
        chat_w: 32,
    };
    let mut compact_term = Terminal::new(TestBackend::new(compact.total_w, compact.total_h))?;
    let Some(mut compact_overlay) = FactoryOverlay::new(0x0001_5A40) else {
        return Err("failed to initialize compact FactoryOverlay".into());
    };
    let compact_ticks = 20 * 60 * 4u64;
    for t in 1..=compact_ticks {
        let _ = render_mock_ui(
            &mut compact_term,
            &mut compact_overlay,
            compact,
            t * SIM_TICK_MS,
            (t / 120) as usize,
            false,
        )?;
    }
    let compact_frame = render_mock_ui(
        &mut compact_term,
        &mut compact_overlay,
        compact,
        (compact_ticks + 1) * SIM_TICK_MS,
        ((compact_ticks + 1) / 120) as usize,
        false,
    )?;
    let csim = compact_overlay.sim();
    println!(
        "=== Compact 48x24 | t = 20m | scale={:?} | machines={} | recent_builds={} ===",
        csim.grid_scale(),
        csim.world.machines.len(),
        csim.recent_builds().len(),
    );
    println!("{compact_frame}");

    Ok(())
}
