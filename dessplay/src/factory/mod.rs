//! Pure headless Houseguest v2 ("Isako's Workshop") factory simulation kernel.
//!
//! Zero dependency on `ratatui`, `tokio`, or `crdts`: completely deterministic,
//! integer-only (`u16` coords, `u32` local counts, `u64` ticks & conservation
//! ledgers, Q8 fixed-point speeds), driven at `4 Hz` (`250 ms/tick`) with an
//! explicit [`FactorySim::step`] facade for `ui/factory_view/` and `proptest`.

pub mod brain;
pub mod catalog;
pub mod chat_mine;
pub mod depot;
pub mod layout;
pub mod persist;
pub mod trace;
pub mod world;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};

use rand::SeedableRng;
use rand::rngs::SmallRng;
use serde::{Deserialize, Serialize};

use crate::factory::brain::{Brain, DirectorMode, WorkerKind};
pub use crate::factory::catalog::GridScale;
use crate::factory::catalog::{
    Catalog, CatalogError, ItemId, LivingSlot, MachineBehavior, MojoTier, PropId,
};
use crate::factory::chat_mine::{ChatQuarry, ChatScanRow};
use crate::factory::depot::{
    CommsEntry, FactoryDepotManifest, RemoteSyncSnapshot, SlipstreamState,
};
use crate::factory::layout::handle_resize;
pub use crate::factory::persist::{FACTORY_SAVE_VERSION, PersistError};
use crate::factory::persist::{FactorySaveEnvelope, LocalDepotBridge};
use crate::factory::trace::{RawTraceChunk, TraceRecorder};
pub use crate::factory::world::BuildLogEntry;
use crate::factory::world::{FxEvent, GhostOp, KineticNetworkInfo, Pos, Rect, World, ZoneRects};

/// Fixed simulation tick duration in milliseconds (`4 Hz = 250 ms`).
pub const SIM_TICK_MS: u64 = 250;

/// Per-frame external input fed into [`FactorySim::step`].
#[derive(Clone, Debug, Default)]
pub struct SimInput {
    /// Current right-half terminal viewport size `(cols, rows)`.
    pub viewport: (u16, u16),
    /// Monotonic timestamp in milliseconds (injected — zero wall-clock reads).
    pub now_ms: u64,
    /// Upper-third chat rows sampled from the rendered frame buffer.
    pub chat_rows: Vec<ChatScanRow>,
    /// Whether the workshop simulation should actively advance this frame.
    pub active: bool,
}

/// Concise header & status telemetry for the workshop HUD / trace inspector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderTelemetry {
    /// Current 4 Hz simulation tick.
    pub tick: u64,
    /// Active `Director` mode.
    pub mode: DirectorMode,
    /// Concise goal string (e.g. `"Bootstrap Smelter"`, `"Encoder Sanctum (42%)"`).
    pub goal: String,
    /// Active `ProjectEscrow` progress in basis points (`0..=10000`), if any.
    pub escrow_bps: Option<u16>,
    /// Total active kinetic SU supplied vs demanded across all networks.
    pub total_supply_su: u32,
    /// Total SU demanded across enabled machines.
    pub total_demand_su: u32,
    /// True if any kinetic network is currently overstressed.
    pub any_overstressed: bool,
    /// Active Living Space carve-out tier (`1..=3`).
    pub room_tier: u8,
    /// Active Mojo firmware tier.
    pub mojo_tier: MojoTier,
    /// Active focus multiplier in Q8 (`256 = 1.0×`).
    pub focus_q8: u16,
    /// Latest active micro-bark text (if any in `fx_ring`).
    pub latest_bark: Option<String>,
}

/// Living Space sprite pose selector for high-res Kitty/Halfblocks rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LivingPose {
    /// Isako standing idle in the Living Space.
    #[default]
    Stand,
    /// Isako walking animation frame 1.
    Walk1,
    /// Isako walking animation frame 2.
    Walk2,
    /// Isako tinkering / hand-crafting at the alcove workbench desk.
    Desk,
    /// Isako relaxing on the sofa / enjoying a provision break inside Living Space.
    Sofa,
    /// Isako pulling her cyber-visor down/up on crossing the Living Space threshold.
    Visor,
    /// Mojo happily bouncing / patrolling.
    MojoBounce,
    /// Mojo celebrating a kirabug treat speed boost.
    MojoTreat,
    /// Mojo napping inside the Living Space.
    MojoSleep,
}

/// Lightweight worker snapshot exposed to `ui/factory_view/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerView {
    /// Worker index (`0` = Isako, `1..` = Mojos).
    pub id: u8,
    /// Isako vs Mojo.
    pub kind: WorkerKind,
    /// Grid position.
    pub pos: Pos,
    /// When actively mining a live upper-third chat cell, its `(col, row)` inside
    /// the chat inner area so `ui/factory_view` draws Isako directly inside chat!
    pub chat_pos: Option<(u16, u16)>,
    /// Visible item currently carried in-hand / hauled (for rendering `ItemDef::code`
    /// above Isako's hands and above carrying Mojos).
    pub carrying: Option<ItemId>,
    /// True iff currently inside `zones.living` (drives `easel` ↔ Unicode threshold switch!).
    pub in_living: bool,
    /// Semantic Living Space sprite pose for this worker on the current tick.
    pub living_pose: LivingPose,
    /// True for `1–2` ticks whenever this worker crosses the `zones.living` boundary.
    pub threshold_crossing: bool,
    /// True iff this worker is currently taking a leisure swim on a `SurfaceTile::Water` tile.
    pub swimming: bool,
    /// True iff actively executing a hand-craft, mining strike, or build task.
    pub busy: bool,
}

/// Compact workshop stock summary for HUD telemetry (`W:12 L:4 24c` + active buff).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StockSummary {
    /// Total wood logs across workers, crates, outputs, and floor piles.
    pub wood: u32,
    /// Total wood planks across workers, crates, outputs, and floor piles.
    pub planks: u32,
    /// Total leather across workers, crates, outputs, and floor piles.
    pub leather: u32,
    /// Total sail cloth across workers, crates, outputs, and floor piles.
    pub sail_cloth: u32,
    /// Total `credit_scrip` held.
    pub credits: u32,
    /// Active trees planted in the Timber Grove.
    pub trees: u16,
    /// Active provision focus buff label (e.g. `"Canned Coffee"`), if any.
    pub active_provision: Option<String>,
}

/// One row of the `Inventory` HUD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InventoryLine {
    /// What it is.
    pub item: ItemId,
    /// Units in the whole workshop: carried, in machines and crates, and on the floor.
    pub total: u64,
    /// How many of those Isako is carrying herself.
    pub carried: u32,
}

/// Read-only output returned by [`FactorySim::step`] for `ui/factory_view/`.
#[derive(Clone, Debug)]
pub struct SimOutput {
    /// True iff at least one simulation tick ran (dirty-flag for paint gating).
    pub dirty: bool,
    /// Workshop header telemetry.
    pub telemetry: HeaderTelemetry,
    /// Active worker render states (including `in_living` threshold flag).
    pub workers: Vec<WorkerView>,
    /// Dynamic macro-zone rects (including top-right `living` & `threshold`).
    pub zones: ZoneRects,
    /// Non-destructive depleted column bitmasks for upper-third chat rows.
    pub depleted_chat_masks: Vec<u128>,
    /// Active VFX / spark / bark events.
    pub fx: Vec<FxEvent>,
    /// Installed Living Space props by slot.
    pub living_props: BTreeMap<LivingSlot, PropId>,
    /// Concise current action / multi-step dependency chain for Isako
    /// (e.g. `"Windmill › Wood Plank › Chop Tree"`).
    pub action_chain: String,
}

/// Complete headless Houseguest v2 simulation instance.
#[derive(Debug)]
pub struct FactorySim {
    /// Validated declarative catalog.
    pub catalog: Catalog,
    /// Deterministic factory grid, machines, kinetics, ghosts, and ledger.
    pub world: World,
    /// Unified `WorkerPool` + Dual-Track Pain-ROI `Director`.
    pub brain: Brain,
    /// Upper-third chat quarry state.
    pub quarry: ChatQuarry,
    /// Phase 1 local off-screen Vault (swappable for Phase 2 CRDT bridge).
    pub depot: LocalDepotBridge,
    /// Phase 2 4-friend Slipstream logistics, role negotiation & derived comms state.
    pub slipstream: SlipstreamState,
    /// Phase 2 deterministic input-only telemetry trace recorder.
    pub trace: TraceRecorder,
    /// Latest focused-pane punch-through rect (recorded into trace metadata).
    focus_punch: Option<(u16, u16, u16, u16)>,
    /// Base seed value for per-tick deterministic RNG derivation (exact replay!).
    rng_seed: u64,
    /// Last injected `now_ms` seen (for fixed-timestep 4 Hz accumulator).
    last_now_ms: Option<u64>,
    /// Sub-tick millisecond accumulator.
    accum_ms: u64,
}

impl FactorySim {
    /// Create a fresh Day-1 workshop with the embedded production `catalog.ron`.
    pub fn new(seed: u64, width: u16, height: u16) -> Result<Self, CatalogError> {
        let catalog = Catalog::load_default()?;
        Ok(Self::with_catalog(catalog, seed, width, height))
    }

    /// Create a fresh Day-1 workshop from a custom/scaled [`Catalog`].
    pub fn with_catalog(catalog: Catalog, seed: u64, width: u16, height: u16) -> Self {
        let world = World::new(&catalog, width, height);
        let brain = Brain::new(&catalog, &world);
        Self {
            catalog,
            world,
            brain,
            quarry: ChatQuarry::default(),
            depot: LocalDepotBridge::default(),
            slipstream: SlipstreamState::default(),
            trace: TraceRecorder::new(seed ^ 0x5452_4143_4531),
            focus_punch: None,
            rng_seed: seed,
            last_now_ms: None,
            accum_ms: 0,
        }
    }

    /// Construct a `FactorySim` from a decoded [`crate::factory::trace::TraceKeyframe`].
    pub(crate) fn from_replayed_parts(
        catalog: Catalog,
        world: World,
        brain: Brain,
        quarry: ChatQuarry,
        depot: LocalDepotBridge,
        rng_seed: u64,
    ) -> Self {
        Self {
            catalog,
            world,
            brain,
            quarry,
            depot,
            slipstream: SlipstreamState::default(),
            trace: TraceRecorder::new(rng_seed ^ 0x5452_4143_4531),
            focus_punch: None,
            rng_seed,
            last_now_ms: None,
            accum_ms: 0,
        }
    }

    /// Record the current UI focus punch-through rectangle `(x, y, w, h)` for trace replay.
    pub fn set_focus_punch(&mut self, punch: Option<(u16, u16, u16, u16)>) {
        self.focus_punch = punch;
    }

    /// Advance the simulation according to `input.now_ms` (fixed `250 ms` ticks,
    /// capped at 8 catch-up ticks per frame so pauses never cause CPU spikes).
    pub fn step(&mut self, input: &SimInput) -> SimOutput {
        handle_resize(
            &self.catalog,
            &mut self.world,
            input.viewport.0,
            input.viewport.1,
        );
        // Preserve quarry depletion masks when paused, modal-suppressed, or chat-focused
        // (empty `chat_rows` must never wipe depleted masks and allow infinite re-mining!).
        if input.active && !input.chat_rows.is_empty() {
            self.sync_chat(&input.chat_rows);
        }

        // Record pre-step external inputs (ore summary, viewport/focus) before stepping.
        self.trace.observe_pre_step(
            &self.catalog,
            self.world.tick,
            input.now_ms,
            input.viewport,
            self.focus_punch,
            input.active,
            &input.chat_rows,
        );

        let mut stepped = false;
        if input.active {
            let dt = match self.last_now_ms {
                Some(prev) => input.now_ms.saturating_sub(prev).min(SIM_TICK_MS * 8),
                None => SIM_TICK_MS,
            };
            self.last_now_ms = Some(input.now_ms);
            self.accum_ms = self.accum_ms.saturating_add(dt);

            while self.accum_ms >= SIM_TICK_MS {
                self.accum_ms -= SIM_TICK_MS;
                self.step_one_tick(&input.chat_rows);
                stepped = true;
            }
        } else {
            self.last_now_ms = Some(input.now_ms);
        }

        // Record post-step keyframe (at exact post-step `world.tick` & `now_ms`) + DecisionMark.
        self.trace.observe_post_step(
            &self.catalog,
            &self.world,
            &self.brain,
            &self.quarry,
            &self.depot,
            self.rng_seed,
            input.now_ms,
            input.viewport,
            self.focus_punch,
            input.active,
        );

        self.slipstream
            .sync_from_local_depot(&self.depot, self.world.room_tier);
        self.snapshot_output(stepped)
    }

    /// Align the quarry with the chat now on screen, carrying anyone standing in it
    /// along with their line as it scrolls.
    pub(crate) fn sync_chat(&mut self, chat_rows: &[ChatScanRow]) {
        let line_of = |row: u16| self.quarry.rows.get(usize::from(row)).map(|r| r.seq_id);
        let lines: Vec<Option<u64>> = self
            .brain
            .workers
            .iter()
            .map(|w| w.active_chat_pos.and_then(|(_, row)| line_of(row)))
            .collect();
        self.quarry.sync_rows(chat_rows);
        for (worker, line) in self.brain.workers.iter_mut().zip(lines) {
            if let Some((_, row)) = worker.active_chat_pos.as_mut()
                && let Some(now) = self.quarry.rows.iter().position(|r| Some(r.seq_id) == line)
            {
                *row = now as u16;
            }
        }
    }

    /// Advance exactly one deterministic `4 Hz` tick (used directly by tests and replay).
    pub fn step_one_tick(&mut self, chat_rows: &[ChatScanRow]) {
        self.world.tick_timers();
        self.world.step_machines_and_belts(&self.catalog);
        // Per-tick seed derivation guarantees 100% bit-exact RNG replay from ANY keyframe!
        let tick_seed = self
            .rng_seed
            .wrapping_add(self.world.tick.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut tick_rng = SmallRng::seed_from_u64(tick_seed);
        self.brain.step(
            &self.catalog,
            &mut self.world,
            &mut self.quarry,
            chat_rows,
            &mut self.depot,
            &mut tick_rng,
        );
    }

    /// Apply a remote CRDT + presence sync snapshot: merges monotonic counters,
    /// atomically claims incoming peer pods, ships surplus pods, and runs
    /// deterministic 4-friend export-role negotiation + derived `[ Slipstream Comms ]`.
    pub fn apply_remote_sync(&mut self, sync: &RemoteSyncSnapshot, wall_ms: u64) {
        self.trace
            .record_remote_sync(self.world.tick, wall_ms, sync.clone());

        // Derive wanted slugs (up to 3) from active macro_project remaining items.
        let wanted: Vec<String> = self
            .world
            .macro_project
            .as_ref()
            .map(|e| {
                e.required
                    .keys()
                    .filter(|&&id| e.remaining(id) > 0 && self.catalog.item(id).tradeable)
                    .take(3)
                    .map(|&id| self.catalog.item(id).slug.clone())
                    .collect()
            })
            .unwrap_or_default();

        // Candidate exportable specialties (tier 1..=4 tradeable intermediates).
        let candidates: Vec<String> = self
            .catalog
            .items
            .iter()
            .filter(|it| it.tradeable && it.tier >= 1)
            .map(|it| it.slug.clone())
            .collect();

        // Currently running produced slugs on placed processors.
        let mut running = std::collections::BTreeSet::new();
        for m in self.world.machines.values() {
            if !m.disabled
                && let Some(rid) = m.recipe
            {
                for &(oid, _) in &self.catalog.recipe(rid).outputs {
                    running.insert(self.catalog.item(oid).slug.clone());
                }
            }
        }

        // Quantized capability bid bucket (tier + active processors + canvas size).
        let proc_count = self
            .world
            .machines
            .values()
            .filter(|m| {
                matches!(
                    self.catalog.machine(m.kind).behavior,
                    MachineBehavior::Processor { .. }
                )
            })
            .count() as u16;
        let area_bucket =
            ((u32::from(self.world.width) * u32::from(self.world.height)) / 200).min(50) as u16;
        let bid_bucket = u16::from(self.world.room_tier)
            .saturating_mul(100)
            .saturating_add(proc_count.saturating_mul(25))
            .saturating_add(area_bucket);

        let bonus_credits = self.slipstream.apply_remote_sync(
            &self.catalog,
            &mut self.world,
            &mut self.depot,
            sync,
            wanted,
            &candidates,
            &running,
            bid_bucket,
            wall_ms,
        );
        if bonus_credits > 0
            && let Some(isako) = self.brain.workers.first_mut()
        {
            isako.add_item(self.catalog.credit_item, bonus_credits);
            *self
                .world
                .ledger
                .recipe_out
                .entry(self.catalog.credit_item)
                .or_insert(0) += u64::from(bonus_credits);
        }
    }

    /// Take a dirty [`FactoryDepotManifest`] ready for CRDT flush (gated on
    /// `sync_adopted` and `>= 60s` throttle unless `force == true` on exit).
    pub fn take_dirty_manifest(
        &mut self,
        now_ms: u64,
        force: bool,
    ) -> Option<FactoryDepotManifest> {
        self.slipstream
            .sync_from_local_depot(&self.depot, self.world.room_tier);
        self.slipstream.take_dirty_manifest(now_ms, force)
    }

    /// Read recent derived `[ Slipstream Comms ]` banter entries (0 wire strings).
    pub fn slipstream_comms(&self) -> &[CommsEntry] {
        &self.slipstream.comms
    }

    /// Take a deflated `<= 32 KiB` [`RawTraceChunk`] when ready for
    /// `ServerControl::FactoryTraceBatch`.
    pub fn take_trace_batch(&mut self, now_ms: u64, force: bool) -> Option<RawTraceChunk> {
        self.trace.take_batch(now_ms, force)
    }

    /// Verify exact per-tick mass conservation across `World` + `WorkerPool` + `ProjectEscrow`.
    pub fn assert_conservation(&self) -> Result<(), crate::factory::world::ConservationError> {
        let extra = self.brain.conservation_counts();
        self.world.assert_conservation(&self.catalog, &extra)
    }

    /// Serialize full state to a compact base64 string (16-byte `DSF1` header +
    /// deflate-compressed RON, `< 15 KiB` steady state).
    pub fn save_base64(&self) -> Result<String, PersistError> {
        let env = FactorySaveEnvelope {
            version: FACTORY_SAVE_VERSION,
            catalog_hash: self.catalog.hash,
            rng_state: self.rng_seed ^ self.world.tick,
            world: self.world.clone(),
            quarry: self.quarry.clone(),
            depot: self.depot.clone(),
            brain: self.brain.clone(),
        };
        env.encode_base64()
    }

    /// Restore full state from a base64 save string produced by [`Self::save_base64`].
    pub fn restore_base64(encoded: &str, catalog: Catalog) -> Result<Self, PersistError> {
        let env = FactorySaveEnvelope::decode_base64(encoded, catalog.hash)?;
        Ok(Self {
            catalog,
            world: env.world,
            brain: env.brain,
            quarry: env.quarry,
            depot: env.depot,
            slipstream: SlipstreamState::default(),
            trace: TraceRecorder::new(env.rng_state ^ 0x5452_4143_4531),
            focus_punch: None,
            rng_seed: env.rng_state,
            last_now_ms: None,
            accum_ms: 0,
        })
    }

    /// Active responsive machine footprint scale (`Spacious` `5×3` vs `Compact` `3×2`).
    pub fn grid_scale(&self) -> GridScale {
        self.world.scale
    }

    /// Read-only access to the recent workshop constructions log (chronological,
    /// newest at back, capped at 8 entries, consecutive shafts/belts coalesced).
    pub fn recent_builds(&self) -> &VecDeque<BuildLogEntry> {
        &self.world.recent_builds
    }

    /// Compact key-resource stock summary for the workshop HUD (`W:12 L:4 24c`).
    pub fn stock_summary(&self) -> StockSummary {
        let q = |id: ItemId| -> u32 {
            crate::factory::brain::total_available_stock(
                &self.catalog,
                &self.world,
                &self.brain.workers,
                id,
            )
            .min(u64::from(u32::MAX)) as u32
        };
        StockSummary {
            wood: q(self.catalog.wood_log_item),
            planks: q(self.catalog.wood_plank_item),
            leather: q(self.catalog.leather_item),
            sail_cloth: q(self.catalog.sail_cloth_item),
            credits: q(self.catalog.credit_item),
            trees: self.world.tree_count() as u16,
            active_provision: self.world.active_provision_name.clone(),
        }
    }

    /// Everything in stock, in catalog order (so rows don't trade places as counts
    /// change). Totals agree with `brain::total_available_stock`.
    pub fn inventory(&self) -> Vec<InventoryLine> {
        let mut totals: BTreeMap<ItemId, u64> = BTreeMap::new();
        let held = self.brain.workers.iter().map(|w| &w.inventory);
        let machines = self.world.machines.values();
        let stores = held.chain(machines.flat_map(|m| [&m.outputs, &m.inputs]));
        for (&id, &qty) in stores.flatten() {
            *totals.entry(id).or_insert(0) += u64::from(qty);
        }
        for c in &self.world.cells {
            if let crate::factory::world::SurfaceTile::FloorPile { item, count } = c.surface {
                *totals.entry(item).or_insert(0) += u64::from(count);
            }
        }
        totals
            .into_iter()
            .filter(|&(_, total)| total > 0)
            .map(|(item, total)| InventoryLine {
                item,
                total,
                carried: self.brain.workers.first().map_or(0, |w| w.count(item)),
            })
            .collect()
    }

    /// Read-only access to active surface world ghosts (for `ui/factory_view/` chalk overlay).
    pub fn ghosts(&self) -> &BTreeMap<Pos, GhostOp> {
        &self.world.ghosts
    }

    /// Read-only access to active underfloor kinetic shaft ghosts.
    pub fn kinetic_ghosts(&self) -> &BTreeMap<Pos, GhostOp> {
        &self.world.kinetic_ghosts
    }

    /// Progressively revealed ghosts (at most `world.chalk_revealed`, advancing
    /// strictly `+1` tile/tick in upstream→downstream emission order across both
    /// kinetic and surface planes).
    pub fn revealed_ghosts(&self) -> Vec<(Pos, &GhostOp)> {
        let limit = usize::from(self.world.chalk_revealed).min(self.world.total_ghosts());
        if limit == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(limit);
        let mut emitted_k = std::collections::BTreeSet::new();
        let mut emitted_s = std::collections::BTreeSet::new();

        for &pos in &self.world.ghost_order {
            if out.len() >= limit {
                break;
            }
            if let Some(kg) = self.world.kinetic_ghosts.get(&pos) {
                out.push((pos, kg));
                emitted_k.insert(pos);
                if out.len() >= limit {
                    break;
                }
            }
            if let Some(sg) = self.world.ghosts.get(&pos) {
                out.push((pos, sg));
                emitted_s.insert(pos);
            }
        }
        // Fallback for any ghost inserted directly outside `plan_blueprint` (e.g. unit tests).
        if out.len() < limit {
            for (&pos, kg) in &self.world.kinetic_ghosts {
                if out.len() >= limit {
                    break;
                }
                if emitted_k.insert(pos) {
                    out.push((pos, kg));
                }
            }
            for (&pos, sg) in &self.world.ghosts {
                if out.len() >= limit {
                    break;
                }
                if emitted_s.insert(pos) {
                    out.push((pos, sg));
                }
            }
        }
        out
    }

    /// Read-only access to active kinetic network summaries.
    pub fn networks(&self) -> &[KineticNetworkInfo] {
        &self.world.networks
    }

    /// Check if `rect` intersects the top-right Living Space (for Kitty graphics suppression).
    pub fn living_intersects(&self, rect: Rect) -> bool {
        let l = self.world.zones.living;
        l.x < rect.right() && rect.x < l.right() && l.y < rect.bottom() && rect.y < l.bottom()
    }

    /// Total count of `item` across Isako + crates + machines (convenience query).
    pub fn total_in_world(&self, item: ItemId) -> u64 {
        let mut counts = self.brain.conservation_counts();
        for m in self.world.machines.values() {
            *counts.entry(item).or_insert(0) +=
                u64::from(m.inputs.get(&item).copied().unwrap_or(0))
                    + u64::from(m.outputs.get(&item).copied().unwrap_or(0));
        }
        counts.get(&item).copied().unwrap_or(0)
    }

    /// Build a read-only [`SimOutput`] snapshot of the current state without stepping
    /// (convenience helper for replay frame rendering).
    pub fn snapshot_view(&self) -> SimOutput {
        self.snapshot_output(false)
    }

    /// Return a concise readout of Isako's current action and any multi-step
    /// dependency chain (e.g. `"Windmill › Wood Plank › Chop Tree"`).
    pub fn action_chain(&self) -> String {
        self.brain.action_chain(&self.catalog, &self.world)
    }

    fn snapshot_output(&self, dirty: bool) -> SimOutput {
        let (total_supply_su, total_demand_su, any_overstressed) =
            self.world
                .networks
                .iter()
                .fold((0u32, 0u32, false), |(s, d, o), n| {
                    (
                        s.saturating_add(n.supply_su),
                        d.saturating_add(n.demand_su),
                        o || n.overstressed,
                    )
                });
        let latest_bark = self
            .world
            .fx_ring
            .iter()
            .rev()
            .find_map(|fx| match &fx.kind {
                crate::factory::world::FxKind::Bark { text, .. } => Some(text.clone()),
                _ => None,
            });
        let telemetry = HeaderTelemetry {
            tick: self.world.tick,
            mode: self.brain.mode,
            goal: self.brain.active_goal_label.clone(),
            escrow_bps: self.world.macro_project.as_ref().map(|e| e.progress_bps()),
            total_supply_su,
            total_demand_su,
            any_overstressed,
            room_tier: self.world.room_tier,
            mojo_tier: self.world.mojo_tier,
            focus_q8: self.world.focus_q8,
            latest_bark,
        };
        let workers = self
            .brain
            .workers
            .iter()
            .map(|w| {
                let carrying = if w.kind == WorkerKind::Mojo {
                    w.inventory
                        .iter()
                        .max_by_key(|&(_, &q)| q)
                        .map(|(&id, _)| id)
                } else {
                    // For Isako: show the item she is actively transferring/building,
                    // or her highest-count carried item while walking/mining (hands free on Rest).
                    let active_task_item = w.stack.iter().rev().take(2).find_map(|t| match t {
                        crate::factory::brain::Task::Transfer { item, delta, .. }
                            if *delta > 0 && w.count(*item) > 0 =>
                        {
                            Some(*item)
                        }
                        crate::factory::brain::Task::PlaceGhost { pos, .. } => self
                            .world
                            .kinetic_ghosts
                            .get(pos)
                            .or_else(|| self.world.ghosts.get(pos))
                            .and_then(|g| g.required_item(&self.catalog))
                            .filter(|&id| w.count(id) > 0),
                        _ => None,
                    });
                    if active_task_item.is_some() {
                        active_task_item
                    } else if matches!(
                        w.stack.last(),
                        Some(crate::factory::brain::Task::Rest { .. })
                    ) {
                        None
                    } else {
                        w.inventory
                            .iter()
                            .max_by_key(|&(_, &q)| q)
                            .map(|(&id, _)| id)
                    }
                };
                let in_living = self.world.zones.living.contains(w.pos);
                let threshold_crossing = w.threshold_ticks > 0;
                let living_pose = if w.kind == WorkerKind::Mojo {
                    if self.world.mojo_buff_ticks > 0 {
                        LivingPose::MojoTreat
                    } else if in_living
                        && matches!(
                            w.stack.last(),
                            Some(crate::factory::brain::Task::Rest { .. })
                        )
                    {
                        LivingPose::MojoSleep
                    } else {
                        LivingPose::MojoBounce
                    }
                } else if threshold_crossing {
                    LivingPose::Visor
                } else if w.active_craft.is_some()
                    || matches!(
                        w.stack.last(),
                        Some(crate::factory::brain::Task::HandCraft { .. })
                    )
                {
                    LivingPose::Desk
                } else if in_living
                    && matches!(
                        w.stack.last(),
                        Some(crate::factory::brain::Task::Rest { .. })
                    )
                {
                    LivingPose::Sofa
                } else if matches!(w.stack.last(), Some(crate::factory::brain::Task::MoveTo(_))) {
                    if self.world.tick.is_multiple_of(2) {
                        LivingPose::Walk1
                    } else {
                        LivingPose::Walk2
                    }
                } else {
                    LivingPose::Stand
                };
                let swimming = matches!(
                    self.world.cell(w.pos).map(|c| c.surface),
                    Some(crate::factory::world::SurfaceTile::Water)
                );
                WorkerView {
                    id: w.id,
                    kind: w.kind,
                    pos: w.pos,
                    chat_pos: w.active_chat_pos,
                    carrying,
                    in_living,
                    living_pose,
                    threshold_crossing,
                    swimming,
                    busy: w.active_craft.is_some()
                        || matches!(
                            w.stack.last(),
                            Some(
                                crate::factory::brain::Task::MineChat { .. }
                                    | crate::factory::brain::Task::HandCraft { .. }
                                    | crate::factory::brain::Task::PlaceGhost { .. }
                                    | crate::factory::brain::Task::RemoveEntity { .. }
                                    | crate::factory::brain::Task::TendTree { .. }
                                    | crate::factory::brain::Task::Trade { .. }
                            )
                        ),
                }
            })
            .collect();

        let action_chain = self.brain.action_chain(&self.catalog, &self.world);
        SimOutput {
            dirty,
            telemetry,
            workers,
            zones: self.world.zones,
            depleted_chat_masks: self.quarry.depleted_masks(),
            fx: self.world.fx_ring.clone(),
            living_props: self.world.living_props.clone(),
            action_chain,
        }
    }
}
