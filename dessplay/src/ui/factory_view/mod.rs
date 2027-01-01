//! Post-render terminal overlay for Houseguest v2 ("Isako's Workshop").
//!
//! Owned by the shell loop (`ui/shell.rs`) alongside frozen v1 Osaka. Reads
//! the rendered frame buffer + a read-only [`FactoryView`] summary, advances
//! the headless [`FactorySim`] at `4 Hz` (`250 ms/tick`) when active, paints
//! onto the right-column canvas (`series ∪ users ∪ playlist`) with per-pane
//! focus punch-through, and applies non-destructive bedrock-slate depletion to
//! mined cells in the upper third of chat.

mod chat_fx;
mod inspect;
mod living_gfx;
mod render;

pub use living_gfx::export_sanctum_preview_png;

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dessplay_core::types::UserId;
use serde::{Deserialize, Serialize};
use tuirealm::ratatui::buffer::Buffer;
use tuirealm::ratatui::layout::Rect;

use crate::config::HouseguestMode;
use crate::factory::brain::WorkerKind;
use crate::factory::catalog::Catalog;
use crate::factory::depot::{
    FactoryDepotManifest as LocalManifest, RemoteSyncSnapshot, RoleClaim as LocalRoleClaim,
};
use crate::factory::persist::DepotCounter as LocalDepotCounter;
use crate::factory::trace::RawTraceChunk;
use crate::factory::{FactorySim, PersistError, SIM_TICK_MS, SimInput, SimOutput};

/// SQLite `settings` KV key used to persist Houseguest v2's state (zero schema
/// migration, mirroring v1's `"houseguest_ledger"`).
pub const FACTORY_STATE_KEY: &str = "factory_state";

/// Periodic dirty-save interval (60 seconds).
const SAVE_INTERVAL_MS: u64 = 60_000;

/// Periodic time-advancement sync cadence when CRDT/presence fields haven't
/// changed (15s keeps role staleness & surplus shipping responsive without
/// spamming `TraceDelta::RemoteSync`).
const REMOTE_SYNC_REFRESH_MS: u64 = 15_000;

/// On-disk envelope written by `dessplay --fetch-trace` and consumed by
/// `examples/factory_replay.rs` (`postcard`-encoded).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceFile {
    /// Target username whose trace chunks were fetched.
    pub target: String,
    /// Ordered sequence of deflated trace batches from the rendezvous ring.
    pub chunks: Vec<RawTraceChunk>,
}

/// Convert a wire [`dessplay_core::FactoryDepotManifest`] into the factory
/// kernel's 1:1 mirror [`LocalManifest`].
pub fn manifest_from_wire(wire: &dessplay_core::FactoryDepotManifest) -> LocalManifest {
    LocalManifest {
        tech_tier: wire.tech_tier,
        last_active_sec: wire.last_active_sec,
        vault: wire
            .vault
            .iter()
            .map(|(slug, c)| {
                (
                    slug.clone(),
                    LocalDepotCounter {
                        exported: c.exported,
                        imported: c.imported,
                    },
                )
            })
            .collect(),
        wanted: wire.wanted.clone(),
        shipped_to: wire
            .shipped_to
            .iter()
            .map(|((user, slug), &count)| ((user.0.clone(), slug.clone()), count))
            .collect(),
        received_from: wire
            .received_from
            .iter()
            .map(|((user, slug), &count)| ((user.0.clone(), slug.clone()), count))
            .collect(),
        relay_contrib: wire.relay_contrib.clone(),
        role_claim: wire.role_claim.as_ref().map(|rc| LocalRoleClaim {
            item_slug: rc.item_slug.clone(),
            has_running_line: rc.has_running_line,
            bid_bucket: rc.bid_bucket,
            claimed_since_sec: rc.claimed_since_sec,
        }),
    }
}

/// Convert the factory kernel's [`LocalManifest`] into the wire CRDT
/// [`dessplay_core::FactoryDepotManifest`].
pub fn manifest_to_wire(local: &LocalManifest) -> dessplay_core::FactoryDepotManifest {
    dessplay_core::FactoryDepotManifest {
        tech_tier: local.tech_tier,
        last_active_sec: local.last_active_sec,
        vault: local
            .vault
            .iter()
            .map(|(slug, c)| {
                (
                    slug.clone(),
                    dessplay_core::DepotCounter {
                        exported: c.exported,
                        imported: c.imported,
                    },
                )
            })
            .collect(),
        wanted: local.wanted.clone(),
        shipped_to: local
            .shipped_to
            .iter()
            .map(|((user, slug), &count)| ((UserId::new(user), slug.clone()), count))
            .collect(),
        received_from: local
            .received_from
            .iter()
            .map(|((user, slug), &count)| ((UserId::new(user), slug.clone()), count))
            .collect(),
        relay_contrib: local.relay_contrib.clone(),
        role_claim: local
            .role_claim
            .as_ref()
            .map(|rc| dessplay_core::RoleClaim {
                item_slug: rc.item_slug.clone(),
                has_running_line: rc.has_running_line,
                bid_bucket: rc.bid_bucket,
                claimed_since_sec: rc.claimed_since_sec,
            }),
    }
}

/// Render any headless [`FactorySim`] snapshot directly onto `buf` without
/// stepping it (used by `examples/factory_replay.rs` for time-travel viewing).
pub fn render_sim_frame(
    buf: &mut Buffer,
    sim: &FactorySim,
    canvas: Rect,
    focus_punch: Option<Rect>,
    truecolor: bool,
) {
    let out = sim.snapshot_view();
    render::paint_workshop(
        buf,
        sim,
        &out,
        canvas,
        focus_punch,
        truecolor,
        false,
        false,
        false,
        None,
    );
}

/// Comparison key for [`RemoteSyncSnapshot`] excluding `shared_now_sec`, so
/// unchanged remote state doesn't spam `TraceDelta::RemoteSync` every frame.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoteSyncKey {
    self_user: String,
    sync_adopted: bool,
    present_peers: std::collections::BTreeSet<String>,
    manifests: BTreeMap<String, LocalManifest>,
}

impl RemoteSyncKey {
    fn from_snapshot(s: &RemoteSyncSnapshot) -> Self {
        Self {
            self_user: s.self_user.clone(),
            sync_adopted: s.sync_adopted,
            present_peers: s.present_peers.clone(),
            manifests: s.manifests.clone(),
        }
    }
}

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

/// Current Unix epoch time in milliseconds (sampled once per overlay session
/// so trace timestamps are real Unix epoch ms while step deltas stay monotonic).
fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Typed error returned by [`FactoryOverlay::restore`], preserving the
/// distinction between newer/unreadable saves (which must stay `keep_unsaved`)
/// and obsolete pre-upgrade saves (which recover into a fresh writable workshop).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreError {
    /// Embedded workshop catalog failed to load.
    Catalog(String),
    /// Persisted `"factory_state"` blob failed validation or decoding.
    Persist(PersistError),
}

impl RestoreError {
    /// Whether the existing stored `"factory_state"` blob should be preserved
    /// untouched (`keep_unsaved = true`) rather than replaced by a fresh save.
    pub fn should_preserve_existing_save(&self) -> bool {
        match self {
            Self::Catalog(_) => true,
            Self::Persist(err) => err.should_preserve_existing_save(),
        }
    }
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Catalog(msg) => f.write_str(msg),
            Self::Persist(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for RestoreError {}

/// Shell-owned overlay wrapper driving [`FactorySim`] and painting onto the
/// terminal buffer.
#[derive(Debug)]
pub struct FactoryOverlay {
    sim: FactorySim,
    last_output: Option<SimOutput>,
    last_step_ms: Option<u64>,
    last_save_ms: u64,
    dirty_for_save: bool,
    force_save: bool,
    keep_unsaved: bool,
    last_remote_key: Option<RemoteSyncKey>,
    last_remote_apply_ms: u64,
    /// Unix epoch ms sampled once at overlay construction.
    wall_origin_ms: u64,
    /// First monotonic `now` value observed from `shell.rs` (anchored so
    /// switching to Isako mid-session doesn't jump timestamps forward).
    monotonic_origin_ms: Option<u64>,
    /// Last workshop X position of Isako (drives upright left/right facing).
    last_isako_x: Option<u16>,
    /// Whether Isako is currently facing left (`─▜`) vs right (`▛─`).
    isako_facing_left: bool,
    /// Single-canvas opaque `easel` Living Space compositor (Kitty/iTerm2 truecolor).
    living_gfx: living_gfx::LivingCompositor,
    /// True after an explicit user workshop reset until `UiSnapshot`'s CRDT
    /// `factory_depot[self_user]` reflects the cleared default manifest, so
    /// stale pre-reset frames never resurrect old Vault stock via `merge_monotonic`.
    awaiting_remote_reset: bool,
    /// Latest hovered terminal cell inside the workshop canvas (cleared when
    /// pointer leaves the canvas, window loses focus, or overlay is inactive).
    hover_pos: Option<(u16, u16)>,
    /// Last painted right-column canvas rect, used to gate mouse-hover redraws
    /// so pointer movement over chat never triggers unnecessary repaints.
    last_canvas: Rect,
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
            force_save: false,
            keep_unsaved: false,
            last_remote_key: None,
            last_remote_apply_ms: 0,
            wall_origin_ms: current_unix_ms(),
            monotonic_origin_ms: None,
            last_isako_x: None,
            isako_facing_left: false,
            living_gfx: living_gfx::LivingCompositor::default(),
            awaiting_remote_reset: false,
            hover_pos: None,
            last_canvas: Rect::default(),
        })
    }

    /// Restore a saved workshop from a base64-encoded save blob.
    pub fn restore(encoded: &str) -> Result<Self, RestoreError> {
        let catalog = Catalog::load_default().map_err(|e| RestoreError::Catalog(e.to_string()))?;
        let sim = FactorySim::restore_base64(encoded, catalog).map_err(RestoreError::Persist)?;
        Ok(Self {
            sim,
            last_output: None,
            last_step_ms: None,
            last_save_ms: 0,
            dirty_for_save: false,
            force_save: false,
            keep_unsaved: false,
            last_remote_key: None,
            last_remote_apply_ms: 0,
            wall_origin_ms: current_unix_ms(),
            monotonic_origin_ms: None,
            last_isako_x: None,
            isako_facing_left: false,
            living_gfx: living_gfx::LivingCompositor::default(),
            awaiting_remote_reset: false,
            hover_pos: None,
            last_canvas: Rect::default(),
        })
    }

    /// Replace the active simulation with a fresh Day-1 workshop in place,
    /// preserving the terminal image picker and guarding against stale
    /// pre-reset CRDT `factory_depot[self_user]` snapshots.
    pub fn reset(&mut self, seed: u64) {
        let (w, h) = (self.sim.world.width, self.sim.world.height);
        match FactorySim::new(seed, w, h) {
            Ok(sim) => {
                self.sim = sim;
                self.last_output = None;
                self.last_step_ms = None;
                self.last_save_ms = 0;
                self.dirty_for_save = false;
                self.force_save = false;
                self.keep_unsaved = false;
                self.last_remote_key = None;
                self.last_remote_apply_ms = 0;
                self.wall_origin_ms = current_unix_ms();
                self.monotonic_origin_ms = None;
                self.last_isako_x = None;
                self.isako_facing_left = false;
                self.living_gfx.clear_cache();
                self.awaiting_remote_reset = true;
                self.hover_pos = None;
            }
            Err(error) => {
                tracing::error!(%error, "rebuilding houseguest v2 catalog during reset");
            }
        }
    }

    /// Supply the terminal's image-protocol picker (queried once by `shell.rs`)
    /// so Kitty/iTerm2 truecolor terminals render the `easel` Living Space.
    pub fn set_picker(&mut self, picker: ratatui_image::picker::Picker) {
        self.living_gfx.set_picker(picker);
    }

    /// Update the hovered terminal cell for map inspection tooltips.
    ///
    /// Returns `true` only when the visible hover state actually changed
    /// (entering/moving inside the active workshop canvas, or clearing a
    /// previously active hover). Moving the pointer outside the workshop canvas
    /// while no tooltip is active returns `false` so zero redraws are triggered.
    pub fn set_hover(&mut self, pos: Option<(u16, u16)>, active: bool) -> bool {
        if !active {
            return self.hover_pos.take().is_some();
        }
        let next = pos.filter(|&(col, row)| {
            !self.last_canvas.is_empty()
                && self
                    .last_canvas
                    .contains(tuirealm::ratatui::layout::Position::new(col, row))
        });
        if next == self.hover_pos {
            return false;
        }
        self.hover_pos = next;
        true
    }

    /// Map monotonic `shell.rs::now_millis()` into a strictly monotonic Unix
    /// epoch millisecond timestamp (NTP-jump immune, restart-ordered, and valid
    /// for `--fetch-trace --since <unix_ms>` and server FIFO eviction).
    fn wall_ms(&mut self, monotonic_now_ms: u64) -> u64 {
        let base = *self.monotonic_origin_ms.get_or_insert(monotonic_now_ms);
        self.wall_origin_ms
            .saturating_add(monotonic_now_ms.saturating_sub(base))
    }

    /// Mark this session read-only on disk (used when a stored save is from a
    /// newer version or failed a SQLite read so we never clobber newer data).
    pub fn keep_unsaved(&mut self) {
        self.keep_unsaved = true;
    }

    /// Mark this workshop as needing an immediate save flush on the next UI
    /// loop turn (e.g. after recovering from an obsolete pre-upgrade save so
    /// the stale SQLite blob is replaced promptly instead of waiting 60s).
    pub fn mark_needs_save(&mut self) {
        self.dirty_for_save = true;
        self.force_save = true;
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

    /// Apply an incoming CRDT + presence snapshot to the workshop simulation,
    /// coalescing unchanged snapshots to a 15-second refresh cadence so trace
    /// buffers stay compact while still advancing staleness/shipping timers.
    pub fn sync_remote(&mut self, sync: &RemoteSyncSnapshot, now: u64) {
        let wall_ms = self.wall_ms(now);
        let effective_owned;
        let effective = if self.awaiting_remote_reset {
            let self_cleared = sync
                .manifests
                .get(&sync.self_user)
                .is_none_or(|m| *m == LocalManifest::default());
            if self_cleared {
                self.awaiting_remote_reset = false;
                sync
            } else {
                // Pre-reset manifest still visible in `UiSnapshot` while
                // `SyncActor` applies the cleared default — strip `self_user`
                // so `merge_monotonic` cannot resurrect old Vault stock!
                let mut scrubbed = sync.clone();
                scrubbed.manifests.remove(&scrubbed.self_user);
                effective_owned = scrubbed;
                &effective_owned
            }
        } else {
            sync
        };
        let key = RemoteSyncKey::from_snapshot(effective);
        let changed = self.last_remote_key.as_ref() != Some(&key);
        let due_refresh = effective.sync_adopted
            && wall_ms.saturating_sub(self.last_remote_apply_ms) >= REMOTE_SYNC_REFRESH_MS;
        if !changed && !due_refresh {
            return;
        }
        self.sim.apply_remote_sync(effective, wall_ms);
        self.last_remote_key = Some(key);
        self.last_remote_apply_ms = wall_ms;
    }

    /// Take a dirty wire [`dessplay_core::FactoryDepotManifest`] when ready
    /// for CRDT flush (gated on `sync_adopted` and `>= 60s` throttle unless
    /// `force == true` at shutdown).
    pub fn take_dirty_manifest(
        &mut self,
        now: u64,
        force: bool,
    ) -> Option<dessplay_core::FactoryDepotManifest> {
        let wall_ms = self.wall_ms(now);
        self.sim
            .take_dirty_manifest(wall_ms, force)
            .map(|local| manifest_to_wire(&local))
    }

    /// Take a deflated `<= 32 KiB` [`RawTraceChunk`] when ready for reliable
    /// upload (`ServerControl::FactoryTraceBatch`).
    pub fn take_trace_batch(&mut self, now: u64, force: bool) -> Option<RawTraceChunk> {
        let wall_ms = self.wall_ms(now);
        self.sim.take_trace_batch(wall_ms, force)
    }

    /// Step the simulation (when active) and paint the workshop + non-destructive
    /// chat depletion onto `buf`.
    pub fn paint(&mut self, buf: &mut Buffer, view: &FactoryView, now: u64) {
        let wall_ms = self.wall_ms(now);
        self.sim
            .set_focus_punch(view.focus_punch.map(|r| (r.x, r.y, r.width, r.height)));
        let active = view.is_active();
        if !active {
            self.hover_pos = None;
            self.last_canvas = Rect::default();
            if self.last_step_ms.take().is_some() && self.dirty_for_save {
                // Playback paused/stopped while dirty: checkpoint promptly so
                // short sessions never wait for the 60s timer.
                self.force_save = true;
            }
            let _ = self.sim.step(&SimInput {
                viewport: (view.canvas.width, view.canvas.height),
                now_ms: wall_ms,
                chat_rows: Vec::new(),
                active: false,
            });
            return;
        }
        self.last_canvas = view.canvas;
        if let Some((col, row)) = self.hover_pos
            && !view
                .canvas
                .contains(tuirealm::ratatui::layout::Position::new(col, row))
        {
            self.hover_pos = None;
        }

        let chat_band = chat_fx::upper_third_inner(view.chat);
        let chat_rows = if view.chat_mining_paused {
            Vec::new()
        } else {
            chat_fx::scan_upper_third(buf, chat_band, &view.chat_skip_rects)
        };

        let out = self.sim.step(&SimInput {
            viewport: (view.canvas.width, view.canvas.height),
            now_ms: wall_ms,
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

        if let Some(isako) = out.workers.iter().find(|w| w.kind == WorkerKind::Isako) {
            if let Some(prev_x) = self.last_isako_x {
                if isako.pos.x < prev_x {
                    self.isako_facing_left = true;
                } else if isako.pos.x > prev_x {
                    self.isako_facing_left = false;
                }
            }
            self.last_isako_x = Some(isako.pos.x);
        }

        let isako_chat = (!view.chat_mining_paused && !chat_band.is_empty())
            .then(|| {
                out.workers
                    .iter()
                    .find(|w| w.kind == WorkerKind::Isako)
                    .and_then(|w| w.chat_pos.map(|pos| (pos, w.busy, w.carrying)))
            })
            .flatten();

        // Determine whether the opaque pixel `easel` Living Space is safe & active.
        let l = out.zones.living;
        let living_screen = if l.x < view.canvas.width && l.y < view.canvas.height {
            Rect::new(
                view.canvas.left().saturating_add(l.x),
                view.canvas.top().saturating_add(l.y),
                l.w.min(view.canvas.width.saturating_sub(l.x)),
                l.h.min(view.canvas.height.saturating_sub(l.y)),
            )
        } else {
            Rect::default()
        };
        let living_inner = if living_screen.width >= 6 && living_screen.height >= 4 {
            Rect::new(
                living_screen.x.saturating_add(1),
                living_screen.y.saturating_add(1),
                living_screen.width.saturating_sub(2),
                living_screen.height.saturating_sub(2),
            )
        } else {
            Rect::default()
        };
        let punch_hits_living = view
            .focus_punch
            .is_some_and(|fp| living_gfx::rects_intersect(fp, living_screen));
        let pixel_living_active = self.living_gfx.is_pixel_capable(view.truecolor)
            && !view.suppressed
            && !punch_hits_living
            && !living_inner.is_empty();

        render::paint_workshop(
            buf,
            &self.sim,
            &out,
            view.canvas,
            view.focus_punch,
            view.truecolor,
            isako_chat.is_some(),
            self.isako_facing_left,
            pixel_living_active,
            self.hover_pos,
        );

        if pixel_living_active {
            let key = living_gfx::LivingCanvasKey::from_sim(
                &self.sim,
                &out,
                view.playing,
                self.isako_facing_left,
                living_inner.width,
                living_inner.height,
                self.living_gfx.cell_size(),
            );
            let _ = self.living_gfx.paint(buf, living_inner, key);
        }

        if !view.chat_mining_paused {
            chat_fx::apply_chat_depletion(
                buf,
                chat_band,
                &out.depleted_chat_masks,
                &out.fx,
                &view.chat_skip_rects,
                view.truecolor,
            );
            if let Some((chat_pos, busy, carrying)) = isako_chat {
                let carried_code = carrying.map(|id| {
                    let def = self.sim.catalog.item(id);
                    (def.code, render::item_color(&def.color, view.truecolor))
                });
                // The letter she's hitting right now: her sparks (unlike a miner
                // rig's) come from right next to where she stands.
                let strike = out.fx.iter().rev().find_map(|ev| match ev.kind {
                    crate::factory::world::FxKind::Strike {
                        chat_cell: Some((row, col)),
                    } if u16::from(row).abs_diff(chat_pos.1)
                        + u16::from(col).abs_diff(chat_pos.0)
                        <= 2 =>
                    {
                        Some((row, col))
                    }
                    _ => None,
                });
                chat_fx::paint_chat_isako(
                    buf,
                    chat_band,
                    chat_pos,
                    strike,
                    busy,
                    carried_code,
                    (self.sim.world.tick & 1) == 1,
                    &view.chat_skip_rects,
                    view.truecolor,
                );
            }
        }

        self.last_output = Some(out);
    }

    /// Periodically yield a serialized save blob (every 60s while dirty, or
    /// immediately when [`Self::mark_needs_save`] / pause checkpoint fired).
    pub fn state_to_save(&mut self, now: u64) -> Option<String> {
        if self.keep_unsaved || !self.dirty_for_save {
            return None;
        }
        if !self.force_save && now.saturating_sub(self.last_save_ms) < SAVE_INTERVAL_MS {
            return None;
        }
        match self.sim.save_base64() {
            Ok(blob) => {
                self.last_save_ms = now;
                self.dirty_for_save = false;
                self.force_save = false;
                Some(blob)
            }
            Err(error) => {
                tracing::error!(%error, "encoding houseguest v2 state");
                None
            }
        }
    }

    /// Immediately flush any dirty workshop state (used when switching modes
    /// away from Isako so pending progress isn't held until process exit).
    pub fn flush_state_now(&mut self, now: u64) -> Option<String> {
        if self.keep_unsaved || !self.dirty_for_save {
            return None;
        }
        self.force_save = true;
        self.state_to_save(now)
    }

    /// Final save flush on clean UI loop exit.
    pub fn final_state(&mut self) -> Option<String> {
        if self.keep_unsaved || !self.dirty_for_save {
            return None;
        }
        match self.sim.save_base64() {
            Ok(blob) => {
                self.dirty_for_save = false;
                self.force_save = false;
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
    fn destructive_chat_mining_erases_letters_and_invades_chat() {
        let (orig_buf, chat, canvas, _) = sample_buffer();
        let band = chat_fx::upper_third_inner(chat);
        let original_non_space = (band.top()..band.bottom())
            .flat_map(|y| (band.left()..band.right()).map(move |x| (x, y)))
            .filter(|&(x, y)| !orig_buf.cell((x, y)).unwrap().symbol().trim().is_empty())
            .count();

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
        let mut saw_isako_in_chat = false;
        let mut last_buf = orig_buf.clone();
        for step in 0..80u64 {
            // Re-render fresh underlying chat text each frame (just like ratatui
            // draws ChatPane before FactoryOverlay paints over it).
            let mut frame_buf = orig_buf.clone();
            overlay.paint(&mut frame_buf, &view, step * SIM_TICK_MS);
            let band_text: String = (band.top()..band.bottom())
                .flat_map(|y| (band.left()..band.right()).map(move |x| (x, y)))
                .map(|(x, y)| frame_buf.cell((x, y)).unwrap().symbol())
                .collect();
            if band_text.contains("▛─") || band_text.contains("─▜") {
                saw_isako_in_chat = true;
            }
            last_buf = frame_buf;
        }

        let remaining_non_space = (band.top()..band.bottom())
            .flat_map(|y| (band.left()..band.right()).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let sym = last_buf.cell((x, y)).unwrap().symbol();
                !sym.trim().is_empty()
                    && !matches!(sym, "▛" | "▜" | "═" | "▐" | "<" | ">" | "─" | "│" | "*")
            })
            .count();
        assert!(
            remaining_non_space < original_non_space,
            "destructive chat mining must visibly erase mined letters in the upper third ({remaining_non_space} < {original_non_space})"
        );
        assert!(
            saw_isako_in_chat,
            "Isako should physically invade the upper-third chat box while mining"
        );
    }

    /// Wherever she digs (shaft, crosscut, gap), her sprite covers the cell she
    /// stands on, looks towards the letter she hits, and leaves its spark visible.
    #[test]
    fn chat_isako_is_drawn_where_she_stands_facing_what_she_strikes() {
        let band = Rect::new(3, 2, 20, 6);
        for (strike, facing_left) in [
            ((3u8, 9u8), true),
            ((3, 11), false),
            ((2, 10), true),
            ((4, 10), true),
        ] {
            let mut buf = Buffer::empty(Rect::new(0, 0, 30, 12));
            for y in 0..12 {
                buf.set_string(0, y, "a".repeat(30), Style::default());
            }
            let (sx, sy) = (3 + u16::from(strike.1), 2 + u16::from(strike.0));
            buf.cell_mut((sx, sy)).unwrap().set_symbol("*");
            chat_fx::paint_chat_isako(
                &mut buf,
                band,
                (10, 3),
                Some(strike),
                true,
                None,
                true,
                &[],
                true,
            );
            let at = |x: u16, y: u16| buf.cell((x, y)).unwrap().symbol().to_owned();
            assert_eq!(at(sx, sy), "*", "spark hidden for strike {strike:?}");
            assert_eq!(at(13, 5), "─", "her visor is on her cell for {strike:?}");
            let hair = if facing_left { at(14, 5) } else { at(12, 5) };
            assert_eq!(hair, if facing_left { "▜" } else { "▛" }, "{strike:?}");
        }
    }

    #[test]
    fn scrollback_hides_chat_mining_holes_and_keeps_chat_text_intact() {
        let (orig_buf, chat, canvas, _) = sample_buffer();
        let band = chat_fx::upper_third_inner(chat);
        let original_symbols: Vec<String> = (band.top()..band.bottom())
            .flat_map(|y| (band.left()..band.right()).map(move |x| (x, y)))
            .map(|(x, y)| orig_buf.cell((x, y)).unwrap().symbol().to_owned())
            .collect();

        let mut overlay = FactoryOverlay::new(7).unwrap();
        let live_view = FactoryView {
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
        for step in 0..40u64 {
            let mut frame_buf = orig_buf.clone();
            overlay.paint(&mut frame_buf, &live_view, step * SIM_TICK_MS);
        }

        // User scrolls back in chat (`chat_mining_paused = true`): holes & chat sprite vanish!
        let scrolled_view = FactoryView {
            chat_mining_paused: true,
            ..live_view
        };
        let mut scrolled_buf = orig_buf.clone();
        overlay.paint(&mut scrolled_buf, &scrolled_view, 40 * SIM_TICK_MS);

        let scrolled_symbols: Vec<String> = (band.top()..band.bottom())
            .flat_map(|y| (band.left()..band.right()).map(move |x| (x, y)))
            .map(|(x, y)| scrolled_buf.cell((x, y)).unwrap().symbol().to_owned())
            .collect();
        assert_eq!(
            original_symbols, scrolled_symbols,
            "scrolling back in chat must hide Isako's holes and sprite so chat reads 100% intact"
        );
    }

    #[test]
    fn chat_focus_does_not_pause_mining_until_user_scrolls_back() {
        use crate::config::Settings;
        use crate::ui::app::Ui;
        use dessplay_core::types::UserId;
        use tuirealm::event::{Event, Key, KeyEvent, KeyModifiers};
        let settings = Settings {
            username: Some("kim".into()),
            password: Some("pw".into()),
            houseguest_mode: HouseguestMode::FactoryAlways,
            ..Settings::default()
        };
        let mut ui = Ui::with_setup(UserId::new("kim"), settings, vec!["/media".into()], false);
        assert!(!ui.factory_view(&[]).suppressed);
        // Default focus is Chat at live tail -> chat mining must NOT be paused!
        assert!(
            !ui.factory_view(&[]).chat_mining_paused,
            "Focus::Chat at the live tail must allow destructive upper-third mining"
        );
        // Pressing PageUp scrolls back -> chat mining MUST pause so holes hide!
        let _ = ui.handle(Event::Keyboard(KeyEvent {
            code: Key::PageUp,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(
            ui.factory_view(&[]).chat_mining_paused,
            "scrolling back in chat must pause mining and hide chat holes"
        );
        // Pressing End returns to live tail -> chat mining resumes.
        let _ = ui.handle(Event::Keyboard(KeyEvent {
            code: Key::End,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(
            !ui.factory_view(&[]).chat_mining_paused,
            "End while scrolled back must return to live tail and unpause chat mining"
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

    #[test]
    fn slipstream_comms_footer_renders_and_respects_focus_punch() {
        use std::collections::BTreeSet;
        let (mut buf, chat, canvas, users) = sample_buffer();
        // Focus-punch covers the bottom playlist pane (where the footer lives)
        // to prove punch-through leaves focused pane bytes untouched.
        let playlist = Rect::new(48, 18, 52, 10);
        for y in playlist.top()..playlist.bottom() {
            buf.set_string(
                playlist.x,
                y,
                format!("PLAYLIST_SENTINEL_{y:02}_PROTECTED"),
                Style::default(),
            );
        }
        let before_playlist: Vec<_> = (playlist.top()..playlist.bottom())
            .flat_map(|y| (playlist.left()..playlist.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf.cell((x, y)).unwrap().clone())
            .collect();

        let mut overlay = FactoryOverlay::new(19).unwrap();
        let mut manifests = BTreeMap::new();
        manifests.insert(
            "nero".to_string(),
            LocalManifest {
                tech_tier: 1,
                last_active_sec: 1_000,
                wanted: vec!["copper_ingot".to_string()],
                role_claim: Some(LocalRoleClaim {
                    item_slug: "iron_sheet".to_string(),
                    has_running_line: true,
                    bid_bucket: 900,
                    claimed_since_sec: 900,
                }),
                ..LocalManifest::default()
            },
        );
        manifests.insert(
            "baughn".to_string(),
            LocalManifest {
                tech_tier: 1,
                last_active_sec: 1_000,
                role_claim: Some(LocalRoleClaim {
                    item_slug: "iron_sheet".to_string(),
                    has_running_line: false,
                    bid_bucket: 300,
                    claimed_since_sec: 950,
                }),
                ..LocalManifest::default()
            },
        );
        let sync = RemoteSyncSnapshot {
            self_user: "kim".to_string(),
            sync_adopted: true,
            shared_now_sec: 1_000,
            present_peers: BTreeSet::from([
                "kim".to_string(),
                "nero".to_string(),
                "baughn".to_string(),
            ]),
            manifests,
        };
        overlay.sync_remote(&sync, 1_000_000);
        assert!(
            !overlay.sim().slipstream_comms().is_empty(),
            "role negotiation should derive at least one Slipstream Comms entry"
        );

        // First paint with playlist focused (punch-through protects playlist).
        let punched_view = FactoryView {
            mode: HouseguestMode::FactoryAlways,
            playing: true,
            suppressed: false,
            canvas,
            focus_punch: Some(playlist),
            chat,
            chat_mining_paused: false,
            chat_skip_rects: Vec::new(),
            truecolor: true,
        };
        overlay.paint(&mut buf, &punched_view, 1_000_250);
        let after_playlist: Vec<_> = (playlist.top()..playlist.bottom())
            .flat_map(|y| (playlist.left()..playlist.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf.cell((x, y)).unwrap().clone())
            .collect();
        assert_eq!(
            before_playlist, after_playlist,
            "Slipstream Comms footer must respect focus_punch"
        );

        // Now paint with Users focused (bottom footer unpunched) and verify header text.
        let unpunched_view = FactoryView {
            focus_punch: Some(users),
            ..punched_view
        };
        overlay.paint(&mut buf, &unpunched_view, 1_000_500);
        let bottom_rows: String = (canvas.bottom().saturating_sub(3)..canvas.bottom())
            .map(|y| {
                (canvas.left()..canvas.right())
                    .map(|x| buf.cell((x, y)).unwrap().symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            bottom_rows.contains("[ Slipstream Comms ]"),
            "expected Slipstream Comms footer header, got:\n{bottom_rows}"
        );
        assert!(
            bottom_rows.contains(".isako:"),
            "expected `<user>.isako:` speaker prefix in footer, got:\n{bottom_rows}"
        );
    }

    #[test]
    fn wire_manifest_round_trip_is_lossless() {
        let mut local = LocalManifest {
            tech_tier: 2,
            last_active_sec: 12_345,
            wanted: vec!["iron_sheet".to_string()],
            role_claim: Some(LocalRoleClaim {
                item_slug: "copper_wire".to_string(),
                has_running_line: true,
                bid_bucket: 325,
                claimed_since_sec: 12_000,
            }),
            ..LocalManifest::default()
        };
        local.vault.insert(
            "iron_ingot".to_string(),
            LocalDepotCounter {
                exported: 40,
                imported: 12,
            },
        );
        local
            .shipped_to
            .insert(("nero".to_string(), "copper_wire".to_string()), 32);
        local
            .received_from
            .insert(("baughn".to_string(), "iron_sheet".to_string()), 16);
        local.relay_contrib.insert("brass_casing".to_string(), 8);

        let wire = manifest_to_wire(&local);
        let back = manifest_from_wire(&wire);
        assert_eq!(back, local);
    }

    #[test]
    fn trace_chunks_carry_unix_epoch_wall_ms_despite_monotonic_uptime_clock() {
        let (mut buf, chat, canvas, _) = sample_buffer();
        let mut overlay = FactoryOverlay::new(23).unwrap();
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
        // Simulate `shell.rs::now_millis()` starting near 0 (or mid-session uptime).
        let monotonic_start: u64 = 3_600_000;
        for step in 0..8u64 {
            overlay.paint(&mut buf, &view, monotonic_start + step * SIM_TICK_MS);
        }
        let chunk = overlay
            .take_trace_batch(monotonic_start + 8 * SIM_TICK_MS, true)
            .expect("forced flush should emit a trace chunk");
        // Unix epoch ms for 2023-11-14+ (`1_700_000_000_000`), far above process uptime.
        const MIN_UNIX_MS: u64 = 1_700_000_000_000;
        assert!(
            chunk.first_wall_ms >= MIN_UNIX_MS,
            "first_wall_ms must be Unix epoch ms, got {}",
            chunk.first_wall_ms
        );
        assert!(
            chunk.last_wall_ms >= chunk.first_wall_ms,
            "last_wall_ms ({}) must be >= first_wall_ms ({})",
            chunk.last_wall_ms,
            chunk.first_wall_ms
        );
        // Must not jump an hour into the future by blindly adding `monotonic_start`!
        let now_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        assert!(
            chunk.first_wall_ms <= now_unix_ms + 60_000,
            "first_wall_ms ({}) should be anchored near current wall clock ({now_unix_ms}), not offset by prior process uptime",
            chunk.first_wall_ms
        );
    }

    #[test]
    fn background_matches_theme_and_living_border_has_no_alcove_label() {
        use tuirealm::ratatui::style::Color;
        let (mut buf_limited, chat, canvas, _) = sample_buffer();
        let mut overlay = FactoryOverlay::new(31).unwrap();
        let view_limited = FactoryView {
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
        overlay.paint(&mut buf_limited, &view_limited, 0);
        for y in canvas.top()..canvas.bottom() {
            for x in canvas.left()..canvas.right() {
                let cell = buf_limited.cell((x, y)).unwrap();
                assert_ne!(
                    cell.bg,
                    Color::Black,
                    "Limited mode must preserve terminal theme (Color::Reset), not paint pure Color::Black at ({x},{y})"
                );
            }
        }

        let (mut buf_rgb, _, _, _) = sample_buffer();
        let view_rgb = FactoryView {
            truecolor: true,
            ..view_limited
        };
        overlay.paint(&mut buf_rgb, &view_rgb, SIM_TICK_MS);
        // Empty floor cell outside Living Space must match theme::TRUECOLOR_BACKGROUND.
        let floor_cell = buf_rgb
            .cell((canvas.left() + 1, canvas.bottom().saturating_sub(2)))
            .unwrap();
        assert_eq!(floor_cell.bg, crate::ui::theme::TRUECOLOR_BACKGROUND);

        let living = overlay.sim().world.zones.living;
        let living_rendered: String = (living.y..living.bottom())
            .map(|row| {
                let sy = canvas.top().saturating_add(row);
                (living.x..living.right())
                    .map(|col| {
                        let sx = canvas.left().saturating_add(col);
                        buf_rgb.cell((sx, sy)).unwrap().symbol()
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !living_rendered.contains("Alcove")
                && !living_rendered.contains("Studio")
                && !living_rendered.contains("Sanctum"),
            "Living Space border must not show Alcove/Studio/Sanctum text:\n{living_rendered}"
        );
        assert!(
            living_rendered.contains('╤')
                || living_rendered.contains('░')
                || living_rendered.contains('▒'),
            "Living Space bottom border must retain the embedded ╤ hatch (or crossing scanline):\n{living_rendered}"
        );
    }

    #[test]
    fn spacious_machines_and_recent_builds_pane_render_and_respect_focus_punch() {
        let total = Rect::new(0, 0, 120, 34);
        let mut buf = Buffer::empty(total);
        let chat = Rect::new(0, 0, 42, 34);
        let canvas = Rect::new(42, 0, 78, 34);
        let punch = Rect::new(42, 24, 78, 10);
        let chat_lines = [
            "kim: iron copper coal stone!",
            "nero: 1080p WHAT?! smelter!",
            "baughn: windmill belts cogs!",
        ];
        for y in punch.top()..punch.bottom() {
            buf.set_string(
                punch.x,
                y,
                format!("PUNCHED_BOTTOM_ROW_{y:02}_PROTECTED"),
                Style::default(),
            );
        }
        let before_punch: Vec<_> = (punch.top()..punch.bottom())
            .flat_map(|y| (punch.left()..punch.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf.cell((x, y)).unwrap().clone())
            .collect();

        let mut overlay = FactoryOverlay::new(0x0001_5A40).unwrap();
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
        for step in 0..1_600u64 {
            // Clear and redraw underlying chat lines each frame (matching real
            // Ui::draw) so strike sparks / Isako never get re-scanned next tick.
            for y in (chat.y + 1)..(chat.y + 1 + chat_lines.len() as u16) {
                for x in (chat.x + 1)..chat.right().saturating_sub(1) {
                    if let Some(cell) = buf.cell_mut((x, y)) {
                        cell.set_symbol(" ");
                    }
                }
            }
            for (i, line) in chat_lines.iter().enumerate() {
                buf.set_string(chat.x + 1, chat.y + 1 + i as u16, line, Style::default());
            }
            overlay.paint(&mut buf, &view, step * SIM_TICK_MS);
            if step == 4 {
                // Early tick: verify progressive blueprint ghost shows labeled `SML` box.
                let early: String = (canvas.top()..canvas.bottom())
                    .map(|y| {
                        (canvas.left()..canvas.right())
                            .map(|x| buf.cell((x, y)).unwrap().symbol())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    early.contains("SML") && early.contains('░'),
                    "blueprint ghost should display labeled chalk box (SML + ░):\n{early}"
                );
            }
        }
        assert_eq!(
            overlay.sim().grid_scale(),
            crate::factory::GridScale::Spacious
        );
        let rendered: String = (canvas.top()..canvas.bottom())
            .map(|y| {
                (canvas.left()..canvas.right())
                    .map(|x| buf.cell((x, y)).unwrap().symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("SML"),
            "spacious workshop should render labeled 5x3 smelter (SML):\n{rendered}"
        );
        assert!(
            rendered.contains("Recent"),
            "spacious workshop should render bottom-right Recent constructions pane:\n{rendered}"
        );
        assert!(
            rendered.contains("+ "),
            "Recent pane should show completed constructions after 800 ticks:\n{rendered}"
        );

        // Now paint with focus_punch covering the bottom pane (where Recent lives).
        let mut buf2 = Buffer::empty(total);
        for y in punch.top()..punch.bottom() {
            buf2.set_string(
                punch.x,
                y,
                format!("PUNCHED_BOTTOM_ROW_{y:02}_PROTECTED"),
                Style::default(),
            );
        }
        let punched_view = FactoryView {
            focus_punch: Some(punch),
            ..view
        };
        overlay.paint(&mut buf2, &punched_view, 801 * SIM_TICK_MS);
        let after_punch: Vec<_> = (punch.top()..punch.bottom())
            .flat_map(|y| (punch.left()..punch.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf2.cell((x, y)).unwrap().clone())
            .collect();
        assert_eq!(
            before_punch, after_punch,
            "Recent constructions pane must respect focus_punch"
        );
    }

    #[test]
    fn inventory_shows_what_isako_carries_directly_above_recent() {
        let frame = |h: u16, punch: Option<Rect>, comms: usize| {
            let canvas = Rect::new(0, 0, 78, h);
            let mut buf = Buffer::empty(canvas);
            let mut sim = FactorySim::new(0x0001_5A40, 78, h).unwrap();
            for (slug, carried, by_mojo) in [
                ("iron_ore", 2, 12),
                ("coal", 0, 8),
                ("crushed_copper", 10, 0),
                ("credit_scrip", 90, 0),
            ] {
                let id = sim.catalog.item_id(slug).unwrap();
                sim.brain.workers[0].add_item(id, carried);
                sim.brain.workers[1].add_item(id, by_mojo);
            }
            sim.slipstream.comms = vec![
                crate::factory::depot::CommsEntry {
                    speaker_user: "kim".to_string(),
                    text: "Nominal.".to_string(),
                    wall_ms: 0,
                };
                comms
            ];
            render_sim_frame(&mut buf, &sim, canvas, punch, true);
            (0..h)
                .map(|y| {
                    (0..78)
                        .map(|x| buf.cell((x, y)).unwrap().symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        // Slipstream Comms push the HUD up; every row of pocket must survive that.
        for h in [33, 40] {
            for comms in [0, 2] {
                let rows = frame(h, None, comms);
                let all = rows.join("\n");
                let find = |needle: &str| rows.iter().position(|r| r.contains(needle));
                assert_eq!(find("Slipstream Comms").is_some(), comms > 0);
                let title =
                    find("─ Inventory 12/16 ─").unwrap_or_else(|| panic!("no Inventory:\n{all}"));
                assert_eq!(find("─ Recent ─"), Some(title + 6), "{all}");
                assert!(rows[title + 5].contains("└──────"), "{all}");
                assert!(all.contains("Iron Ore 2 "), "{all}");
                assert!(all.contains("Crushed Copper 10"), "{all}");
                assert!(!all.contains("Coal"), "a Mojo carries that:\n{all}");
                assert!(!all.contains("Scrip"), "money is in the header:\n{all}");
            }
        }

        // No space, no panel; and a focused pane shows through it.
        let short = frame(28, None, 0).join("\n");
        assert!(
            short.contains("Recent") && !short.contains("Inventory"),
            "{short}"
        );
        let punched = frame(40, Some(Rect::new(0, 10, 78, 30)), 0).join("\n");
        assert!(
            !punched.contains("Inventory") && !punched.contains("Recent"),
            "{punched}"
        );
    }

    #[test]
    fn recent_builds_pane_stays_visible_after_shrinking_viewport_width() {
        let total = Rect::new(0, 0, 120, 34);
        let chat_wide = Rect::new(0, 0, 42, 34);
        let canvas_wide = Rect::new(42, 0, 78, 34);
        let mut overlay = FactoryOverlay::new(0x0001_5A40).unwrap();

        let mut buf = Buffer::empty(total);
        let wide_view = FactoryView {
            mode: HouseguestMode::FactoryAlways,
            playing: true,
            suppressed: false,
            canvas: canvas_wide,
            focus_punch: None,
            chat: chat_wide,
            chat_mining_paused: false,
            chat_skip_rects: Vec::new(),
            truecolor: true,
        };
        for step in 0..8u64 {
            overlay.paint(&mut buf, &wide_view, step * SIM_TICK_MS);
        }

        // User widens chat pane so right-column canvas shrinks from 78×34 → 46×34.
        let chat_wider = Rect::new(0, 0, 74, 34);
        let canvas_shrunk = Rect::new(74, 0, 46, 34);
        let mut shrunk_buf = Buffer::empty(total);
        let shrunk_view = FactoryView {
            canvas: canvas_shrunk,
            chat: chat_wider,
            ..wide_view
        };
        overlay.paint(&mut shrunk_buf, &shrunk_view, 8 * SIM_TICK_MS + 10);

        let rendered: String = (canvas_shrunk.top()..canvas_shrunk.bottom())
            .map(|y| {
                (canvas_shrunk.left()..canvas_shrunk.right())
                    .map(|x| shrunk_buf.cell((x, y)).unwrap().symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("Recent"),
            "Recent pane must remain visible inside shrunk 46x34 canvas:\n{rendered}"
        );
    }

    #[test]
    fn resize_repaint_without_sim_step_preserves_mined_chat_holes() {
        let total = Rect::new(0, 0, 120, 30);
        let chat_narrow = Rect::new(0, 0, 40, 28);
        let canvas_wide = Rect::new(40, 0, 80, 28);
        let chat_lines = [
            "kim: episode 03 is 1080p WHAT?!",
            "nero: iron copper coal stone!",
            "baughn: build the smelter now!",
            "quickshot: lol nice transition",
        ];
        let make_buf = |chat: Rect| {
            let mut b = Buffer::empty(total);
            for (i, line) in chat_lines.iter().enumerate() {
                b.set_string(chat.x + 1, chat.y + 1 + i as u16, line, Style::default());
            }
            b
        };

        let mut overlay = FactoryOverlay::new(7).unwrap();
        let view = FactoryView {
            mode: HouseguestMode::FactoryAlways,
            playing: true,
            suppressed: false,
            canvas: canvas_wide,
            focus_punch: None,
            chat: chat_narrow,
            chat_mining_paused: false,
            chat_skip_rects: Vec::new(),
            truecolor: true,
        };
        for step in 0..80u64 {
            let mut b = make_buf(chat_narrow);
            overlay.paint(&mut b, &view, step * SIM_TICK_MS);
        }
        let masks_before: u32 = overlay
            .sim()
            .quarry
            .depleted_masks()
            .iter()
            .map(|m| m.count_ones())
            .sum();
        assert!(masks_before > 0, "expected mined letters before resize");

        // User widens chat pane (40 → 54) and triggers a non-stepped resize repaint (+10 ms).
        let chat_wider = Rect::new(0, 0, 54, 28);
        let canvas_shrunk = Rect::new(54, 0, 66, 28);
        let resized_view = FactoryView {
            canvas: canvas_shrunk,
            chat: chat_wider,
            ..view
        };
        let mut resized_buf = make_buf(chat_wider);
        overlay.paint(&mut resized_buf, &resized_view, 80 * SIM_TICK_MS + 10);

        let masks_after: u32 = overlay
            .sim()
            .quarry
            .depleted_masks()
            .iter()
            .map(|m| m.count_ones())
            .sum();
        assert_eq!(
            masks_before, masks_after,
            "widening chat without rewrapping lines must preserve every depleted mask bit"
        );

        let band = chat_fx::upper_third_inner(chat_wider);
        let orig_buf = make_buf(chat_wider);
        let erased_count = (band.top()..band.bottom())
            .flat_map(|y| (band.left()..band.right()).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                !orig_buf.cell((x, y)).unwrap().symbol().trim().is_empty()
                    && resized_buf.cell((x, y)).unwrap().symbol() == " "
            })
            .count();
        assert!(
            erased_count > 0,
            "non-stepped resize repaint must still render mined chat holes"
        );
    }

    #[test]
    fn timber_grove_trade_parcel_crate_fill_and_stock_header_render_cleanly() {
        use crate::factory::world::{FxKind, Pos, SurfaceTile};
        let total = Rect::new(0, 0, 120, 34);
        let canvas = Rect::new(42, 0, 78, 34);
        let mut buf = Buffer::empty(total);
        let mut sim = FactorySim::new(0x0001_5A40, 78, 34).unwrap();

        // Plant all 3 tree stages cleanly spaced inside the Timber Grove.
        let gx = sim.world.zones.grove.x.max(2);
        let gy = sim.world.zones.grove.y.max(3);
        for (dx, stage) in [(0u16, 0u8), (3, 1), (6, 2)] {
            if let Some(cell) = sim.world.cell_mut(Pos::new(gx + dx, gy)) {
                cell.surface = SurfaceTile::Tree {
                    stage,
                    grow_ticks: 0,
                };
            }
        }
        // Emit a TradeParcel FX event at row 8.
        sim.world.push_fx(
            Pos::new(70, 8),
            FxKind::TradeParcel {
                incoming: true,
                text: "« +2 Leather".to_string(),
            },
            8,
        );
        // Give Isako some credits & wood so stock header shows them.
        let wood_id = sim.catalog.item_id("wood_log").unwrap();
        let scrip_id = sim.catalog.credit_item;
        if let Some(isako) = sim.brain.workers.first_mut() {
            isako.add_item(wood_id, 9);
            isako.add_item(scrip_id, 24);
        }

        render_sim_frame(&mut buf, &sim, canvas, None, true);
        let rendered: String = (canvas.top()..canvas.bottom())
            .map(|y| {
                (canvas.left()..canvas.right())
                    .map(|x| buf.cell((x, y)).unwrap().symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains(',') && rendered.contains("╭▓╮") && rendered.contains('│'),
            "all 3 Spacious Timber Grove stages (, sapling 1x2, mature 3x2 ╭▓╮/│) must render:\n{rendered}"
        );
        assert!(
            rendered.contains("« +2 Leather"),
            "TradeParcel FX text must render:\n{rendered}"
        );
        assert!(
            rendered.contains("W:9") && rendered.contains("24c") && rendered.contains("T:3"),
            "compact stock telemetry (W:9, 24c, T:3) must render in header:\n{rendered}"
        );
    }

    #[test]
    fn pixel_living_space_caches_zero_hz_suppresses_on_punch_and_falls_back_on_limited() {
        use ratatui_image::picker::{Picker, ProtocolType};

        let total = Rect::new(0, 0, 120, 34);
        let chat = Rect::new(0, 0, 42, 34);
        let series = Rect::new(42, 0, 78, 12);
        let canvas = Rect::new(42, 0, 78, 34);

        let mut overlay = FactoryOverlay::new(42).unwrap();
        let mut kitty_picker = Picker::halfblocks();
        kitty_picker.set_protocol_type(ProtocolType::Kitty);
        overlay.set_picker(kitty_picker);

        // 1. Halfblocks/Limited fallback never triggers pixel recomposite and renders Unicode BNC.
        let limited_view = FactoryView {
            mode: HouseguestMode::FactoryAlways,
            playing: false,
            suppressed: false,
            canvas,
            focus_punch: None,
            chat,
            chat_mining_paused: false,
            chat_skip_rects: Vec::new(),
            truecolor: false,
        };
        let mut buf_lim = Buffer::empty(total);
        overlay.paint(&mut buf_lim, &limited_view, 0);
        assert_eq!(
            overlay.living_gfx.recompose_count(),
            0,
            "Limited mode must fall back cleanly to Unicode Living Space"
        );

        // 2. Kitty + TrueColor composes ONCE, then holds 0 Hz while LivingCanvasKey is unchanged.
        // Move Isako & Mojos outside Living Space so key stays steady across ticks.
        for w in &mut overlay.sim.brain.workers {
            w.pos = crate::factory::world::Pos::new(10, 16);
        }
        let rgb_view = FactoryView {
            truecolor: true,
            ..limited_view
        };
        let mut buf_rgb = Buffer::empty(total);
        overlay.paint(&mut buf_rgb, &rgb_view, SIM_TICK_MS);
        let count_after_first = overlay.living_gfx.recompose_count();
        assert_eq!(
            count_after_first, 1,
            "first Kitty truecolor frame composes once"
        );

        // Non-stepped repaint (+10ms): exact same LivingCanvasKey -> 0 recomposites!
        overlay.paint(&mut buf_rgb, &rgb_view, SIM_TICK_MS + 10);
        assert_eq!(
            overlay.living_gfx.recompose_count(),
            count_after_first,
            "unchanged LivingCanvasKey must incur 0 recomposites (0 Hz)"
        );

        // 3. focus_punch intersecting Living Space suppresses the protocol image completely.
        let mut buf_punched = Buffer::empty(total);
        for y in series.top()..series.bottom() {
            buf_punched.set_string(
                series.x,
                y,
                format!("SERIES_SENTINEL_{y:02}_UNTOUCHED"),
                Style::default(),
            );
        }
        let before_series: Vec<_> = (series.top()..series.bottom())
            .flat_map(|y| (series.left()..series.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf_punched.cell((x, y)).unwrap().clone())
            .collect();
        let punched_view = FactoryView {
            focus_punch: Some(series),
            ..rgb_view.clone()
        };
        overlay.paint(&mut buf_punched, &punched_view, SIM_TICK_MS + 20);
        let after_series: Vec<_> = (series.top()..series.bottom())
            .flat_map(|y| (series.left()..series.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf_punched.cell((x, y)).unwrap().clone())
            .collect();
        assert_eq!(
            before_series, after_series,
            "focus_punch intersecting Living Space must suppress Kitty image cleanly"
        );

        // 4. In-living workers omit Unicode tokens in pixel mode (no `▛─` / `─▜` inside living inner).
        let l = overlay.sim.world.zones.living;
        if let Some(isako) = overlay.sim.brain.workers.first_mut() {
            isako.pos = crate::factory::world::Pos::new(l.x + 2, l.y + 2);
        }
        let mut buf_in_living = Buffer::empty(total);
        overlay.paint(&mut buf_in_living, &rgb_view, SIM_TICK_MS * 2);
        assert!(
            overlay.living_gfx.recompose_count() > count_after_first,
            "Isako entering Living Space must recompose pixel canvas"
        );
        let inner_text: String = ((canvas.top() + l.y + 1)..(canvas.top() + l.bottom() - 1))
            .flat_map(|y| {
                ((canvas.left() + l.x + 1)..(canvas.left() + l.right() - 1)).map(move |x| (x, y))
            })
            .map(|(x, y)| buf_in_living.cell((x, y)).unwrap().symbol())
            .collect();
        assert!(
            !inner_text.contains("BNC") && !inner_text.contains("▛─") && !inner_text.contains("─▜"),
            "pixel Living Space must omit Unicode workbench & in-living worker tokens"
        );
    }

    #[test]
    fn factory_reset_wipes_workshop_and_ignores_stale_pre_reset_self_manifest() {
        use std::collections::BTreeSet;
        let (mut buf, chat, canvas, _) = sample_buffer();
        let mut overlay = FactoryOverlay::new(77).unwrap();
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
        for step in 0..20u64 {
            overlay.paint(&mut buf, &view, step * SIM_TICK_MS);
        }
        assert!(overlay.sim().world.tick > 0);
        assert!(overlay.dirty_for_save);

        // Reset in place -> fresh Day-1 state, not dirty yet, awaiting remote reset.
        overlay.reset(88);
        assert_eq!(overlay.sim().world.tick, 0);
        assert_eq!(overlay.sim().world.machines.len(), 1);
        assert!(!overlay.dirty_for_save);
        assert!(overlay.awaiting_remote_reset);

        // Stale pre-reset CRDT snapshot still carrying old Vault stock for `kim`
        // must NOT resurrect old Vault counters via `merge_monotonic`!
        let mut stale_self = LocalManifest {
            tech_tier: 3,
            last_active_sec: 9_999,
            ..LocalManifest::default()
        };
        stale_self.vault.insert(
            "iron_ingot".to_string(),
            LocalDepotCounter {
                exported: 500,
                imported: 0,
            },
        );
        let stale_sync = RemoteSyncSnapshot {
            self_user: "kim".to_string(),
            sync_adopted: true,
            shared_now_sec: 10_000,
            present_peers: BTreeSet::from(["kim".to_string()]),
            manifests: BTreeMap::from([("kim".to_string(), stale_self)]),
        };
        overlay.sync_remote(&stale_sync, 10_000);
        assert!(
            overlay.awaiting_remote_reset,
            "stale pre-reset self manifest must keep reset guard armed"
        );
        assert_eq!(
            overlay.sim().depot.vault.get("iron_ingot"),
            None,
            "stale pre-reset Vault stock must NOT be re-imported after reset"
        );

        // Once SyncActor delivers the cleared default manifest, the guard disarms.
        let cleared_sync = RemoteSyncSnapshot {
            manifests: BTreeMap::from([("kim".to_string(), LocalManifest::default())]),
            ..stale_sync
        };
        overlay.sync_remote(&cleared_sync, 10_500);
        assert!(
            !overlay.awaiting_remote_reset,
            "cleared default self manifest should disarm awaiting_remote_reset"
        );
    }

    #[test]
    fn living_isako_facing_left_flips_sprite_horizontally_and_changes_cache_key() {
        use crate::factory::LivingPose;
        use living_gfx::{LivingCanvasKey, compose_living_rgba};

        let base_key = LivingCanvasKey {
            room_tier: 1,
            books: 0,
            props: Vec::new(),
            floor_cols: 12,
            floor_rows: 4,
            floor_planks: vec![false; 48],
            has_workbench: false,
            isako: Some((LivingPose::Walk1, 50, 80)),
            isako_facing_left: false,
            mojos: Vec::new(),
            mojo_bounce_phase: false,
            tv_frame: 0,
            cols: 28,
            rows: 10,
            cell_w: 10,
            cell_h: 20,
        };
        let left_key = LivingCanvasKey {
            isako_facing_left: true,
            ..base_key.clone()
        };
        assert_ne!(
            base_key, left_key,
            "facing left inside Living Space must produce a distinct LivingCanvasKey"
        );

        let right_img = compose_living_rgba(&base_key);
        let left_img = compose_living_rgba(&left_key);
        assert_ne!(
            right_img.as_raw(),
            left_img.as_raw(),
            "walking left inside Living Space must horizontally flip Isako's sprite pixels"
        );

        // Seated desk/sofa poses stay aligned with their furniture even if facing_left is set.
        let desk_right = LivingCanvasKey {
            isako: Some((LivingPose::Desk, 36, 80)),
            isako_facing_left: false,
            ..base_key.clone()
        };
        let desk_left = LivingCanvasKey {
            isako_facing_left: true,
            ..desk_right.clone()
        };
        assert_eq!(
            compose_living_rgba(&desk_right).as_raw(),
            compose_living_rgba(&desk_left).as_raw(),
            "seated Desk pose must stay furniture-aligned regardless of facing flag"
        );

        // When Isako is outside Living Space, `from_sim` normalizes `isako_facing_left` to false
        // so walking around the factory floor never breaks 0 Hz Living Space caching.
        let mut overlay = FactoryOverlay::new(11).unwrap();
        for w in &mut overlay.sim.brain.workers {
            w.pos = crate::factory::world::Pos::new(10, 16);
        }
        let out = overlay.sim.snapshot_view();
        let outside_right =
            LivingCanvasKey::from_sim(&overlay.sim, &out, false, false, 28, 10, (10, 20));
        let outside_left =
            LivingCanvasKey::from_sim(&overlay.sim, &out, false, true, 28, 10, (10, 20));
        assert_eq!(
            outside_right, outside_left,
            "facing changes while Isako is outside Living Space must not churn LivingCanvasKey"
        );
    }

    #[test]
    fn action_chain_grey_line_renders_at_bottom_below_bark_and_respects_focus_punch() {
        use tuirealm::ratatui::style::Color;

        let total = Rect::new(0, 0, 120, 34);
        let chat = Rect::new(0, 0, 42, 34);
        let canvas = Rect::new(42, 0, 78, 34);
        let mut overlay = FactoryOverlay::new(77).unwrap();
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

        let mut buf = Buffer::empty(total);
        let mut last_step = 0u64;
        for step in 0..400u64 {
            last_step = step;
            buf = Buffer::empty(total);
            for row in 1..10u16 {
                buf.set_string(
                    chat.x + 1,
                    chat.y + row,
                    "kim: iron copper coal stone wood...",
                    Style::default(),
                );
            }
            overlay.paint(&mut buf, &view, step * SIM_TICK_MS);
            let has_bark = overlay
                .last_output
                .as_ref()
                .and_then(|o| o.telemetry.latest_bark.as_ref())
                .is_some();
            if has_bark && !overlay.sim().action_chain().is_empty() {
                break;
            }
        }

        let action_chain = overlay.sim().action_chain();
        assert!(
            !action_chain.is_empty(),
            "active workshop should report a non-empty action_chain"
        );
        let has_bark = overlay
            .last_output
            .as_ref()
            .and_then(|o| o.telemetry.latest_bark.as_ref())
            .is_some();
        assert!(has_bark, "expected latest_bark within 400 ticks");

        let row_str = |b: &Buffer, y: u16| -> String {
            (canvas.left()..canvas.right())
                .map(|x| b.cell((x, y)).unwrap().symbol())
                .collect()
        };

        let action_y = canvas.bottom() - 1;
        let bark_y = canvas.bottom() - 2;
        let action_row = row_str(&buf, action_y);
        let bark_row = row_str(&buf, bark_y);
        assert!(
            action_row.contains("Action:"),
            "bottom row must show grey Action: chain, got: {action_row:?}"
        );
        assert!(
            bark_row.contains("> isako:"),
            "row immediately above Action: must show `> isako:`, got: {bark_row:?}"
        );
        // Verify TrueColor dim-grey foreground `#8b949e` on the Action: label.
        let action_col = action_row.find("Action:").unwrap() as u16;
        assert_eq!(
            buf.cell((canvas.left() + action_col, action_y)).unwrap().fg,
            Color::Rgb(139, 148, 158),
            "TrueColor Action: line must render in #8b949e dim grey"
        );

        // Verify Recent box top border matches the shared geometry.
        let expected_bl = crate::factory::world::compute_build_log_rect(
            canvas.width,
            canvas.height,
            crate::factory::world::DEFAULT_BUILD_LOG_FOOTER_H,
        )
        .expect("78x34 canvas must have a Recent box");
        let recent_top_row = row_str(&buf, canvas.top() + expected_bl.y);
        assert!(
            recent_top_row.contains("Recent"),
            "Recent box top border must match compute_build_log_rect ({}), got: {recent_top_row:?}",
            expected_bl.y
        );

        // Verify Limited color mode uses DarkGray foreground.
        let limited_view = FactoryView {
            truecolor: false,
            ..view.clone()
        };
        let mut buf_lim = Buffer::empty(total);
        overlay.paint(&mut buf_lim, &limited_view, last_step * SIM_TICK_MS + 10);
        let lim_row = row_str(&buf_lim, action_y);
        let lim_col = lim_row.find("Action:").unwrap() as u16;
        assert_eq!(
            buf_lim
                .cell((canvas.left() + lim_col, action_y))
                .unwrap()
                .fg,
            Color::DarkGray,
            "Limited Action: line must render in DarkGray"
        );

        // Verify focus_punch covering the bottom pane leaves both bark and Action: untouched.
        let punch = Rect::new(canvas.left(), canvas.bottom() - 6, canvas.width, 6);
        let mut buf_punch = Buffer::empty(total);
        for y in punch.top()..punch.bottom() {
            buf_punch.set_string(punch.left(), y, "PUNCH_SENTINEL_BOTTOM", Style::default());
        }
        let before: Vec<_> = (punch.top()..punch.bottom())
            .flat_map(|y| (punch.left()..punch.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf_punch.cell((x, y)).unwrap().clone())
            .collect();
        let punched_view = FactoryView {
            focus_punch: Some(punch),
            ..view
        };
        overlay.paint(&mut buf_punch, &punched_view, last_step * SIM_TICK_MS + 20);
        let after: Vec<_> = (punch.top()..punch.bottom())
            .flat_map(|y| (punch.left()..punch.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf_punch.cell((x, y)).unwrap().clone())
            .collect();
        assert_eq!(
            before, after,
            "Action: line and bark line must strictly respect focus_punch"
        );
    }

    #[test]
    fn cyan_visor_non_kissing_carry_terrain_and_spacious_trees_render_cleanly() {
        use crate::factory::world::{Pos, SurfaceTile};
        use tuirealm::ratatui::style::Color;

        let total = Rect::new(0, 0, 120, 34);
        let canvas = Rect::new(42, 0, 78, 34);
        let mut sim = FactorySim::new(0x0001_5A40, 78, 34).unwrap();
        let stone_id = sim.catalog.item_id("stone").unwrap();
        let bridge_id = sim.catalog.item_id("wood_bridge").unwrap();

        // Place Isako in open floor space carrying Stone (`S`), facing left & right.
        if let Some(isako) = sim.brain.workers.first_mut() {
            isako.pos = Pos::new(24, 12);
            isako.inventory.clear();
            isako.add_item(stone_id, 2);
        }
        // Seed explicit terrain tiles + Spacious mature tree to inspect directly.
        if let Some(c) = sim.world.cell_mut(Pos::new(14, 18)) {
            c.surface = SurfaceTile::Rock { boulder: false };
        }
        if let Some(c) = sim.world.cell_mut(Pos::new(16, 18)) {
            c.surface = SurfaceTile::Rock { boulder: true };
        }
        if let Some(c) = sim.world.cell_mut(Pos::new(10, 24)) {
            c.surface = SurfaceTile::Water;
        }
        if let Some(c) = sim.world.cell_mut(Pos::new(11, 24)) {
            c.surface = SurfaceTile::Bridge {
                backing_item: bridge_id,
            };
        }
        if let Some(c) = sim.world.cell_mut(Pos::new(12, 24)) {
            c.surface = SurfaceTile::Grass;
        }
        // Clear canopy cells above (20, 20) and plant a mature Spacious tree.
        for dx in 19..=21u16 {
            if let Some(c) = sim.world.cell_mut(Pos::new(dx, 19)) {
                c.surface = SurfaceTile::Empty;
            }
        }
        if let Some(c) = sim.world.cell_mut(Pos::new(20, 20)) {
            c.surface = SurfaceTile::Tree {
                stage: 2,
                grow_ticks: 0,
            };
        }

        // 1. Facing left: visor is sleek cyan `─` at (24, 12), carried `S` is ABOVE head at (25, 11),
        //    and NEVER adjacent to her visor at (23, 12)!
        let mut buf_left = Buffer::empty(total);
        let out = sim.snapshot_view();
        render::paint_workshop(
            &mut buf_left,
            &sim,
            &out,
            canvas,
            None,
            true,
            false,
            true,
            false,
            None,
        );
        let visor_cell = buf_left
            .cell((canvas.left() + 24, canvas.top() + 12))
            .unwrap();
        assert_eq!(visor_cell.symbol(), "─", "Isako visor must be sleek `─`");
        assert_eq!(
            visor_cell.fg,
            Color::Rgb(120, 225, 255),
            "Isako visor must be translucent cyan in TrueColor"
        );
        assert_eq!(
            buf_left
                .cell((canvas.left() + 25, canvas.top() + 11))
                .unwrap()
                .symbol(),
            "S",
            "carried item badge must sit ABOVE Isako's head when facing left"
        );
        assert_ne!(
            buf_left
                .cell((canvas.left() + 23, canvas.top() + 12))
                .unwrap()
                .symbol(),
            "S",
            "carried item badge must NEVER sit next to Isako's visor (no kissing illusion)"
        );

        // 2. Facing right: visor is cyan `─` at (25, 12), carried `S` is ABOVE head at (24, 11),
        //    and NEVER at (26, 12)!
        let mut buf_right = Buffer::empty(total);
        render::paint_workshop(
            &mut buf_right,
            &sim,
            &out,
            canvas,
            None,
            true,
            false,
            false,
            false,
            None,
        );
        assert_eq!(
            buf_right
                .cell((canvas.left() + 25, canvas.top() + 12))
                .unwrap()
                .symbol(),
            "─"
        );
        assert_eq!(
            buf_right
                .cell((canvas.left() + 24, canvas.top() + 11))
                .unwrap()
                .symbol(),
            "S",
            "carried item badge must sit ABOVE Isako's head when facing right"
        );
        assert_ne!(
            buf_right
                .cell((canvas.left() + 26, canvas.top() + 12))
                .unwrap()
                .symbol(),
            "S"
        );

        // 3. Natural terrain + Spacious 3×2 tree check.
        assert_eq!(
            buf_left
                .cell((canvas.left() + 14, canvas.top() + 18))
                .unwrap()
                .symbol(),
            "▲"
        );
        assert_eq!(
            buf_left
                .cell((canvas.left() + 16, canvas.top() + 18))
                .unwrap()
                .symbol(),
            "▓"
        );
        let water_sym = buf_left
            .cell((canvas.left() + 10, canvas.top() + 24))
            .unwrap()
            .symbol();
        assert!(
            matches!(water_sym, "~" | "≈"),
            "Water must render ~ or ≈, got {water_sym:?}"
        );
        let bridge_sym = buf_left
            .cell((canvas.left() + 11, canvas.top() + 24))
            .unwrap()
            .symbol();
        assert!(
            matches!(bridge_sym, "═" | "≡"),
            "Bridge must render ═ or ≡, got {bridge_sym:?}"
        );
        let grass_sym = buf_left
            .cell((canvas.left() + 12, canvas.top() + 24))
            .unwrap()
            .symbol();
        assert!(
            matches!(grass_sym, "," | "'" | "\""),
            "Grass must render meadow glyph, got {grass_sym:?}"
        );
        // Spacious 3×2 mature tree at (20, 20): `╭▓╮` on row 19 and `│` on row 20.
        let canopy: String = (19..=21u16)
            .map(|x| {
                buf_left
                    .cell((canvas.left() + x, canvas.top() + 19))
                    .unwrap()
                    .symbol()
            })
            .collect();
        assert_eq!(
            canopy, "╭▓╮",
            "Spacious mature tree must render 3x2 canopy ╭▓╮"
        );
        assert_eq!(
            buf_left
                .cell((canvas.left() + 20, canvas.top() + 20))
                .unwrap()
                .symbol(),
            "│"
        );

        // 4. Swimming Isako renders head bobbing in water without standing legs `▐`.
        let mut swim_out = out;
        if let Some(isako) = swim_out.workers.first_mut() {
            isako.pos = Pos::new(10, 24);
            isako.swimming = true;
        }
        let mut buf_swim = Buffer::empty(total);
        render::paint_workshop(
            &mut buf_swim,
            &sim,
            &swim_out,
            canvas,
            None,
            true,
            false,
            false,
            false,
            None,
        );
        assert_eq!(
            buf_swim
                .cell((canvas.left() + 10, canvas.top() + 24))
                .unwrap()
                .symbol(),
            "▛"
        );
        assert_eq!(
            buf_swim
                .cell((canvas.left() + 11, canvas.top() + 24))
                .unwrap()
                .symbol(),
            "─"
        );
        assert_ne!(
            buf_swim
                .cell((canvas.left() + 10, canvas.top() + 25))
                .unwrap()
                .symbol(),
            "▐",
            "swimming Isako must bob in water without painting standing legs below"
        );
    }

    #[test]
    fn set_hover_gates_redraws_to_active_canvas_and_clears_cleanly() {
        let mut overlay = FactoryOverlay::new(42).expect("catalog loads");
        let canvas = Rect::new(40, 0, 60, 26);
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 26));
        let view = FactoryView {
            mode: HouseguestMode::FactoryAlways,
            playing: true,
            suppressed: false,
            canvas,
            focus_punch: None,
            chat: Rect::new(0, 0, 40, 26),
            chat_mining_paused: true,
            chat_skip_rects: Vec::new(),
            truecolor: true,
        };

        // Before first paint, last_canvas is empty so hover causes zero redraws.
        assert!(!overlay.set_hover(Some((50, 10)), true));

        overlay.paint(&mut buf, &view, 1_000);

        // Hovering over chat (outside canvas) with no active tooltip causes zero redraws.
        assert!(!overlay.set_hover(Some((10, 10)), true));
        assert!(!overlay.set_hover(Some((12, 11)), true));

        // Entering the workshop canvas triggers a redraw; staying on the same cell does not.
        assert!(overlay.set_hover(Some((50, 10)), true));
        assert!(!overlay.set_hover(Some((50, 10)), true));

        // Moving inside the canvas triggers a redraw.
        assert!(overlay.set_hover(Some((51, 10)), true));

        // Leaving the canvas clears the tooltip (1 redraw), and further outside moves do not.
        assert!(overlay.set_hover(Some((5, 10)), true));
        assert!(!overlay.set_hover(Some((6, 10)), true));

        // Deactivating clears an active hover once and stays quiet afterwards.
        assert!(overlay.set_hover(Some((55, 12)), true));
        assert!(overlay.set_hover(None, false));
        assert!(!overlay.set_hover(None, false));
    }

    #[test]
    fn hover_tooltip_renders_tree_quip_and_respects_punch_and_pixel_living() {
        use crate::factory::world::{Pos, SurfaceTile};

        let mut sim = FactorySim::new(7, 68, 30).expect("catalog");
        let total = Rect::new(0, 0, 100, 30);
        let canvas = Rect::new(32, 0, 68, 30);

        // Place a mature tree at (20, 20) in Spacious mode (canopy at y=19).
        if let Some(c) = sim.world.cell_mut(Pos::new(20, 20)) {
            c.surface = SurfaceTile::Tree {
                stage: 2,
                grow_ticks: 0,
            };
        }
        let out = sim.snapshot_view();

        // 1. Hovering the overhanging canopy draws the rounded tooltip with Quickshot's flavor.
        let mut buf = Buffer::empty(total);
        let punch = Rect::new(32, 18, 12, 6);
        for y in punch.top()..punch.bottom() {
            for x in punch.left()..punch.right() {
                buf[(x, y)].set_symbol("P");
            }
        }
        let canopy_screen = (canvas.left() + 20, canvas.top() + 19);
        render::paint_workshop(
            &mut buf,
            &sim,
            &out,
            canvas,
            Some(punch),
            true,
            false,
            false,
            false,
            Some(canopy_screen),
        );

        // Extract visible text inside canvas (outside punch) and verify title + flavor line.
        let mut rendered = String::new();
        for y in canvas.top()..canvas.bottom() {
            for x in canvas.left()..canvas.right() {
                rendered.push_str(buf[(x, y)].symbol());
            }
            rendered.push('\n');
        }
        assert!(
            rendered.contains("Timber Tree"),
            "tooltip must display Timber Tree title:\n{rendered}"
        );
        assert!(
            rendered.contains("Planks-to-be"),
            "tooltip must display tree reading flavor:\n{rendered}"
        );

        // Every cell inside focus_punch must remain completely untouched.
        for y in punch.top()..punch.bottom() {
            for x in punch.left()..punch.right() {
                assert_eq!(
                    buf[(x, y)].symbol(),
                    "P",
                    "tooltip must never paint over focus_punch at ({x}, {y})"
                );
            }
        }

        // 2. When pixel_living_active is true and hovering inside the Living Space,
        // the tooltip must dock cleanly OUTSIDE living_inner so Kitty graphics stay intact.
        let l = out.zones.living;
        let living_inner = Rect::new(
            canvas.left() + l.x + 1,
            canvas.top() + l.y + 1,
            l.w.saturating_sub(2),
            l.h.saturating_sub(2),
        );
        let mut buf_px = Buffer::empty(total);
        for y in living_inner.top()..living_inner.bottom() {
            for x in living_inner.left()..living_inner.right() {
                buf_px[(x, y)].set_symbol("K");
            }
        }
        let hover_inside_living = (
            living_inner.left() + living_inner.width / 2,
            living_inner.top() + living_inner.height / 2,
        );
        render::paint_workshop(
            &mut buf_px,
            &sim,
            &out,
            canvas,
            None,
            true,
            false,
            false,
            true,
            Some(hover_inside_living),
        );

        // Verify tooltip still rendered outside living_inner AND zero Kitty cells were touched.
        let mut has_rounded_corner = false;
        for y in canvas.top()..canvas.bottom() {
            for x in canvas.left()..canvas.right() {
                if buf_px[(x, y)].symbol() == "╭" {
                    has_rounded_corner = true;
                }
            }
        }
        assert!(
            has_rounded_corner,
            "tooltip for pixel Living Space must render outside living_screen"
        );
        for y in living_inner.top()..living_inner.bottom() {
            for x in living_inner.left()..living_inner.right() {
                assert_ne!(
                    buf_px[(x, y)].symbol(),
                    "╭",
                    "tooltip must never overlap pixel Living Space at ({x}, {y})"
                );
                assert_ne!(
                    buf_px[(x, y)].symbol(),
                    "│",
                    "tooltip border must never overlap pixel Living Space at ({x}, {y})"
                );
            }
        }
    }
}
