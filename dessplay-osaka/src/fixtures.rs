//! Frozen `(Buffer, IdleView)` fixtures of `dessplay`'s default layout,
//! captured from the live `Ui` (`dessplay-osaka/testdata/fixtures.ron`),
//! plus parametric empty-layout and chat-overlay helpers so Osaka's
//! 43k-line behavioral suite runs completely independently of `dessplay`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use tuirealm::ratatui::buffer::Buffer;
use tuirealm::ratatui::layout::Rect;
use tuirealm::ratatui::style::{Color, Modifier, Style};
use tuirealm::ratatui::widgets::{Block, Widget};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::idle::{ChatMark, IdleView};
use crate::room::Nook;
use crate::stage::DELAY;

const RAW_FIXTURES: &str = include_str!("../testdata/fixtures.ron");

#[derive(Deserialize)]
struct FixtureBook {
    frames: BTreeMap<String, FixtureFrame>,
}

#[derive(Deserialize)]
struct FixtureFrame {
    width: u16,
    height: u16,
    runs: Vec<FixtureRun>,
    view: FixtureView,
}

#[derive(Deserialize)]
struct FixtureRun {
    x: u16,
    y: u16,
    text: String,
    #[serde(default)]
    fg: SerialColor,
    #[serde(default)]
    bg: SerialColor,
    #[serde(default)]
    mods: u16,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
enum SerialColor {
    #[default]
    Reset,
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    White,
    Rgb(u8, u8, u8),
    Indexed(u8),
}

impl From<SerialColor> for Color {
    fn from(c: SerialColor) -> Self {
        match c {
            SerialColor::Reset => Self::Reset,
            SerialColor::Black => Self::Black,
            SerialColor::Red => Self::Red,
            SerialColor::Green => Self::Green,
            SerialColor::Yellow => Self::Yellow,
            SerialColor::Blue => Self::Blue,
            SerialColor::Magenta => Self::Magenta,
            SerialColor::Cyan => Self::Cyan,
            SerialColor::Gray => Self::Gray,
            SerialColor::DarkGray => Self::DarkGray,
            SerialColor::LightRed => Self::LightRed,
            SerialColor::LightGreen => Self::LightGreen,
            SerialColor::LightYellow => Self::LightYellow,
            SerialColor::LightBlue => Self::LightBlue,
            SerialColor::LightMagenta => Self::LightMagenta,
            SerialColor::LightCyan => Self::LightCyan,
            SerialColor::White => Self::White,
            SerialColor::Rgb(r, g, b) => Self::Rgb(r, g, b),
            SerialColor::Indexed(i) => Self::Indexed(i),
        }
    }
}

#[derive(Deserialize)]
struct FixtureView {
    delay_ms: Option<u64>,
    resident: bool,
    focus: Option<(u16, u16, u16, u16)>,
    chat_synced: usize,
    chat_asks: bool,
    chat: (u16, u16, u16, u16),
    protected: Vec<(u16, u16, u16, u16)>,
    nooks: Vec<(String, (u16, u16, u16, u16))>,
    truecolor: bool,
}

fn rect((x, y, width, height): (u16, u16, u16, u16)) -> Rect {
    Rect::new(x, y, width, height)
}

fn parse_nook(name: &str) -> Nook {
    match name {
        "List" => Nook::List,
        "Users" => Nook::Users,
        "Playlist" => Nook::Playlist,
        other => panic!("unknown nook in fixture: {other}"),
    }
}

fn book() -> &'static FixtureBook {
    static BOOK: OnceLock<FixtureBook> = OnceLock::new();
    BOOK.get_or_init(|| ron::from_str(RAW_FIXTURES).expect("valid fixtures.ron"))
}

fn materialize(f: &FixtureFrame) -> (Buffer, IdleView) {
    let mut buf = Buffer::empty(Rect::new(0, 0, f.width, f.height));
    for run in &f.runs {
        let style = Style::new()
            .fg(Color::from(run.fg))
            .bg(Color::from(run.bg))
            .add_modifier(Modifier::from_bits_truncate(run.mods));
        let mut x = run.x;
        for ch in run.text.chars() {
            if x >= f.width {
                break;
            }
            let w = ch.width().unwrap_or(1).max(1) as u16;
            if let Some(cell) = buf.cell_mut((x, run.y)) {
                cell.set_char(ch);
                cell.set_style(style);
            }
            // Match ratatui's wide-glyph continuation cell (blank symbol, same style).
            if w > 1
                && x + 1 < f.width
                && let Some(cell) = buf.cell_mut((x + 1, run.y))
            {
                cell.set_symbol(" ");
                cell.set_style(style);
            }
            x += w;
        }
    }
    let view = IdleView {
        delay: f.view.delay_ms.map(Duration::from_millis),
        busy: None,
        resident: f.view.resident,
        focus: f.view.focus.map(rect),
        chat_mark: ChatMark {
            synced: f.view.chat_synced,
            synced_asks: f.view.chat_asks,
            ..ChatMark::default()
        },
        chat: rect(f.view.chat),
        scrollback: None,
        protected: f.view.protected.iter().copied().map(rect).collect(),
        nooks: f
            .view
            .nooks
            .iter()
            .map(|(n, r)| (parse_nook(n), rect(*r)))
            .collect(),
        truecolor: f.view.truecolor,
    };
    (buf, view)
}

/// A stand-in for `dessplay::ui::app::Ui` backed by frozen layout fixtures.
pub(crate) enum FixtureUi {
    Real,
    Stage,
    Fuller,
    Chatty(usize),
    CustomChat(Vec<String>),
}

pub(crate) fn real_ui() -> FixtureUi {
    FixtureUi::Real
}

pub(crate) fn stage_ui() -> FixtureUi {
    FixtureUi::Stage
}

pub(crate) fn fuller_ui() -> FixtureUi {
    FixtureUi::Fuller
}

pub(crate) fn chatty_ui(n: usize) -> FixtureUi {
    FixtureUi::Chatty(n)
}

pub(crate) fn chat_ui(lines: impl Iterator<Item = String>) -> FixtureUi {
    FixtureUi::CustomChat(lines.collect())
}

pub(crate) fn real_frame(ui: &mut FixtureUi, width: u16, height: u16) -> (Buffer, IdleView) {
    let book = book();
    match ui {
        FixtureUi::Real => {
            let key = format!("real:{width}x{height}");
            if let Some(frame) = book.frames.get(&key) {
                materialize(frame)
            } else {
                synthesize_empty(width, height)
            }
        }
        FixtureUi::Stage => {
            let key = format!("stage:{width}x{height}");
            let frame = book
                .frames
                .get(&key)
                .unwrap_or_else(|| panic!("missing frozen fixture {key}"));
            materialize(frame)
        }
        FixtureUi::Fuller => {
            let key = format!("fuller:{width}x{height}");
            let frame = book
                .frames
                .get(&key)
                .unwrap_or_else(|| panic!("missing frozen fixture {key}"));
            materialize(frame)
        }
        FixtureUi::Chatty(n) => {
            let key = format!("chatty{n}:{width}x{height}");
            if let Some(frame) = book.frames.get(&key) {
                materialize(frame)
            } else {
                let lines: Vec<String> = (0..*n).map(|i| format!("line {i}")).collect();
                overlay_chat(width, height, &lines)
            }
        }
        FixtureUi::CustomChat(lines) => {
            // Fast path for the CJK wide-glyph test at 100x30.
            if width == 100
                && height == 30
                && lines.first().map(String::as_str) == Some("葬送のフリーレン 12話")
                && let Some(frame) = book.frames.get("cjk:100x30")
            {
                return materialize(frame);
            }
            overlay_chat(width, height, lines)
        }
    }
}

/// Parametric empty default layout matching `LayoutBundle::builtin()` for
/// arbitrary `(width, height)` (used by `tests/away.rs`'s `short_terminal`
/// proptest over widths `80..=129` and heights `18, 19, 20, 22`).
fn synthesize_empty(width: u16, height: u16) -> (Buffer, IdleView) {
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    let panes_h = height.saturating_sub(5);
    let left_w = width.div_ceil(2);
    let right_w = width - left_w;

    let chat_log_h = panes_h.saturating_sub(3);
    let chat_rect = Rect::new(0, 0, left_w, panes_h);
    let chat_log = Rect::new(0, 0, left_w, chat_log_h);
    let chat_input = Rect::new(0, chat_log_h, left_w, 3);

    // 34% / 33% / 33% right-column split matching taffy's rounding.
    let y1 = (f64::from(panes_h) * 0.34).round() as u16;
    let y2 = (f64::from(panes_h) * 0.67).round() as u16;
    let list_rect = Rect::new(left_w, 0, right_w, y1);
    let users_rect = Rect::new(left_w, y1, right_w, y2.saturating_sub(y1));
    let playlist_rect = Rect::new(left_w, y2, right_w, panes_h.saturating_sub(y2));

    let health_y = panes_h;
    let status_rect = Rect::new(0, panes_h + 1, width, 3);
    let keybar_rect = Rect::new(0, panes_h + 4, width, 1);

    let focused = Style::new().fg(Color::Yellow);
    let unfocused = Style::new().fg(Color::DarkGray);

    Block::bordered()
        .title("Chat")
        .border_style(focused)
        .render(chat_log, &mut buf);
    Block::bordered()
        .border_style(focused)
        .render(chat_input, &mut buf);
    Block::bordered()
        .title("The List · Recent · All")
        .border_style(unfocused)
        .render(list_rect, &mut buf);
    Block::bordered()
        .title("Users")
        .border_style(unfocused)
        .render(users_rect, &mut buf);
    Block::bordered()
        .title("Playlist")
        .border_style(unfocused)
        .render(playlist_rect, &mut buf);

    if playlist_rect.height > 2 && playlist_rect.width > 4 {
        let inner_w = usize::from(playlist_rect.width - 2);
        buf.set_stringn(
            playlist_rect.x + 1,
            playlist_rect.y + 1,
            "  [Add File]",
            inner_w,
            Style::new(),
        );
        if playlist_rect.height > 3 {
            buf.set_stringn(
                playlist_rect.x + 1,
                playlist_rect.y + 2,
                "  [Add Series]",
                inner_w,
                Style::new(),
            );
        }
    }

    let health = "link: connecting…";
    let health_w = health.width() as u16;
    if width >= health_w {
        buf.set_string(
            width - health_w,
            health_y,
            health,
            Style::new().fg(Color::DarkGray),
        );
    }

    for x in 0..width {
        if let Some(cell) = buf.cell_mut((x, status_rect.y)) {
            cell.set_char('─');
            cell.set_style(unfocused);
        }
    }

    let view = IdleView {
        delay: Some(DELAY),
        busy: None,
        resident: false,
        focus: None,
        chat_mark: ChatMark::default(),
        chat: chat_rect,
        scrollback: None,
        protected: vec![chat_input, status_rect, keybar_rect],
        nooks: vec![
            (Nook::List, list_rect),
            (Nook::Users, users_rect),
            (Nook::Playlist, playlist_rect),
        ],
        truecolor: false,
    };
    (buf, view)
}

/// Overlay bottom-aligned chat messages onto the frozen empty layout at
/// `(width, height)` for dynamic `chat_ui(lines)` tests.
fn overlay_chat(width: u16, height: u16, lines: &[String]) -> (Buffer, IdleView) {
    let key = format!("real:{width}x{height}");
    let (mut buf, mut view) = book()
        .frames
        .get(&key)
        .map(materialize)
        .unwrap_or_else(|| synthesize_empty(width, height));

    let senders = ["kim", "bob", "ana"];
    let log_x = view.chat.x + 1;
    let log_w = usize::from(view.chat.width.saturating_sub(2));
    // Chat log sits above the 3-row input box, inside its own 1-cell border.
    let log_top = view.chat.y + 1;
    let log_bottom = view.chat.bottom().saturating_sub(4);
    let visible = usize::from(log_bottom.saturating_sub(log_top));

    if visible > 0 && log_w > 0 && !lines.is_empty() {
        let start = lines.len().saturating_sub(visible);
        let shown = &lines[start..];
        let first_y = log_bottom - shown.len() as u16;
        for (offset, text) in shown.iter().enumerate() {
            let idx = start + offset;
            let sender = senders[idx % 2 + idx / 7 % 2];
            let mins = idx % 60;
            let hours = (idx / 60) % 24;
            let row = format!("{hours:02}:{mins:02} {sender}: {text}");
            let y = first_y + offset as u16;
            buf.set_stringn(log_x, y, &row, log_w, Style::new());
        }
        // Protect the newest message row, matching Ui::idle_view.
        let newest = Rect::new(log_x, log_bottom - 1, view.chat.width.saturating_sub(2), 1);
        view.protected.push(newest);
    }

    view.chat_mark.synced = lines.len();
    view.chat_mark.synced_asks = lines.last().is_some_and(|l| crate::idle::asks(l));
    (buf, view)
}
