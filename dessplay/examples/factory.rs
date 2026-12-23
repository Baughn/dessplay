//! Standalone visual stage for Houseguest v2 ("Isako's Workshop").
//!
//! Runs `FactoryOverlay` headlessly through Night 1 (`5m`, `20m`, `45m`, `60m`)
//! with synthetic watch-party chat and a focused-pane punch-through snapshot,
//! printing real rendered `ratatui::TestBackend` frames to stdout.
//!
//! Run: `cargo run -p dessplay --example factory`

use dessplay::config::HouseguestMode;
use dessplay::factory::SIM_TICK_MS;
use dessplay::ui::factory_view::{FactoryOverlay, FactoryView};
use tuirealm::ratatui::Terminal;
use tuirealm::ratatui::backend::TestBackend;
use tuirealm::ratatui::layout::Rect;
use tuirealm::ratatui::style::Style;
use tuirealm::ratatui::widgets::{Block, Borders, Paragraph};

const TOTAL_W: u16 = 96;
const TOTAL_H: u16 = 28;
const CHAT_W: u16 = 34;

const SYNTHETIC_CHAT: &[&str] = &[
    "kim: episode 03 is 1080p!!",
    "nero: iron copper coal stone",
    "baughn: WHAT?! that twist!!",
    "quickshot: lol nice sakuga",
    "kim: 12:34 timestamp check",
    "nero: wait pause? no keep on",
    "baughn: crafting belts + cogs",
    "quickshot: 1080p zinc veins!",
    "kim: AMAZING animation here",
    "nero: andesite smelter gooo",
];

fn render_mock_ui(
    terminal: &mut Terminal<TestBackend>,
    overlay: &mut FactoryOverlay,
    now_ms: u64,
    chat_offset: usize,
    focus_users: bool,
) -> Result<String, std::convert::Infallible> {
    let chat = Rect::new(0, 0, CHAT_W, TOTAL_H);
    let series = Rect::new(CHAT_W, 0, TOTAL_W - CHAT_W, 10);
    let users = Rect::new(CHAT_W, 10, TOTAL_W - CHAT_W, 8);
    let playlist = Rect::new(CHAT_W, 18, TOTAL_W - CHAT_W, TOTAL_H - 18);
    let canvas = series.union(users).union(playlist);

    let mut chat_text = String::new();
    for i in 0..(TOTAL_H.saturating_sub(2) as usize) {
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
    for y in 0..TOTAL_H {
        for x in 0..TOTAL_W {
            if let Some(cell) = buf.cell((x, y)) {
                out.push_str(cell.symbol());
            }
        }
        out.push('\n');
    }
    Ok(out)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let backend = TestBackend::new(TOTAL_W, TOTAL_H);
    let mut terminal = Terminal::new(backend)?;
    let Some(mut overlay) = FactoryOverlay::new(0x0001_5A40) else {
        return Err("failed to initialize FactoryOverlay".into());
    };

    // Target snapshot timestamps across Night 1 (at 4 Hz = 250 ms/tick).
    let checkpoints: &[(u64, &str, bool)] = &[
        (5 * 60 * 4, "t = 5m (Early Smelter & Gofer)", false),
        (
            20 * 60 * 4,
            "t = 20m (Press, Windmill & First Belts)",
            false,
        ),
        (
            45 * 60 * 4,
            "t = 45m (Expanding Line + Focused Users Punch-Through)",
            true,
        ),
        (60 * 60 * 4, "t = 60m (End of Night 1)", false),
    ];

    let mut current_tick: u64 = 0;
    for &(target_tick, label, focus_users) in checkpoints {
        while current_tick < target_tick {
            current_tick += 1;
            let chat_offset = (current_tick / 120) as usize;
            let _ = render_mock_ui(
                &mut terminal,
                &mut overlay,
                current_tick * SIM_TICK_MS,
                chat_offset,
                false,
            )?;
        }
        let chat_offset = (current_tick / 120) as usize;
        let frame = render_mock_ui(
            &mut terminal,
            &mut overlay,
            current_tick * SIM_TICK_MS,
            chat_offset,
            focus_users,
        )?;
        let sim = overlay.sim();
        println!(
            "=== {label} | machines={} | living_props={} | ghosts={} ===",
            sim.world.machines.len(),
            sim.world.living_props.len(),
            sim.world.total_ghosts(),
        );
        println!("{frame}");
    }
    Ok(())
}
