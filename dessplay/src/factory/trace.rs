//! Deterministic input-only telemetry recorder and time-travel replayer.
//!
//! Strictly privacy-safe: NEVER records raw chat strings, speaker names, or
//! filenames. Records only periodic deflated [`TraceKeyframe`]s (every 5 min
//! active sim + session start + resize) and sparse external input [`TraceDelta`]s
//! (ore-class coordinates, viewport/focus changes, remote sync snapshots, and
//! high-level AI decision marks). Every batch is `postcard` + `flate2` deflate
//! compressed and hard-capped at `<= 32 KiB`.

use std::fmt;
use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};

use crate::factory::FactorySim;
use crate::factory::brain::{Brain, DirectorMode};
use crate::factory::catalog::{Catalog, ItemId};
use crate::factory::chat_mine::{ChatQuarry, ChatScanCell, ChatScanRow};
use crate::factory::depot::RemoteSyncSnapshot;
use crate::factory::persist::LocalDepotBridge;
use crate::factory::world::{KineticNetworkInfo, World};

/// Trace wire payload format version.
pub const TRACE_FORMAT_VERSION: u16 = 5;

/// Hard per-batch compressed ceiling matching `dessplay-rendezvous` (`32 KiB`).
pub const MAX_TRACE_BATCH_BYTES: usize = 32 * 1024;

/// Periodic keyframe cadence in 4 Hz ticks (`5 min = 1,200 ticks`).
pub const KEYFRAME_INTERVAL_TICKS: u64 = 1_200;

/// Routine trace batch flush cadence (`45s`, well inside server 1/15s token bucket).
pub const TRACE_FLUSH_INTERVAL_MS: u64 = 45_000;

/// One compressed trace batch ready for `ServerControl::FactoryTraceBatch`
/// (or returned from `ServerControl::FactoryTraceDumpChunk`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawTraceChunk {
    /// Random session identifier.
    pub session_id: u64,
    /// Monotonic batch sequence number within the session.
    pub seq: u32,
    /// Earliest wall timestamp (ms) inside `payload`.
    pub first_wall_ms: u64,
    /// Latest wall timestamp (ms) inside `payload`.
    pub last_wall_ms: u64,
    /// Deflate-compressed `postcard(TraceBatchPayload)`, strictly `<= 32 KiB`.
    pub payload: Vec<u8>,
}

/// Privacy-safe anonymized chat ore layout snapshot (ZERO raw chat text/names).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnonymizedChatSample {
    /// Content hashes of visible rows (for positional scroll alignment).
    pub row_hashes: Vec<u64>,
    /// Anonymized `(row_idx, col, ore_item_id, display_width)` cells.
    pub ore_cells: Vec<(u8, u8, u16, u8)>,
}

/// Full deterministic state snapshot allowing O(1) time-travel seek.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TraceKeyframe {
    /// Catalog FNV-1a fingerprint.
    pub catalog_hash: u64,
    /// Exact simulation tick at keyframe capture.
    pub sim_tick: u64,
    /// Wall clock timestamp (ms).
    pub wall_ms: u64,
    /// Current viewport `(w, h)`.
    pub viewport: (u16, u16),
    /// Active focused-pane punch-through rect `(x, y, w, h)`, if any.
    pub focus_punch: Option<(u16, u16, u16, u16)>,
    /// Whether workshop sim was active.
    pub active: bool,
    /// Deterministic RNG seed state (`rng_seed ^ sim_tick`).
    pub rng_seed: u64,
    /// Full factory world snapshot.
    pub world: World,
    /// Chat quarry depletion masks.
    pub quarry: ChatQuarry,
    /// Latest active anonymized chat ore layout at keyframe capture (keeps every
    /// keyframe self-contained across steady chat and server FIFO ring eviction).
    pub chat_sample: Option<AnonymizedChatSample>,
    /// Local off-screen Vault snapshot.
    pub depot: LocalDepotBridge,
    /// Postcard-encoded `Brain` snapshot.
    pub brain_blob: Vec<u8>,
}

/// Sparse external input or high-level decision mark (silent ticks = 0 bytes!).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TraceDelta {
    /// Anonymized upper-third chat ore layout — ZERO raw chat text or names!
    ChatOreSample {
        /// Tick when sampled.
        tick: u64,
        /// Wall timestamp (ms).
        wall_ms: u64,
        /// Content hashes of visible rows (for positional scroll alignment).
        row_hashes: Vec<u64>,
        /// Anonymized `(row_idx, col, ore_item_id, display_width)` cells.
        ore_cells: Vec<(u8, u8, u16, u8)>,
    },
    /// Viewport size, focus punch-through, or active-flag transition.
    ViewportOrFocus {
        /// Tick of change.
        tick: u64,
        /// Wall timestamp (ms).
        wall_ms: u64,
        /// New viewport `(w, h)`.
        viewport: (u16, u16),
        /// New focus punch-through rect `(x, y, w, h)`.
        focus_punch: Option<(u16, u16, u16, u16)>,
        /// Active flag.
        active: bool,
    },
    /// Incoming CRDT + presence sync snapshot.
    RemoteSync {
        /// Tick of arrival.
        tick: u64,
        /// Wall timestamp (ms).
        wall_ms: u64,
        /// Replicated depot + presence view.
        snapshot: RemoteSyncSnapshot,
    },
    /// Sparse AI decision transition for instant grepping without rendering.
    DecisionMark {
        /// Tick of transition.
        tick: u64,
        /// Wall timestamp (ms).
        wall_ms: u64,
        /// Active `Director` mode.
        mode: DirectorMode,
        /// Concise goal string.
        goal: String,
        /// Active top task label for Isako.
        top_task: Option<String>,
        /// Bitmask (`bit 0 = overstressed`, `bit 1 = resize_evac`, `bit 2 = escrow_active`).
        fault_flags: u8,
    },
}

/// One record inside a [`TraceBatchPayload`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum TraceRecord {
    /// Full state keyframe.
    Keyframe(Box<TraceKeyframe>),
    /// Sparse external input or decision transition.
    Delta(TraceDelta),
}

impl TraceRecord {
    /// Wall timestamp (ms) of this record.
    pub fn wall_ms(&self) -> u64 {
        match self {
            Self::Keyframe(k) => k.wall_ms,
            Self::Delta(
                TraceDelta::ChatOreSample { wall_ms, .. }
                | TraceDelta::ViewportOrFocus { wall_ms, .. }
                | TraceDelta::RemoteSync { wall_ms, .. }
                | TraceDelta::DecisionMark { wall_ms, .. },
            ) => *wall_ms,
        }
    }

    /// Simulation tick of this record.
    pub fn sim_tick(&self) -> u64 {
        match self {
            Self::Keyframe(k) => k.sim_tick,
            Self::Delta(
                TraceDelta::ChatOreSample { tick, .. }
                | TraceDelta::ViewportOrFocus { tick, .. }
                | TraceDelta::RemoteSync { tick, .. }
                | TraceDelta::DecisionMark { tick, .. },
            ) => *tick,
        }
    }
}

/// Postcard-serialized container compressed inside [`RawTraceChunk::payload`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TraceBatchPayload {
    /// Format version (`TRACE_FORMAT_VERSION`).
    pub version: u16,
    /// Chronological trace records.
    pub records: Vec<TraceRecord>,
}

/// Trace encode/decode/replay error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceError(pub String);

impl fmt::Display for TraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TraceError {}

/// Stateful client-side trace recorder attached to [`FactorySim`].
#[derive(Clone, Debug)]
pub struct TraceRecorder {
    session_id: u64,
    next_seq: u32,
    pending: Vec<TraceRecord>,
    last_keyframe_tick: Option<u64>,
    last_flush_ms: Option<u64>,
    last_chat_fingerprint: Option<u64>,
    last_chat_sample: Option<AnonymizedChatSample>,
    last_viewport: (u16, u16),
    last_focus_punch: Option<(u16, u16, u16, u16)>,
    last_active: bool,
    last_decision_sig: (DirectorMode, String, u8),
}

impl TraceRecorder {
    /// Create a new trace recorder for `session_id`.
    pub fn new(session_id: u64) -> Self {
        Self {
            session_id,
            next_seq: 0,
            pending: Vec::new(),
            last_keyframe_tick: None,
            last_flush_ms: None,
            last_chat_fingerprint: None,
            last_chat_sample: None,
            last_viewport: (0, 0),
            last_focus_punch: None,
            last_active: false,
            last_decision_sig: (DirectorMode::SpeedUpMacro, String::new(), 0),
        }
    }

    /// Record sparse external inputs (`ChatOreSample`, `ViewportOrFocus`) BEFORE
    /// `step_one_tick` runs so `TraceReplayer` feeds them on the exact same tick!
    #[allow(clippy::too_many_arguments)]
    pub fn observe_pre_step(
        &mut self,
        catalog: &Catalog,
        tick: u64,
        wall_ms: u64,
        viewport: (u16, u16),
        focus_punch: Option<(u16, u16, u16, u16)>,
        active: bool,
        chat_rows: &[ChatScanRow],
    ) {
        if self.last_viewport != (0, 0)
            && (viewport != self.last_viewport
                || focus_punch != self.last_focus_punch
                || active != self.last_active)
        {
            self.pending
                .push(TraceRecord::Delta(TraceDelta::ViewportOrFocus {
                    tick,
                    wall_ms,
                    viewport,
                    focus_punch,
                    active,
                }));
        }

        if !chat_rows.is_empty() {
            let fp = Some(chat_rows_fingerprint(chat_rows));
            if fp != self.last_chat_fingerprint {
                self.last_chat_fingerprint = fp;
                let row_hashes: Vec<u64> = chat_rows.iter().map(|r| r.hash64).collect();
                let mut ore_cells = Vec::new();
                for (r_idx, row) in chat_rows.iter().enumerate() {
                    for &cell in &row.cells {
                        if let Some(ore_id) = ChatQuarry::classify_cell(catalog, cell) {
                            ore_cells.push((r_idx as u8, cell.col, ore_id.0, cell.width));
                        }
                    }
                }
                self.last_chat_sample = Some(AnonymizedChatSample {
                    row_hashes: row_hashes.clone(),
                    ore_cells: ore_cells.clone(),
                });
                self.pending
                    .push(TraceRecord::Delta(TraceDelta::ChatOreSample {
                        tick,
                        wall_ms,
                        row_hashes,
                        ore_cells,
                    }));
            }
        } else if active && self.last_chat_sample.is_some() {
            // Active workshop switched to empty chat: clear cached sample and
            // record the empty transition so replay stops mining chat rows too.
            self.last_chat_fingerprint = None;
            self.last_chat_sample = None;
            self.pending
                .push(TraceRecord::Delta(TraceDelta::ChatOreSample {
                    tick,
                    wall_ms,
                    row_hashes: Vec::new(),
                    ore_cells: Vec::new(),
                }));
        }
    }

    /// Record a post-step keyframe if needed (initial frame, every 5 min active,
    /// or resize) and any changed AI `DecisionMark`.
    #[allow(clippy::too_many_arguments)]
    pub fn observe_post_step(
        &mut self,
        catalog: &Catalog,
        world: &World,
        brain: &Brain,
        quarry: &ChatQuarry,
        depot: &LocalDepotBridge,
        rng_seed: u64,
        wall_ms: u64,
        viewport: (u16, u16),
        focus_punch: Option<(u16, u16, u16, u16)>,
        active: bool,
    ) {
        let resized = self.last_viewport != (0, 0) && self.last_viewport != viewport;
        let need_kf = match self.last_keyframe_tick {
            None => true,
            Some(prev) => resized || world.tick.saturating_sub(prev) >= KEYFRAME_INTERVAL_TICKS,
        };
        if need_kf && let Ok(brain_blob) = postcard::to_allocvec(brain) {
            self.pending
                .push(TraceRecord::Keyframe(Box::new(TraceKeyframe {
                    catalog_hash: catalog.hash,
                    sim_tick: world.tick,
                    wall_ms,
                    viewport,
                    focus_punch,
                    active,
                    rng_seed,
                    world: world.clone(),
                    quarry: quarry.clone(),
                    chat_sample: self.last_chat_sample.clone(),
                    depot: depot.clone(),
                    brain_blob,
                })));
            self.last_keyframe_tick = Some(world.tick);
        }
        self.last_viewport = viewport;
        self.last_focus_punch = focus_punch;
        self.last_active = active;

        // Sparse AI DecisionMark on mode/goal/fault transition.
        let mut flags = 0u8;
        if world.networks.iter().any(|n| n.overstressed) {
            flags |= 1;
        }
        if world
            .ghosts
            .values()
            .any(|g| matches!(g, crate::factory::world::GhostOp::DeconstructSurface))
        {
            flags |= 2;
        }
        if world.macro_project.is_some() {
            flags |= 4;
        }
        let sig = (brain.mode, brain.active_goal_label.clone(), flags);
        if sig != self.last_decision_sig {
            self.last_decision_sig = sig;
            let top_task = brain
                .workers
                .first()
                .and_then(|w| w.stack.last())
                .map(|t| format!("{t:?}"));
            self.pending
                .push(TraceRecord::Delta(TraceDelta::DecisionMark {
                    tick: world.tick,
                    wall_ms,
                    mode: brain.mode,
                    goal: brain.active_goal_label.clone(),
                    top_task,
                    fault_flags: flags,
                }));
        }
    }

    /// Record an incoming CRDT remote sync snapshot for deterministic replay.
    pub fn record_remote_sync(&mut self, tick: u64, wall_ms: u64, snapshot: RemoteSyncSnapshot) {
        self.pending
            .push(TraceRecord::Delta(TraceDelta::RemoteSync {
                tick,
                wall_ms,
                snapshot,
            }));
    }

    /// Emit a deflated `<= 32 KiB` [`RawTraceChunk`] when due (`>= 45s` or `force == true`,
    /// or immediately if pending buffer nears the 32 KiB wire cap).
    pub fn take_batch(&mut self, now_ms: u64, force: bool) -> Option<RawTraceChunk> {
        if self.pending.is_empty() {
            return None;
        }
        let due = force
            || self.pending.len() >= 64
            || self
                .last_flush_ms
                .is_none_or(|prev| now_ms.saturating_sub(prev) >= TRACE_FLUSH_INTERVAL_MS);
        if !due {
            return None;
        }

        // Fit maximum prefix of `self.pending` within `MAX_TRACE_BATCH_BYTES`.
        let mut take_n = self.pending.len();
        let mut encoded = Vec::new();
        while take_n > 0 {
            let batch = TraceBatchPayload {
                version: TRACE_FORMAT_VERSION,
                records: self.pending[..take_n].to_vec(),
            };
            if let Ok(bytes) = encode_payload(&batch)
                && bytes.len() <= MAX_TRACE_BATCH_BYTES
            {
                encoded = bytes;
                break;
            }
            take_n = (take_n / 2).max(1);
            if take_n == 1 {
                // Single record fallback check.
                let single = TraceBatchPayload {
                    version: TRACE_FORMAT_VERSION,
                    records: self.pending[..1].to_vec(),
                };
                match encode_payload(&single) {
                    Ok(bytes) if bytes.len() <= MAX_TRACE_BATCH_BYTES => {
                        encoded = bytes;
                    }
                    _ => {
                        // Drop oversized pathological single record cleanly.
                        self.pending.remove(0);
                        return None;
                    }
                }
                break;
            }
        }

        let drained: Vec<TraceRecord> = self.pending.drain(..take_n).collect();
        let first_wall_ms = drained.first().map_or(now_ms, TraceRecord::wall_ms);
        let last_wall_ms = drained.last().map_or(now_ms, TraceRecord::wall_ms);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.last_flush_ms = Some(now_ms);

        Some(RawTraceChunk {
            session_id: self.session_id,
            seq,
            first_wall_ms,
            last_wall_ms,
            payload: encoded,
        })
    }
}

/// Diagnostic inspection snapshot produced by [`TraceReplayer::inspect_summary`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayInspector {
    /// Current replayed simulation tick.
    pub sim_tick: u64,
    /// Current replayed wall timestamp (ms).
    pub wall_ms: u64,
    /// Viewport `(w, h)`.
    pub viewport: (u16, u16),
    /// Focused-pane punch-through rect `(x, y, w, h)`.
    pub focus_punch: Option<(u16, u16, u16, u16)>,
    /// Active `Director` mode.
    pub mode: DirectorMode,
    /// Active goal string.
    pub goal: String,
    /// Top task on Isako's reactive stack.
    pub top_task: Option<String>,
    /// Placed machine count.
    pub machines: usize,
    /// Pending ghost count (both planes).
    pub ghosts: usize,
    /// Active kinetic networks.
    pub networks: Vec<KineticNetworkInfo>,
    /// Recent `DecisionMark` transitions up to this timestamp.
    pub recent_marks: Vec<String>,
}

/// Deterministic time-travel trace replayer (`< 5 ms` seek from nearest keyframe).
#[derive(Debug)]
pub struct TraceReplayer {
    catalog: Catalog,
    records: Vec<TraceRecord>,
    sim: Option<FactorySim>,
    current_wall_ms: u64,
    current_viewport: (u16, u16),
    current_focus: Option<(u16, u16, u16, u16)>,
    current_active: bool,
    current_chat: Vec<ChatScanRow>,
    recent_marks: Vec<String>,
}

impl TraceReplayer {
    /// Inflate, verify, and index a sequence of [`RawTraceChunk`]s, cleanly
    /// skipping older-schema / mismatched-version / mismatched-catalog chunks
    /// from prior client builds and returning `Err` only if no compatible
    /// chunks remain.
    pub fn load_chunks(catalog: Catalog, chunks: &[RawTraceChunk]) -> Result<Self, TraceError> {
        let mut records = Vec::new();
        let mut last_err: Option<TraceError> = None;
        for chunk in chunks {
            let payload = match decode_payload(&chunk.payload) {
                Ok(p) => p,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            if payload.version != TRACE_FORMAT_VERSION {
                last_err = Some(TraceError(format!(
                    "unsupported trace format version {}",
                    payload.version
                )));
                continue;
            }
            let hash_mismatch = payload.records.iter().any(|rec| {
                matches!(
                    rec,
                    TraceRecord::Keyframe(kf) if kf.catalog_hash != catalog.hash
                )
            });
            if hash_mismatch {
                last_err = Some(TraceError(format!(
                    "catalog hash mismatch against current {:#x}",
                    catalog.hash
                )));
                continue;
            }
            records.extend(payload.records);
        }
        if records.is_empty()
            && let Some(err) = last_err
        {
            return Err(err);
        }
        records.sort_by_key(|r| (r.wall_ms(), r.sim_tick()));
        Ok(Self {
            catalog,
            records,
            sim: None,
            current_wall_ms: 0,
            current_viewport: (62, 28),
            current_focus: None,
            current_active: true,
            current_chat: Vec::new(),
            recent_marks: Vec::new(),
        })
    }

    /// Seek deterministically to `target_wall_ms` by restoring the nearest
    /// [`TraceKeyframe`] `<= target_wall_ms` and fast-forwarding all deltas.
    pub fn seek_to(&mut self, target_wall_ms: u64) -> Result<&FactorySim, TraceError> {
        let kf_idx = self
            .records
            .iter()
            .enumerate()
            .rev()
            .find(|(_, r)| matches!(r, TraceRecord::Keyframe(_)) && r.wall_ms() <= target_wall_ms)
            .map(|(i, _)| i)
            .ok_or_else(|| {
                TraceError(format!(
                    "no keyframe found at or before {target_wall_ms} ms"
                ))
            })?;

        let TraceRecord::Keyframe(kf) = &self.records[kf_idx] else {
            return Err(TraceError("expected keyframe".to_string()));
        };

        let brain: Brain = postcard::from_bytes(&kf.brain_blob)
            .map_err(|e| TraceError(format!("brain decode error: {e}")))?;
        let mut sim = FactorySim::from_replayed_parts(
            self.catalog.clone(),
            kf.world.clone(),
            brain,
            kf.quarry.clone(),
            kf.depot.clone(),
            kf.rng_seed,
        );
        self.current_wall_ms = kf.wall_ms;
        self.current_viewport = kf.viewport;
        self.current_focus = kf.focus_punch;
        self.current_active = kf.active;
        // Hydrate active anonymized chat layout from the self-contained keyframe
        // (surviving both steady chat and server FIFO ring eviction), falling back
        // to the latest prior `ChatOreSample` if a keyframe had no embedded sample.
        // Do NOT reset `sim.quarry`: `kf.quarry` already holds exact masks at `kf.sim_tick`.
        self.current_chat = if let Some(sample) = &kf.chat_sample {
            reconstruct_chat_rows(&self.catalog, &sample.row_hashes, &sample.ore_cells)
        } else {
            self.records[..kf_idx]
                .iter()
                .rev()
                .find_map(|r| match r {
                    TraceRecord::Delta(TraceDelta::ChatOreSample {
                        row_hashes,
                        ore_cells,
                        ..
                    }) => Some(reconstruct_chat_rows(&self.catalog, row_hashes, ore_cells)),
                    _ => None,
                })
                .unwrap_or_default()
        };
        self.recent_marks.clear();

        // Replay all deltas between `kf_idx + 1` and `target_wall_ms`.
        for rec in &self.records[(kf_idx + 1)..] {
            if rec.wall_ms() > target_wall_ms {
                break;
            }
            let target_tick = rec.sim_tick();
            while sim.world.tick < target_tick {
                sim.step_one_tick(&self.current_chat);
            }
            match rec {
                TraceRecord::Keyframe(_) => {}
                TraceRecord::Delta(TraceDelta::ChatOreSample {
                    wall_ms,
                    row_hashes,
                    ore_cells,
                    ..
                }) => {
                    // Recorded pre-step at `wall_ms`; keep the tick at `wall_ms` unstepped
                    // so `extra_ticks` (or a subsequent post-step record) runs it with this chat.
                    self.current_wall_ms = if self.current_active {
                        wall_ms.saturating_sub(crate::factory::SIM_TICK_MS)
                    } else {
                        *wall_ms
                    };
                    self.current_chat = reconstruct_chat_rows(&self.catalog, row_hashes, ore_cells);
                    if !self.current_chat.is_empty() {
                        sim.quarry.sync_rows(&self.current_chat);
                    }
                }
                TraceRecord::Delta(TraceDelta::ViewportOrFocus {
                    wall_ms,
                    viewport,
                    focus_punch,
                    active,
                    ..
                }) => {
                    self.current_viewport = *viewport;
                    self.current_focus = *focus_punch;
                    self.current_active = *active;
                    self.current_wall_ms = if *active {
                        wall_ms.saturating_sub(crate::factory::SIM_TICK_MS)
                    } else {
                        *wall_ms
                    };
                    crate::factory::layout::handle_resize(
                        &self.catalog,
                        &mut sim.world,
                        viewport.0,
                        viewport.1,
                    );
                }
                TraceRecord::Delta(TraceDelta::RemoteSync {
                    wall_ms, snapshot, ..
                }) => {
                    self.current_wall_ms = *wall_ms;
                    sim.apply_remote_sync(snapshot, *wall_ms);
                }
                TraceRecord::Delta(TraceDelta::DecisionMark {
                    tick,
                    wall_ms,
                    mode,
                    goal,
                    fault_flags,
                    ..
                }) => {
                    self.current_wall_ms = *wall_ms;
                    if self.recent_marks.len() >= 10 {
                        self.recent_marks.remove(0);
                    }
                    self.recent_marks.push(format!(
                        "t={tick} [{mode:?}] {goal} (flags={fault_flags:#x})"
                    ));
                }
            }
        }

        // Advance remaining ticks between last delta and `target_wall_ms` (at 4 Hz = 250 ms)
        // only while the workshop is active.
        if self.current_active {
            let extra_ticks =
                target_wall_ms.saturating_sub(self.current_wall_ms) / crate::factory::SIM_TICK_MS;
            for _ in 0..extra_ticks.min(KEYFRAME_INTERVAL_TICKS) {
                sim.step_one_tick(&self.current_chat);
            }
        }
        self.current_wall_ms = target_wall_ms;
        self.sim = Some(sim);
        self.sim
            .as_ref()
            .ok_or_else(|| TraceError("replay state missing".to_string()))
    }

    /// Advance the currently replayed simulation by 1 tick for interactive stepping.
    pub fn step_one_tick(&mut self) -> Option<&FactorySim> {
        let sim = self.sim.as_mut()?;
        sim.step_one_tick(&self.current_chat);
        self.current_wall_ms = self
            .current_wall_ms
            .saturating_add(crate::factory::SIM_TICK_MS);
        self.sim.as_ref()
    }

    /// Borrow the active replayed [`FactorySim`].
    pub fn sim(&self) -> Option<&FactorySim> {
        self.sim.as_ref()
    }

    /// Build a structured inspector summary for CLI / TUI debugging.
    pub fn inspect_summary(&self) -> Option<ReplayInspector> {
        let sim = self.sim.as_ref()?;
        let top_task = sim
            .brain
            .workers
            .first()
            .and_then(|w| w.stack.last())
            .map(|t| format!("{t:?}"));
        Some(ReplayInspector {
            sim_tick: sim.world.tick,
            wall_ms: self.current_wall_ms,
            viewport: self.current_viewport,
            focus_punch: self.current_focus,
            mode: sim.brain.mode,
            goal: sim.brain.active_goal_label.clone(),
            top_task,
            machines: sim.world.machines.len(),
            ghosts: sim.world.total_ghosts(),
            networks: sim.world.networks.clone(),
            recent_marks: self.recent_marks.clone(),
        })
    }

    /// Generate a ready-to-paste Rust regression test snippet reproducing the
    /// currently replayed frame and conservation invariant.
    pub fn export_regression_test_snippet(&self, test_name: &str) -> Option<String> {
        let sim = self.sim.as_ref()?;
        let save_b64 = sim.save_base64().ok()?;
        Some(format!(
            "#[test]\nfn {test_name}() -> Result<(), String> {{\n    let cat = Catalog::load_default().map_err(|e| e.to_string())?;\n    let mut sim = FactorySim::restore_base64({save_b64:?}, cat).map_err(|e| e.to_string())?;\n    for _ in 0..400 {{ sim.step_one_tick(&[]); }}\n    sim.assert_conservation().map_err(|e| e.to_string())?;\n    Ok(())\n}}\n"
        ))
    }

    /// Earliest and latest wall timestamps covered by the loaded trace chunks.
    pub fn time_bounds(&self) -> Option<(u64, u64)> {
        let first = self.records.first()?.wall_ms();
        let last = self.records.last()?.wall_ms();
        Some((first, last))
    }
}

/// Reconstruct anonymized [`ChatScanRow`]s from `(row_hashes, ore_cells)` using
/// canonical single chars per ore class — reproducing exact `ChatQuarry::classify_cell`
/// results with ZERO raw chat text ever stored!
fn reconstruct_chat_rows(
    catalog: &Catalog,
    row_hashes: &[u64],
    ore_cells: &[(u8, u8, u16, u8)],
) -> Vec<ChatScanRow> {
    let mut rows: Vec<ChatScanRow> = row_hashes
        .iter()
        .map(|&h| ChatScanRow {
            hash64: h,
            cells: Vec::new(),
        })
        .collect();
    for &(r_idx, col, ore_raw, width) in ore_cells {
        let Some(row) = rows.get_mut(usize::from(r_idx)) else {
            continue;
        };
        let ore_id = ItemId(ore_raw);
        let ch = catalog
            .ores
            .iter()
            .find(|o| o.item == ore_id)
            .and_then(|o| o.chars.first().copied())
            .unwrap_or('a');
        row.cells.push(ChatScanCell {
            col,
            ch,
            width: width.max(1),
            in_upper_run: false,
        });
    }
    rows
}

fn chat_rows_fingerprint(rows: &[ChatScanRow]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for r in rows {
        for b in r.hash64.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn encode_payload(batch: &TraceBatchPayload) -> Result<Vec<u8>, TraceError> {
    let raw = postcard::to_allocvec(batch)
        .map_err(|e| TraceError(format!("trace postcard encode error: {e}")))?;
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw)
        .map_err(|e| TraceError(format!("trace deflate error: {e}")))?;
    enc.finish()
        .map_err(|e| TraceError(format!("trace deflate finish error: {e}")))
}

fn decode_payload(bytes: &[u8]) -> Result<TraceBatchPayload, TraceError> {
    let mut dec = DeflateDecoder::new(bytes);
    let mut raw = Vec::new();
    dec.read_to_end(&mut raw)
        .map_err(|e| TraceError(format!("trace inflate error: {e}")))?;
    postcard::from_bytes(&raw).map_err(|e| TraceError(format!("trace postcard decode error: {e}")))
}
