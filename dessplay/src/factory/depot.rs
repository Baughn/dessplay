//! 4-friend Slipstream logistics, multi-device safe CRDT manifest merging,
//! deterministic export-role negotiation, and derived `[ Slipstream Comms ]`
//! arguing (zero wire strings, zero `crdts` dependency inside `factory/`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::factory::catalog::{BarkEvent, Catalog};
use crate::factory::persist::{DepotCounter, LocalDepotBridge};
use crate::factory::world::{FxKind, World};

/// Minimum interval between routine CRDT manifest flushes (`60s` per host budget).
pub const MANIFEST_FLUSH_INTERVAL_MS: u64 = 60_000;

/// Staleness horizon for an active peer's specialty claim (`5 min`).
pub const ROLE_STALE_SECS: u64 = 300;

/// Minimum tenure lock before voluntarily switching an active specialty (`5 min`).
pub const ROLE_TENURE_SECS: u64 = 300;

/// Cooldown before a deterministic loser may re-contest a yielded slug (`5 min`).
pub const ROLE_YIELD_COOLDOWN_SECS: u64 = 300;

/// Standard cargo pod batch size for peer shipments.
pub const PEER_POD_SIZE: u32 = 16;

/// Surplus threshold in personal Vault before auto-shipping a pod to a `Present` peer.
pub const PEER_SHIP_SURPLUS_THRESHOLD: u64 = 48;

/// Mirror of `dessplay_core::state::RoleClaim` (1:1 field layout for trivial glue).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RoleClaim {
    /// Item slug this Isako claims export specialty for (e.g. `"iron_sheet"`).
    pub item_slug: String,
    /// True iff this client currently has an active running production line for `item_slug`.
    pub has_running_line: bool,
    /// Quantized capability score (tier + grid headroom + buffer).
    pub bid_bucket: u16,
    /// Shared-clock seconds when this claim was first established.
    pub claimed_since_sec: u64,
}

/// Mirror of `dessplay_core::state::FactoryDepotManifest` (1:1 field layout).
///
/// Single-writer per `UserId` key in `CrdtState::factory_depot`. String item slugs
/// ensure future `catalog.ron` additions never require a `PROTOCOL_VERSION` bump.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FactoryDepotManifest {
    /// Highest reached industrial tier (`0..=4`).
    pub tech_tier: u8,
    /// Shared-clock seconds when this client was last active.
    pub last_active_sec: u64,
    /// Personal off-screen Vault (monotonic PN-counter per slug).
    pub vault: BTreeMap<String, DepotCounter>,
    /// Up to 3 bottleneck item slugs requested from friends.
    pub wanted: Vec<String>,
    /// Cumulative monotonic pods SENT by this user to `(recipient_user, item_slug)`.
    pub shipped_to: BTreeMap<(String, String), u64>,
    /// Cumulative monotonic pods CLAIMED by this user from `(sender_user, item_slug)`.
    /// Lives inside the CRDT manifest so a second device never double-claims!
    pub received_from: BTreeMap<(String, String), u64>,
    /// Cumulative monotonic contributions to the 4-friend Daikoku Relay monument.
    pub relay_contrib: BTreeMap<String, u64>,
    /// Optional export specialty claim for 4-friend negotiation.
    pub role_claim: Option<RoleClaim>,
}

impl FactoryDepotManifest {
    /// Component-wise `max()` merge against an observed remote manifest for the
    /// **same** user (`self_user`), making counter regression on fresh/lagging
    /// devices structurally unrepresentable!
    pub fn merge_monotonic(&mut self, remote: &Self) {
        self.tech_tier = self.tech_tier.max(remote.tech_tier);
        self.last_active_sec = self.last_active_sec.max(remote.last_active_sec);

        for (slug, &rc) in &remote.vault {
            let entry = self.vault.entry(slug.clone()).or_default();
            entry.exported = entry.exported.max(rc.exported);
            entry.imported = entry.imported.max(rc.imported);
            if entry.imported > entry.exported {
                entry.exported = entry.imported;
            }
        }
        for (k, &v) in &remote.shipped_to {
            let entry = self.shipped_to.entry(k.clone()).or_insert(0);
            *entry = (*entry).max(v);
        }
        for (k, &v) in &remote.received_from {
            let entry = self.received_from.entry(k.clone()).or_insert(0);
            *entry = (*entry).max(v);
        }
        for (slug, &v) in &remote.relay_contrib {
            let entry = self.relay_contrib.entry(slug.clone()).or_insert(0);
            *entry = (*entry).max(v);
        }
        if self.role_claim.is_none() {
            self.role_claim = remote.role_claim.clone();
        }
    }

    /// Total Daikoku Relay units contributed across all items in this manifest.
    pub fn total_relay_units(&self) -> u64 {
        self.relay_contrib.values().copied().sum()
    }
}

/// Snapshot of remote CRDT + presence state pushed into `FactorySim::apply_remote_sync`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSyncSnapshot {
    /// Local user's username (`UserId` string).
    pub self_user: String,
    /// True once `SyncActor` has adopted a server snapshot / disk state (adoption gate!).
    pub sync_adopted: bool,
    /// Shared-clock wall time in Unix seconds.
    pub shared_now_sec: u64,
    /// Interactive peers currently `Presence::Present` on the server.
    pub present_peers: BTreeSet<String>,
    /// All replicated per-user `FactoryDepotManifest`s from `StateView::factory_depot`.
    pub manifests: BTreeMap<String, FactoryDepotManifest>,
}

/// One derived `[ Slipstream Comms ]` banter line (0 wire strings!).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommsEntry {
    /// Username whose Isako is speaking (colored with `theme::user_style` in UI).
    pub speaker_user: String,
    /// Formatted deterministic banter line from `catalog.ron`.
    pub text: String,
    /// Wall timestamp in milliseconds when derived.
    pub wall_ms: u64,
}

/// Dynamic Daikoku Relay target scaling across `active_contributors ∈ 1..=4`:
/// `target(N) = solo_base * (1 + 0.75 * (N - 1))` (`1.0×` solo, `3.25×` for 4 friends).
pub fn relay_target(base_solo: u32, active_contributors: usize) -> u32 {
    let n = active_contributors.max(1) as u64;
    let scaled = (u64::from(base_solo).saturating_mul(100 + 75 * (n - 1))) / 100;
    scaled.min(u64::from(u32::MAX)) as u32
}

/// Count distinct active Daikoku Relay contributors across all replicated manifests.
pub fn count_relay_contributors(manifests: &BTreeMap<String, FactoryDepotManifest>) -> usize {
    manifests
        .values()
        .filter(|m| m.total_relay_units() > 0)
        .count()
        .max(1)
}

/// Stateful Slipstream coordinator living inside [`crate::factory::FactorySim`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SlipstreamState {
    /// Local user's username.
    pub self_user: String,
    /// Adoption gate: refuses to emit dirty CRDT flushes until `true`.
    pub sync_adopted: bool,
    /// Local outbound manifest kept in monotonic lockstep with `LocalDepotBridge`.
    pub local_manifest: FactoryDepotManifest,
    /// Whether `local_manifest` has unsent changes since last flush.
    pub dirty: bool,
    /// Monotonic `now_ms` of the last emitted CRDT flush.
    pub last_flush_ms: Option<u64>,
    /// Previous observed peer manifests (for SLA decay & derived comms diffs).
    prev_manifests: BTreeMap<String, FactoryDepotManifest>,
    /// Consecutive sync cycles where `(peer, slug)` claimed `slug` with 0 pod growth while demanded.
    stalled_cycles: BTreeMap<(String, String), u8>,
    /// Yield cooldown expiry (shared_now_sec) per slug after losing a deterministic clash.
    yield_cooldowns: BTreeMap<String, u64>,
    /// Tenure lock expiry (shared_now_sec) for our current specialty claim.
    tenure_until_sec: u64,
    /// Recent derived `[ Slipstream Comms ]` banter ring (capped at 24 entries).
    pub comms: Vec<CommsEntry>,
}

impl SlipstreamState {
    /// Sync `LocalDepotBridge` counters monotonically into `local_manifest` so
    /// local exports/imports/relay contributions mark the manifest dirty cleanly.
    pub fn sync_from_local_depot(&mut self, depot: &LocalDepotBridge, tech_tier: u8) {
        let mut changed = false;
        if tech_tier > self.local_manifest.tech_tier {
            self.local_manifest.tech_tier = tech_tier;
            changed = true;
        }
        for (slug, &dc) in &depot.vault {
            let e = self.local_manifest.vault.entry(slug.clone()).or_default();
            if dc.exported > e.exported {
                e.exported = dc.exported;
                changed = true;
            }
            if dc.imported > e.imported {
                e.imported = dc.imported;
                changed = true;
            }
        }
        for (slug, &qty) in &depot.relay_contrib {
            let e = self
                .local_manifest
                .relay_contrib
                .entry(slug.clone())
                .or_insert(0);
            if qty > *e {
                *e = qty;
                changed = true;
            }
        }
        if changed {
            self.dirty = true;
        }
    }

    /// Apply a remote CRDT + presence snapshot:
    /// 1. Monotonically merges any server manifest for `self_user` (preventing multi-device regression).
    /// 2. Atomically claims incoming peer pods (`received_from` + `vault.exported`).
    /// 3. Auto-ships `16`-item surplus pods to `Present` peers requesting `wanted` slugs (`1.5×` credits!).
    /// 4. Runs deterministic 4-friend export-role negotiation + derived `[ Slipstream Comms ]` arguing.
    ///
    /// Returns bonus `credit_scrip` earned from peer shipments.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_remote_sync(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        depot: &mut LocalDepotBridge,
        sync: &RemoteSyncSnapshot,
        wanted_slugs: Vec<String>,
        candidate_specialties: &[String],
        running_slugs: &BTreeSet<String>,
        bid_bucket: u16,
        wall_ms: u64,
    ) -> u32 {
        if !sync.self_user.is_empty() {
            self.self_user = sync.self_user.clone();
        }
        self.sync_adopted = sync.sync_adopted;
        if !self.sync_adopted {
            return 0;
        }

        // 1. Fold our own local depot first, then monotonically merge the server's
        //    latest manifest for `self_user` so a second device adopts `received_from`
        //    and `vault` BEFORE evaluating claimable peer pods!
        self.sync_from_local_depot(depot, world.room_tier);
        if let Some(remote_self) = sync.manifests.get(&self.self_user) {
            self.local_manifest.merge_monotonic(remote_self);
            // Mirror adopted vault/relay counters back into LocalDepotBridge.
            for (slug, &dc) in &self.local_manifest.vault {
                let e = depot.vault.entry(slug.clone()).or_default();
                e.exported = e.exported.max(dc.exported);
                e.imported = e.imported.max(dc.imported);
            }
            for (slug, &qty) in &self.local_manifest.relay_contrib {
                let e = depot.relay_contrib.entry(slug.clone()).or_insert(0);
                *e = (*e).max(qty);
            }
        }

        if self.local_manifest.wanted != wanted_slugs {
            self.local_manifest.wanted = wanted_slugs;
            self.dirty = true;
        }
        if sync.shared_now_sec > self.local_manifest.last_active_sec {
            self.local_manifest.last_active_sec = sync.shared_now_sec;
        }

        let epoch_day = sync.shared_now_sec / 86_400;

        // 2. Atomic peer-pod claiming (`received_from` + `vault.exported` together!).
        for (peer, pman) in &sync.manifests {
            if peer == &self.self_user {
                continue;
            }
            for ((recipient, slug), &sent) in &pman.shipped_to {
                if recipient != &self.self_user {
                    continue;
                }
                let key = (peer.clone(), slug.clone());
                let claimed = self
                    .local_manifest
                    .received_from
                    .get(&key)
                    .copied()
                    .unwrap_or(0);
                let delta = sent.saturating_sub(claimed);
                if delta > 0 {
                    self.local_manifest.received_from.insert(key, sent);
                    let v = self.local_manifest.vault.entry(slug.clone()).or_default();
                    v.exported = v.exported.saturating_add(delta);
                    let dv = depot.vault.entry(slug.clone()).or_default();
                    dv.exported = dv.exported.max(v.exported);
                    self.dirty = true;

                    if let Some(item_id) = catalog.item_id(slug) {
                        world.push_fx(
                            world.zones.threshold,
                            FxKind::PodLand {
                                item: item_id,
                                qty: delta.min(u64::from(u32::MAX)) as u32,
                            },
                            12,
                        );
                    }
                    self.push_derived_comms(
                        catalog,
                        &self.self_user.clone(),
                        BarkEvent::PodDocked,
                        peer,
                        slug,
                        slug,
                        epoch_day,
                        sync.shared_now_sec,
                        wall_ms,
                    );
                }
            }
        }

        // 3. Automatic 16-item surplus peer pod shipping (`1.5×` credit scrip bonus!).
        let mut bonus_credits: u32 = 0;
        for (peer, pman) in &sync.manifests {
            if peer == &self.self_user || !sync.present_peers.contains(peer) {
                continue;
            }
            for slug in &pman.wanted {
                let avail = self
                    .local_manifest
                    .vault
                    .get(slug)
                    .map_or(0, |c| c.available());
                if avail >= PEER_SHIP_SURPLUS_THRESHOLD {
                    let ship_qty = u64::from(PEER_POD_SIZE);
                    if let Some(v) = self.local_manifest.vault.get_mut(slug) {
                        v.imported = v.imported.saturating_add(ship_qty);
                    }
                    if let Some(dv) = depot.vault.get_mut(slug) {
                        dv.imported = dv.imported.saturating_add(ship_qty);
                    }
                    let key = (peer.clone(), slug.clone());
                    *self.local_manifest.shipped_to.entry(key).or_insert(0) += ship_qty;
                    self.dirty = true;

                    if let Some(item_id) = catalog.item_id(slug) {
                        let base_val = u32::from(catalog.item(item_id).export_value);
                        // 1.5x cooperative contract bonus!
                        let earned = (base_val * PEER_POD_SIZE * 3) / 2;
                        bonus_credits = bonus_credits.saturating_add(earned);
                    }
                    break;
                }
            }
        }

        // 4. Deterministic 4-friend export-role negotiation + SLA decay + derived arguing.
        self.negotiate_roles(
            catalog,
            sync,
            candidate_specialties,
            running_slugs,
            bid_bucket,
            epoch_day,
            wall_ms,
        );

        self.prev_manifests = sync.manifests.clone();
        bonus_credits
    }

    /// Return a dirty manifest ready for `UserAction::SyncFactoryDepot` respecting
    /// the adoption gate and `>= 60s` flush cadence (`force == true` bypasses throttle on quit).
    pub fn take_dirty_manifest(
        &mut self,
        now_ms: u64,
        force: bool,
    ) -> Option<FactoryDepotManifest> {
        if !self.sync_adopted || !self.dirty {
            return None;
        }
        if !force
            && let Some(last) = self.last_flush_ms
            && now_ms.saturating_sub(last) < MANIFEST_FLUSH_INTERVAL_MS
        {
            return None;
        }
        self.dirty = false;
        self.last_flush_ms = Some(now_ms);
        Some(self.local_manifest.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn negotiate_roles(
        &mut self,
        catalog: &Catalog,
        sync: &RemoteSyncSnapshot,
        candidate_specialties: &[String],
        running_slugs: &BTreeSet<String>,
        bid_bucket: u16,
        epoch_day: u64,
        wall_ms: u64,
    ) {
        if candidate_specialties.is_empty() {
            return;
        }

        // Collect all currently active peers' manifests (including our local view of self).
        let mut active_manifests: BTreeMap<String, FactoryDepotManifest> = BTreeMap::new();
        for (user, man) in &sync.manifests {
            let is_self = user == &self.self_user;
            let is_present = is_self || sync.present_peers.contains(user);
            let is_fresh = is_self
                || sync.shared_now_sec.saturating_sub(man.last_active_sec) <= ROLE_STALE_SECS;
            if is_present && is_fresh {
                active_manifests.insert(user.clone(), man.clone());
            }
        }
        if !self.self_user.is_empty() {
            active_manifests.insert(self.self_user.clone(), self.local_manifest.clone());
        }

        // Update SLA decay counters: track active claimants shipping 0 pods while demanded.
        let all_wanted: BTreeSet<String> = active_manifests
            .values()
            .flat_map(|m| m.wanted.iter().cloned())
            .collect();

        for (user, man) in &active_manifests {
            let Some(claim) = &man.role_claim else {
                continue;
            };
            let key = (user.clone(), claim.item_slug.clone());
            let prev_shipped: u64 = self
                .prev_manifests
                .get(user)
                .map(|pm| {
                    pm.shipped_to
                        .iter()
                        .filter(|((_, s), _)| s == &claim.item_slug)
                        .map(|(_, &q)| q)
                        .sum()
                })
                .unwrap_or(0);
            let curr_shipped: u64 = man
                .shipped_to
                .iter()
                .filter(|((_, s), _)| s == &claim.item_slug)
                .map(|(_, &q)| q)
                .sum();
            if all_wanted.contains(&claim.item_slug) && curr_shipped <= prev_shipped {
                let c = self.stalled_cycles.entry(key).or_insert(0);
                *c = c.saturating_add(1);
            } else {
                self.stalled_cycles.remove(&key);
            }
        }

        // Group active claims by item_slug.
        let mut claims_by_item: BTreeMap<String, Vec<(String, RoleClaim, u16, bool)>> =
            BTreeMap::new();
        for (user, man) in &active_manifests {
            if let Some(claim) = &man.role_claim {
                let stalled = self
                    .stalled_cycles
                    .get(&(user.clone(), claim.item_slug.clone()))
                    .copied()
                    .unwrap_or(0)
                    >= 3;
                let eff_bid = if stalled {
                    claim.bid_bucket / 2
                } else {
                    claim.bid_bucket
                };
                claims_by_item
                    .entry(claim.item_slug.clone())
                    .or_default()
                    .push((user.clone(), claim.clone(), eff_bid, stalled));
            }
        }

        // Solo mode (<= 1 active peer): keep or pick first candidate with zero contention!
        if active_manifests.len() <= 1 {
            if self.local_manifest.role_claim.is_none()
                && let Some(first) = candidate_specialties.first()
            {
                self.local_manifest.role_claim = Some(RoleClaim {
                    item_slug: first.clone(),
                    has_running_line: running_slugs.contains(first),
                    bid_bucket,
                    claimed_since_sec: sync.shared_now_sec,
                });
                self.tenure_until_sec = sync.shared_now_sec.saturating_add(ROLE_TENURE_SECS);
                self.dirty = true;
            }
            return;
        }

        // Resolve EVERY contested slug using the exact same deterministic total order on all peers.
        let mut winners: BTreeMap<String, String> = BTreeMap::new();
        let mut losers: Vec<String> = Vec::new();
        let mut my_loss: Option<(String, String, bool)> = None;

        for (slug, mut contenders) in claims_by_item {
            contenders.sort_by_key(|(user, claim, eff_bid, _)| {
                Reverse((
                    claim.has_running_line,
                    *eff_bid,
                    Reverse(claim.claimed_since_sec),
                    deterministic_tie_hash(epoch_day, &slug, user),
                ))
            });
            if let Some((winner, _, _, _)) = contenders.first() {
                winners.insert(slug.clone(), winner.clone());
                if contenders.len() > 1 {
                    for (loser, _, _, loser_stalled) in contenders.iter().skip(1) {
                        let event = if *loser_stalled {
                            BarkEvent::SlackerOverride
                        } else {
                            BarkEvent::RoleClash
                        };
                        self.push_derived_comms(
                            catalog,
                            winner,
                            event,
                            loser,
                            &slug,
                            &slug,
                            epoch_day,
                            sync.shared_now_sec,
                            wall_ms,
                        );
                        losers.push(loser.clone());
                        if loser == &self.self_user {
                            my_loss = Some((slug.clone(), winner.clone(), *loser_stalled));
                        }
                    }
                }
            }
        }

        // Collect all active peers needing a new specialty this round (all clash
        // losers followed by all unclaimed peers) in identical deterministic order
        // across every peer so even a 4-way clash or 4-way cold join converges to
        // pairwise-distinct specialties in 1 single sync cycle with 0 secondary collisions.
        let mut reassignments = losers;
        for (user, man) in &active_manifests {
            if man.role_claim.is_none() {
                reassignments.push(user.clone());
            }
        }
        let (assigned, reserved) =
            assign_distinct_specialties(candidate_specialties, &winners, &reassignments);

        // If WE are a deterministic loser, immediately pivot to our assigned distinct slug!
        if let Some((lost_slug, winner, _)) = my_loss {
            self.yield_cooldowns.insert(
                lost_slug.clone(),
                sync.shared_now_sec.saturating_add(ROLE_YIELD_COOLDOWN_SECS),
            );
            let alt = pick_assigned_specialty(
                &assigned,
                &reserved,
                candidate_specialties,
                &self.yield_cooldowns,
                sync.shared_now_sec,
                &self.self_user,
                &lost_slug,
            );
            self.push_derived_comms(
                catalog,
                &self.self_user.clone(),
                BarkEvent::RoleYield,
                &winner,
                &lost_slug,
                &alt,
                epoch_day,
                sync.shared_now_sec,
                wall_ms,
            );
            self.local_manifest.role_claim = Some(RoleClaim {
                item_slug: alt.clone(),
                has_running_line: running_slugs.contains(&alt),
                bid_bucket,
                claimed_since_sec: sync.shared_now_sec,
            });
            self.tenure_until_sec = sync.shared_now_sec.saturating_add(ROLE_TENURE_SECS);
            self.dirty = true;
            return;
        }

        // If we have no claim yet, claim our deterministic distinct slot!
        let need_initial = self.local_manifest.role_claim.is_none();
        if need_initial {
            let pick = pick_assigned_specialty(
                &assigned,
                &reserved,
                candidate_specialties,
                &self.yield_cooldowns,
                sync.shared_now_sec,
                &self.self_user,
                "",
            );
            self.local_manifest.role_claim = Some(RoleClaim {
                item_slug: pick.clone(),
                has_running_line: running_slugs.contains(&pick),
                bid_bucket,
                claimed_since_sec: sync.shared_now_sec,
            });
            self.tenure_until_sec = sync.shared_now_sec.saturating_add(ROLE_TENURE_SECS);
            self.dirty = true;
        } else if let Some(claim) = self.local_manifest.role_claim.as_mut() {
            // Refresh live capability metadata without churning `claimed_since_sec`.
            let running = running_slugs.contains(&claim.item_slug);
            if claim.has_running_line != running || claim.bid_bucket != bid_bucket {
                claim.has_running_line = running;
                claim.bid_bucket = bid_bucket;
                self.dirty = true;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_derived_comms(
        &mut self,
        catalog: &Catalog,
        speaker: &str,
        event: BarkEvent,
        peer: &str,
        item: &str,
        alt: &str,
        epoch_day: u64,
        shared_now_sec: u64,
        wall_ms: u64,
    ) {
        let seed = deterministic_tie_hash(epoch_day, item, speaker)
            ^ (shared_now_sec / 60).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let Some(template) = catalog.pick_bark(event, seed) else {
            return;
        };
        let text = template
            .replace("{peer}", peer)
            .replace("{item}", item)
            .replace("{alt}", alt);
        // Deduplicate consecutive identical derived lines across rapid snapshots.
        if self
            .comms
            .last()
            .is_some_and(|c| c.speaker_user == speaker && c.text == text)
        {
            return;
        }
        if self.comms.len() >= 24 {
            self.comms.remove(0);
        }
        self.comms.push(CommsEntry {
            speaker_user: speaker.to_string(),
            text,
            wall_ms,
        });
    }
}

/// Deterministically assign pairwise-distinct unclaimed specialties to every
/// peer in `reassignments` using purely shared manifest state so all peers
/// compute the exact same bijective mapping with zero secondary collisions.
fn assign_distinct_specialties(
    candidates: &[String],
    winners: &BTreeMap<String, String>,
    reassignments: &[String],
) -> (BTreeMap<String, String>, BTreeSet<String>) {
    let mut reserved: BTreeSet<String> = winners.keys().cloned().collect();
    let mut assigned: BTreeMap<String, String> = BTreeMap::new();
    for (idx, user) in reassignments.iter().enumerate() {
        let pick = candidates
            .iter()
            .find(|s| !reserved.contains(*s))
            .or_else(|| (!candidates.is_empty()).then(|| &candidates[idx % candidates.len()]))
            .cloned()
            .unwrap_or_else(|| "iron_sheet".to_string());
        reserved.insert(pick.clone());
        assigned.insert(user.clone(), pick);
    }
    (assigned, reserved)
}

fn pick_assigned_specialty(
    assigned: &BTreeMap<String, String>,
    reserved: &BTreeSet<String>,
    candidates: &[String],
    cooldowns: &BTreeMap<String, u64>,
    now_sec: u64,
    self_user: &str,
    avoid: &str,
) -> String {
    if let Some(base) = assigned.get(self_user) {
        let on_cooldown =
            base.as_str() == avoid || cooldowns.get(base).copied().unwrap_or(0) > now_sec;
        if !on_cooldown {
            return base.clone();
        }
        // Only swap away from our collision-free slot if an unreserved spare exists!
        if let Some(spare) = candidates.iter().find(|s| {
            s.as_str() != avoid
                && !reserved.contains(*s)
                && cooldowns.get(*s).copied().unwrap_or(0) <= now_sec
        }) {
            return spare.clone();
        }
        return base.clone();
    }
    candidates
        .iter()
        .find(|s| s.as_str() != avoid && !reserved.contains(*s))
        .or_else(|| candidates.iter().find(|s| s.as_str() != avoid))
        .or_else(|| candidates.first())
        .cloned()
        .unwrap_or_else(|| "iron_sheet".to_string())
}

/// Deterministic FNV-1a tie-break hash identical on every peer & platform.
pub fn deterministic_tie_hash(epoch_day: u64, slug: &str, user: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in epoch_day.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for b in slug.bytes().chain([0xFF]).chain(user.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}
