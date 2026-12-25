//! Frozen houseguest v1 (Osaka) — thin adapter around the leaf
//! `dessplay-osaka` crate.
//!
//! All simulation, art, rules, scripts, and behavioral tests live in
//! `dessplay-osaka` so edits to `dessplay` or `dessplay-core` (Isako v2)
//! never recompile Osaka. Only the `Storage` ledger glue and the live-`Ui`
//! stage room builders stay here.

pub use dessplay_osaka::*;

/// Load Osaka's ledger from local SQLite storage: `Ok(None)` when she has
/// never visited.
pub fn load_ledger(storage: &crate::storage::Storage) -> crate::storage::Result<Option<Ledger>> {
    storage
        .setting(LEDGER_KEY)?
        .map(|text| {
            Ledger::from_json(&text).map_err(|e| {
                crate::storage::StorageError::Corrupt(format!("houseguest ledger: {e}"))
            })
        })
        .transpose()
}

/// Save Osaka's ledger to local SQLite storage.
pub fn save_ledger(
    ledger: &Ledger,
    storage: &crate::storage::Storage,
) -> crate::storage::Result<()> {
    storage.set_setting(LEDGER_KEY, Some(&ledger.to_json()))
}

/// Live-`Ui` rooms for `examples/houseguest.rs` and integration tests,
/// re-exporting `dessplay_osaka::stage`'s scene cueing types alongside.
pub mod stage {
    pub use dessplay_osaka::stage::*;

    use crate::config::{Houseguest, HouseguestMode, Settings};
    use crate::ui::app::{Ui, UiSnapshot};
    use dessplay_core::types::UserId;

    /// The real UI with the default layout, idle, and nothing in it.
    pub fn real_ui() -> Ui {
        let mut ui = Ui::with_setup(
            UserId::new("kim"),
            Settings {
                username: Some("kim".into()),
                password: Some("test".into()),
                houseguest_mode: HouseguestMode::Classic,
                houseguest: Houseguest::After(DELAY),
                houseguest_resident: false,
                ..Settings::default()
            },
            vec![],
            false,
        );
        ui.apply_snapshot(UiSnapshot::default());
        ui
    }

    /// The real UI with `n` short chat messages (alternating senders).
    pub fn chatty_ui(n: usize) -> Ui {
        chat_ui((0..n).map(|i| format!("line {i}")))
    }

    /// The stage's room: the real UI with an evening's worth of chat.
    pub fn stage_ui() -> Ui {
        const LINES: [&str; 16] = [
            "is everyone here?",
            "almost, brb",
            "what are we watching",
            "episode four",
            "ok",
            "the cat sat",
            "no spoilers",
            "yes",
            "why is the sky blue",
            "osaka would know",
            "snacks ready",
            "hi all",
            "did you hear that",
            "same",
            "starting soon",
            "wait for me",
        ];
        const PLAYLIST: [&str; 6] = [
            "Azumanga Daioh - 01.mkv",
            "Azumanga Daioh - 02.mkv",
            "Frieren - 12.mkv",
            "Haibane Renmei - 03.mkv",
            "Yotsuba to! - 07.mkv",
            "Mushishi - 05.mkv",
        ];
        room_ui(
            (0..40).map(|i| LINES[i % LINES.len()].to_string()),
            &PLAYLIST,
        )
    }

    fn chat_ui(lines: impl Iterator<Item = String>) -> Ui {
        room_ui(lines, &[])
    }

    fn room_ui(lines: impl Iterator<Item = String>, files: &[&str]) -> Ui {
        use dessplay_core::playlist::NewPlaylistEntry;
        use dessplay_core::state::CrdtState;
        use dessplay_core::types::{ActorId, Ed2kHash, SharedTimestamp};

        let mut ui = real_ui();
        let mut state = CrdtState::new();
        for (i, &file) in files.iter().enumerate() {
            state.push_playlist_entry(
                ActorId::SERVER,
                SharedTimestamp(1 + i as u64),
                NewPlaylistEntry {
                    hash: Ed2kHash([i as u8 + 1; 16]),
                    added_by: UserId::new("kim"),
                    filename: file.into(),
                    size_bytes: 1,
                    duration_millis: None,
                },
            );
        }
        let senders = ["kim", "bob", "ana"];
        let view = dessplay_core::state::StateView {
            playlist: state.view().playlist,
            chat: lines
                .enumerate()
                .map(|(i, text)| dessplay_core::types::ChatMessage {
                    timestamp: SharedTimestamp(1_000 + i as u64 * 60_000),
                    sender: UserId::new(senders[i % 2 + i / 7 % 2]),
                    text,
                })
                .collect(),
            ..Default::default()
        };
        ui.apply_snapshot(UiSnapshot {
            view: std::sync::Arc::new(view),
            ..UiSnapshot::default()
        });
        ui
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::ui::app::{Ui, UiSnapshot};
    use crate::ui::layout::{LayoutBundle, Renderer};
    use tuirealm::ratatui::Terminal;
    use tuirealm::ratatui::backend::TestBackend;
    use tuirealm::ratatui::buffer::Buffer;
    use tuirealm::ratatui::layout::Position;
    use tuirealm::ratatui::style::Color;

    fn real_frame(ui: &mut Ui, width: u16, height: u16) -> (Buffer, IdleView) {
        let mut renderer = Renderer::new(LayoutBundle::builtin().unwrap());
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut view = IdleView::default();
        let completed = terminal
            .draw(|frame| {
                ui.draw_with_renderer(frame, &mut renderer);
                view = ui.idle_view(renderer.image_regions());
            })
            .unwrap();
        (completed.buffer.clone(), view)
    }

    #[test]
    fn ledger_persists_in_local_storage() {
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        assert_eq!(load_ledger(&storage).unwrap(), None, "never visited");
        let ledger = Ledger::new(42);
        save_ledger(&ledger, &storage).unwrap();
        assert_eq!(load_ledger(&storage).unwrap(), Some(ledger));
    }

    #[test]
    fn ledger_does_not_clobber_arrival_setting() {
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let settings = crate::config::Settings {
            houseguest: crate::config::Houseguest::Off,
            ..storage.load_settings().unwrap()
        };
        storage.save_settings(&settings).unwrap();
        let ledger = Ledger::new(7);
        save_ledger(&ledger, &storage).unwrap();
        assert_eq!(
            storage.load_settings().unwrap().houseguest,
            crate::config::Houseguest::Off
        );
        storage.save_settings(&settings).unwrap();
        assert_eq!(load_ledger(&storage).unwrap(), Some(ledger));
    }

    #[test]
    fn a_ledger_under_the_old_key_resets_the_setting() {
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        storage
            .set_setting("houseguest", Some(&Ledger::new(7).to_json()))
            .unwrap();
        assert_eq!(
            storage.load_settings().unwrap().houseguest,
            crate::config::Houseguest::default()
        );
    }

    #[test]
    fn osaka_frozen_theme_matches_live_theme() {
        use crate::ui::theme as live;
        use dessplay_osaka::theme as frozen;

        assert_eq!(frozen::TRUECOLOR_BACKGROUND, live::TRUECOLOR_BACKGROUND);
        assert_eq!(frozen::TRUECOLOR_FOREGROUND, live::TRUECOLOR_FOREGROUND);
        assert_eq!(
            frozen::TRUECOLOR_MUTED_FOREGROUND,
            live::TRUECOLOR_MUTED_FOREGROUND
        );
        for color in [
            Color::Reset,
            Color::Black,
            Color::Red,
            Color::Green,
            Color::Yellow,
            Color::Blue,
            Color::Magenta,
            Color::Cyan,
            Color::Gray,
            Color::DarkGray,
            Color::LightRed,
            Color::LightGreen,
            Color::LightYellow,
            Color::LightBlue,
            Color::LightMagenta,
            Color::LightCyan,
            Color::White,
            Color::Rgb(12, 34, 56),
        ] {
            assert_eq!(frozen::truecolor_rgb(color), live::truecolor_rgb(color));
        }
        for idx in 0..=u8::MAX {
            let color = Color::Indexed(idx);
            assert_eq!(frozen::truecolor_rgb(color), live::truecolor_rgb(color));
        }
    }

    /// The real default layout: scrolled back (PgUp) with two messages
    /// arriving below, the chat reports its accordion with the count and
    /// puts it in `protected`.
    #[test]
    fn the_real_chat_scrolled_back_offers_her_a_spot_on_its_accordion() {
        use tuirealm::event::{Event, Key, KeyEvent, KeyModifiers};
        let chat = |n: usize| {
            let view = dessplay_core::state::StateView {
                chat: (0..n)
                    .map(|i| dessplay_core::types::ChatMessage {
                        timestamp: dessplay_core::types::SharedTimestamp(1_000 + i as u64 * 60_000),
                        sender: dessplay_core::types::UserId::new("kim"),
                        text: format!("line {i}"),
                    })
                    .collect(),
                ..Default::default()
            };
            UiSnapshot {
                view: std::sync::Arc::new(view),
                ..Default::default()
            }
        };
        let mut ui = stage::real_ui();
        ui.apply_snapshot(chat(40));
        let (_, view) = real_frame(&mut ui, 100, 30);
        assert_eq!(view.scrollback, None, "following the newest line");
        ui.handle(Event::Keyboard(KeyEvent {
            code: Key::PageUp,
            modifiers: KeyModifiers::NONE,
        }));
        real_frame(&mut ui, 100, 30);
        ui.apply_snapshot(chat(42));
        let (buf, view) = real_frame(&mut ui, 100, 30);
        let back = view.scrollback.expect("scrolled back");
        assert_eq!(back.unseen, 2);
        assert!(view.chat.contains(back.accordion.as_position()));
        assert!(view.protected.contains(&back.accordion));
        assert_eq!(
            buf.area,
            tuirealm::ratatui::layout::Rect::new(0, 0, 100, 30)
        );
    }

    /// Live-UI smoke check: Osaka arrives and paints over the live default
    /// layout without touching any protected region.
    #[test]
    fn osaka_paints_cleanly_on_the_live_default_layout() {
        let mut ui = stage::stage_ui();
        let (real, view) = real_frame(&mut ui, 100, 30);
        let mut guest = Guest::new(7);
        guest.cue(stage::Scene::Arrive);
        let mut buf = real.clone();
        guest.paint(&mut buf, &view, 0);
        guest.advance(1_000);
        buf = real.clone();
        guest.paint(&mut buf, &view, 1_000);
        assert_ne!(buf, real, "Osaka should paint onto the live frame");
        for rect in &view.protected {
            for y in rect.top()..rect.bottom() {
                for x in rect.left()..rect.right() {
                    assert_eq!(
                        buf[Position::new(x, y)],
                        real[Position::new(x, y)],
                        "protected cell ({x}, {y}) modified"
                    );
                }
            }
        }
    }
}
