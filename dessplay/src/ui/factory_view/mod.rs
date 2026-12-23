//! Post-render terminal overlay for Houseguest v2 ("Isako's Workshop").
//!
//! Owned by the shell loop (`ui/shell.rs`) alongside frozen v1 Osaka. Reads
//! the rendered frame buffer + a read-only [`FactoryView`] summary, advances
//! the headless [`FactorySim`] at `4 Hz` (`250 ms/tick`) when active, paints
//! onto the right-column canvas (`series ∪ users ∪ playlist`) with per-pane
//! focus punch-through, and applies non-destructive bedrock-slate depletion to
//! mined cells in the upper third of chat.

mod chat_fx;
mod render;

use std::time::Duration;

use tuirealm::ratatui::buffer::Buffer;
use tuirealm::ratatui::layout::Rect;

use crate::config::HouseguestMode;
use crate::factory::catalog::Catalog;
use crate::factory::{FactorySim, SIM_TICK_MS, SimInput, SimOutput};

/// SQLite `settings` KV key used to persist Houseguest v2's state (zero schema
/// migration, mirroring v1's `"houseguest_ledger"`).
pub const FACTORY_STATE_KEY: &str = "factory_state";

/// Periodic dirty-save interval (60 seconds).
const SAVE_INTERVAL_MS: u64 = 60_000;

/// Minimum right-column viewport dimensions required to paint the workshop.
const MIN_CANVAS_W: u16 = 20;
const MIN_CANVAS_H: u16 = 10;

/// Read-only snapshot of the terminal frame and client state fed to
/// [`FactoryOverlay::paint`] after `Ui::draw_with_renderer`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FactoryView {
    /// Active houseguest mode (`FactoryOnPlay` or `FactoryAlways`).
    pub mode: HouseguestMode,
    /// True iff synced playback is running and this client holds the file.
    pub playing: bool,
    /// True when any modal, layout tools, hashing, or Nyaa overlay is open.
    pub suppressed: bool,
    /// Right-column workshop canvas (`series ∪ users ∪ playlist`).
    pub canvas: Rect,
    /// If the user tabbed into a right-column pane (`Series | Users | Playlist`),
    /// its exact rectangle is punched out and left 100% untouched.
    pub focus_punch: Option<Rect>,
    /// Chat pane outer rectangle (for non-destructive upper-third mining).
    pub chat: Rect,
    /// True while chat mining & dimming must pause (focus on chat, held
    /// selection, scrolled back, or active chat search).
    pub chat_mining_paused: bool,
    /// Screen rects inside chat that mining/dimming must skip (inline images
    /// + unrevealed spoilers).
    pub chat_skip_rects: Vec<Rect>,
    /// Whether the terminal supports 24-bit `TrueColor`.
    pub truecolor: bool,
}

impl FactoryView {
    /// Whether the workshop overlay should actively tick and render this frame.
    pub fn is_active(&self) -> bool {
        if self.suppressed || self.canvas.width < MIN_CANVAS_W || self.canvas.height < MIN_CANVAS_H
        {
            return false;
        }
        match self.mode {
            HouseguestMode::FactoryAlways => true,
            HouseguestMode::FactoryOnPlay => self.playing,
            HouseguestMode::Off | HouseguestMode::Classic => false,
        }
    }
}

/// Shell-owned overlay wrapper driving [`FactorySim`] and painting onto the
/// terminal buffer.
#[derive(Debug)]
pub struct FactoryOverlay {
    sim: FactorySim,
    last_output: Option<SimOutput>,
    last_step_ms: Option<u64>,
    last_save_ms: u64,
    dirty_for_save: bool,
    keep_unsaved: bool,
}

impl FactoryOverlay {
    /// Start a fresh Day-1 workshop with the given deterministic RNG seed.
    pub fn new(seed: u64) -> Option<Self> {
        let sim = match FactorySim::new(seed, 48, 24) {
            Ok(sim) => sim,
            Err(error) => {
                tracing::error!(%error, "loading houseguest v2 catalog");
                return None;
            }
        };
        Some(Self {
            sim,
            last_output: None,
            last_step_ms: None,
            last_save_ms: 0,
            dirty_for_save: false,
            keep_unsaved: false,
        })
    }

    /// Restore a saved workshop from a base64-encoded postcard blob.
    pub fn restore(encoded: &str) -> Result<Self, String> {
        let catalog = Catalog::load_default().map_err(|e| e.to_string())?;
        let sim = FactorySim::restore_base64(encoded, catalog).map_err(|e| e.to_string())?;
        Ok(Self {
            sim,
            last_output: None,
            last_step_ms: None,
            last_save_ms: 0,
            dirty_for_save: false,
            keep_unsaved: false,
        })
    }

    /// Mark this session read-only on disk (used when a stored save failed to
    /// parse so we never overwrite a corrupt or newer save).
    pub fn keep_unsaved(&mut self) {
        self.keep_unsaved = true;
    }

    /// Read-only access to the underlying headless simulation.
    pub fn sim(&self) -> &FactorySim {
        &self.sim
    }

    /// Adaptive wake cadence for `shell.rs`: `None` (0 Hz) when paused/hidden,
    /// otherwise remaining time until the next `250 ms` (`4 Hz`) tick.
    pub fn next_tick(&self, now: u64, active: bool) -> Option<Duration> {
        if !active {
            return None;
        }
        let elapsed = self
            .last_step_ms
            .map_or(SIM_TICK_MS, |prev| now.saturating_sub(prev));
        let wait_ms = SIM_TICK_MS.saturating_sub(elapsed).max(1);
        Some(Duration::from_millis(wait_ms))
    }

    /// Report whether a `4 Hz` tick is due so `shell.rs` triggers a frame draw.
    pub fn advance(&mut self, now: u64, active: bool) -> bool {
        if !active {
            self.last_step_ms = None;
            return false;
        }
        match self.last_step_ms {
            None => true,
            Some(prev) => now.saturating_sub(prev) >= SIM_TICK_MS,
        }
    }

    /// Step the simulation (when active) and paint the workshop + non-destructive
    /// chat depletion onto `buf`.
    pub fn paint(&mut self, buf: &mut Buffer, view: &FactoryView, now: u64) {
        let active = view.is_active();
        if !active {
            self.last_step_ms = None;
            let _ = self.sim.step(&SimInput {
                viewport: (view.canvas.width, view.canvas.height),
                now_ms: now,
                chat_rows: Vec::new(),
                active: false,
            });
            return;
        }

        let chat_band = chat_fx::upper_third_inner(view.chat);
        let chat_rows = if view.chat_mining_paused {
            Vec::new()
        } else {
            chat_fx::scan_upper_third(buf, chat_band, &view.chat_skip_rects)
        };

        let out = self.sim.step(&SimInput {
            viewport: (view.canvas.width, view.canvas.height),
            now_ms: now,
            chat_rows,
            active: true,
        });
        if out.dirty {
            self.last_step_ms = Some(now);
            self.dirty_for_save = true;
            if self.last_save_ms == 0 {
                self.last_save_ms = now;
            }
        } else if self.last_step_ms.is_none() {
            self.last_step_ms = Some(now);
        }

        render::paint_workshop(
            buf,
            &self.sim,
            &out,
            view.canvas,
            view.focus_punch,
            view.truecolor,
        );

        if !view.chat_mining_paused {
            chat_fx::apply_chat_depletion(
                buf,
                chat_band,
                &out.depleted_chat_masks,
                &out.fx,
                &view.chat_skip_rects,
                view.truecolor,
            );
        }

        self.last_output = Some(out);
    }

    /// Periodically yield a serialized save blob (every 60s while dirty).
    pub fn state_to_save(&mut self, now: u64) -> Option<String> {
        if self.keep_unsaved || !self.dirty_for_save {
            return None;
        }
        if now.saturating_sub(self.last_save_ms) < SAVE_INTERVAL_MS {
            return None;
        }
        match self.sim.save_base64() {
            Ok(blob) => {
                self.last_save_ms = now;
                self.dirty_for_save = false;
                Some(blob)
            }
            Err(error) => {
                tracing::error!(%error, "encoding houseguest v2 state");
                None
            }
        }
    }

    /// Final save flush on clean UI loop exit.
    pub fn final_state(&mut self) -> Option<String> {
        if self.keep_unsaved || !self.dirty_for_save {
            return None;
        }
        match self.sim.save_base64() {
            Ok(blob) => {
                self.dirty_for_save = false;
                Some(blob)
            }
            Err(error) => {
                tracing::error!(%error, "encoding houseguest v2 state at exit");
                None
            }
        }
    }
}

/// Union of non-empty right-column panes (`series ∪ users ∪ playlist`).
pub(crate) fn union_rects(rects: &[Rect]) -> Rect {
    let mut non_empty = rects.iter().copied().filter(|r| !r.is_empty());
    let Some(first) = non_empty.next() else {
        return Rect::default();
    };
    non_empty.fold(first, Rect::union)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use tuirealm::ratatui::style::Style;

    fn sample_buffer() -> (Buffer, Rect, Rect, Rect) {
        let total = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(total);
        let chat = Rect::new(0, 0, 48, 28);
        let series = Rect::new(48, 0, 52, 10);
        let users = Rect::new(48, 10, 52, 8);
        let playlist = Rect::new(48, 18, 52, 10);
        let canvas = union_rects(&[series, users, playlist]);

        // Populate recognizable sentinel text in chat and users pane.
        let chat_lines = [
            "kim: episode 03 is 1080p WHAT?!",
            "nero: iron copper coal stone!",
            "baughn: build the smelter now!",
            "quickshot: lol nice transition",
        ];
        for (i, line) in chat_lines.iter().enumerate() {
            buf.set_string(chat.x + 1, chat.y + 1 + i as u16, line, Style::default());
        }
        for y in users.top()..users.bottom() {
            buf.set_string(
                users.x,
                y,
                format!("USERS_SENTINEL_ROW_{y:02}_DO_NOT_TOUCH"),
                Style::default(),
            );
        }
        (buf, chat, canvas, users)
    }

    #[test]
    fn focus_punch_through_leaves_focused_pane_byte_identical() {
        let (mut buf, chat, canvas, users) = sample_buffer();
        let before_users: Vec<_> = (users.top()..users.bottom())
            .flat_map(|y| (users.left()..users.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf.cell((x, y)).unwrap().clone())
            .collect();

        let mut overlay = FactoryOverlay::new(42).unwrap();
        let view = FactoryView {
            mode: HouseguestMode::FactoryAlways,
            playing: true,
            suppressed: false,
            canvas,
            focus_punch: Some(users),
            chat,
            chat_mining_paused: false,
            chat_skip_rects: Vec::new(),
            truecolor: true,
        };
        for step in 0..8u64 {
            overlay.paint(&mut buf, &view, step * SIM_TICK_MS);
        }

        let after_users: Vec<_> = (users.top()..users.bottom())
            .flat_map(|y| (users.left()..users.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf.cell((x, y)).unwrap().clone())
            .collect();
        assert_eq!(
            before_users, after_users,
            "focused pane cells must remain byte-identical under punch-through"
        );
    }

    #[test]
    fn chat_depletion_preserves_every_original_character() {
        let (mut buf, chat, canvas, _) = sample_buffer();
        let band = chat_fx::upper_third_inner(chat);
        let original_symbols: Vec<String> = (band.top()..band.bottom())
            .flat_map(|y| (band.left()..band.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf.cell((x, y)).unwrap().symbol().to_owned())
            .collect();

        let mut overlay = FactoryOverlay::new(7).unwrap();
        let view = FactoryView {
            mode: HouseguestMode::FactoryAlways,
            playing: true,
            suppressed: false,
            canvas,
            focus_punch: None,
            chat,
            chat_mining_paused: false,
            chat_skip_rects: Vec::new(),
            truecolor: true,
        };
        for step in 0..80u64 {
            overlay.paint(&mut buf, &view, step * SIM_TICK_MS);
        }

        let after_symbols: Vec<String> = (band.top()..band.bottom())
            .flat_map(|y| (band.left()..band.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf.cell((x, y)).unwrap().symbol().to_owned())
            .collect();
        assert_eq!(
            original_symbols, after_symbols,
            "chat mining must never erase or overwrite original chat characters"
        );
    }

    #[test]
    fn factory_on_play_stays_hidden_when_paused() {
        let (mut buf, chat, canvas, _) = sample_buffer();
        let before = buf.clone();
        let mut overlay = FactoryOverlay::new(9).unwrap();
        let view = FactoryView {
            mode: HouseguestMode::FactoryOnPlay,
            playing: false,
            suppressed: false,
            canvas,
            focus_punch: None,
            chat,
            chat_mining_paused: false,
            chat_skip_rects: Vec::new(),
            truecolor: true,
        };
        assert!(!view.is_active());
        assert!(overlay.next_tick(0, view.is_active()).is_none());
        assert!(!overlay.advance(1000, view.is_active()));
        overlay.paint(&mut buf, &view, 1000);
        assert_eq!(buf, before, "paused FactoryOnPlay must not paint anything");
        assert_eq!(overlay.sim().world.tick, 0, "paused sim must not advance");
    }

    #[test]
    fn limited_color_depth_renders_without_panicking() {
        let (mut buf, chat, canvas, _) = sample_buffer();
        let mut overlay = FactoryOverlay::new(11).unwrap();
        let view = FactoryView {
            mode: HouseguestMode::FactoryAlways,
            playing: true,
            suppressed: false,
            canvas,
            focus_punch: None,
            chat,
            chat_mining_paused: false,
            chat_skip_rects: Vec::new(),
            truecolor: false,
        };
        for step in 0..16u64 {
            overlay.paint(&mut buf, &view, step * SIM_TICK_MS);
        }
        assert!(overlay.sim().world.tick > 0);
    }
}
