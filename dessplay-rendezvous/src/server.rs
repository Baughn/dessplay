//! The rendezvous server's connection handling and authoritative logic.
//!
//! Phase 5 scope: accept, authenticate, answer time-sync probes, sync
//! state, track presence (Present -> Lost -> Departed), own the EOF ->
//! next-file transition, and compact state on schedule. File-transfer
//! relay arrives in Phase 9.
//!
//! Generic over [`Listener`] so tests run it over the simulated
//! transport and production over QUIC.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dessplay_core::derive::{self, DerivedUserState};
use dessplay_core::net::framing::{read_frame, write_frame};
use dessplay_core::net::{
    AniDbSearchHit, BiStream, KnownUser, Listener, PROTOCOL_VERSION, PeerInfo, Presence,
    RelayEnvelope, Role, ServerControl, Transport, TransportEvent, WireMessage,
};
use dessplay_core::series_order::{self, CatalogEpisodeIndexCache};
use dessplay_core::state::StateView;
use dessplay_core::types::{
    ActorId, AniDbMetadata, AniDbSeriesId, Ed2kHash, Epoch, FileCatalogEntry, NextEpState,
    NowPlaying, PlaybackIntent, PlaylistEntryId, SeekAuthority, SeriesCursor, SeriesPlaylistId,
    SeriesRelations, SharedTimestamp, UserId, UserSeek,
};
use dessplay_core::wire;
use dessplay_core::{CrdtOp, CrdtState, StateSnapshot};

use crate::anidb::client::AniDbApi;
use crate::anidb::curator::ShortTitleCurator;
use crate::anidb::titles::TitlesSource;
use crate::anidb::worker::{self, AniDbHost};
use crate::auth_limit::{AuthLimit, AuthLimiter, Verdict};
use crate::outbox::{Frame, Outbox, PeerConn};
use crate::storage::ServerStorage;

/// How the server reads its clock (unix millis — this *is* the shared
/// clock everyone syncs to). Injected for paused-time tests.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// A clock backed by the system time. The production choice.
pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    })
}

/// When compaction runs (see docs/sync-state.md, Compaction).
#[derive(Clone, Copy, Debug)]
pub enum CompactionSchedule {
    /// Daily at the given UTC wall-clock time. The production setting;
    /// pick an hour far from watch-party time.
    DailyUtc {
        /// Hour, 0-23.
        hour: u8,
        /// Minute, 0-59.
        minute: u8,
    },
    /// Fixed period. For tests (paused time makes it exact).
    Every(Duration),
    /// Never compact automatically.
    Disabled,
}

/// AniDB integration: the (rate-limited) API client and the titles-dump
/// source. Both are trait objects so tests inject canned data — no test
/// may ever touch the real API.
#[derive(Clone)]
pub struct AniDbConfig {
    /// FILE/ANIME lookups.
    pub api: Arc<dyn AniDbApi>,
    /// The anime-titles dump (name search).
    pub titles: Arc<dyn TitlesSource>,
    /// The AI short-title curator; `None` disables curation (short
    /// titles then stay whatever is already replicated). Runs only
    /// when a token has been provisioned over the wire.
    pub curator: Option<Arc<dyn ShortTitleCurator>>,
}

/// Server configuration. `Clone` so a test harness can restart the
/// server (the restore scenarios) with the same config.
#[derive(Clone)]
pub struct ServerConfig {
    /// The shared room password.
    pub password: String,
    /// How long a connection may sit unauthenticated before being cut.
    pub auth_timeout: Duration,
    /// Failed-password budget per source address.
    pub auth_limit: AuthLimit,
    /// Compaction schedule.
    pub compaction: CompactionSchedule,
    /// How many chat messages survive compaction (the rest are archived
    /// to SQLite first).
    pub chat_keep: usize,
    /// AniDB integration; `None` disables it (no credentials).
    pub anidb: Option<AniDbConfig>,
    /// Bytes one connection's outbound queue may hold before the server
    /// gives up on it as not reading and closes it (see [`Outbox`]).
    pub peer_outbox_limit: usize,
}

impl ServerConfig {
    /// Defaults with the given password: daily compaction at 12:00 UTC,
    /// 10,000 chat messages kept.
    pub fn new(password: impl Into<String>) -> Self {
        Self {
            password: password.into(),
            auth_timeout: Duration::from_secs(10),
            auth_limit: AuthLimit::default(),
            compaction: CompactionSchedule::DailyUtc {
                hour: 12,
                minute: 0,
            },
            chat_keep: 10_000,
            anidb: None,
            peer_outbox_limit: PEER_OUTBOX_LIMIT,
        }
    }
}

/// Bytes a peer's relay-stream queue may hold before the server closes
/// its transfer connection as not reading (it redials and re-exchanges
/// availability). Relay messages are small — bitfields, block hashes —
/// so this is generous.
const RELAY_OUTBOX_LIMIT: usize = 4 * 1024 * 1024;

/// Which channel a relayed op leaves the server on.
#[derive(Clone, Copy, Debug)]
enum RelayTransport {
    /// Reliable control stream plus an eager datagram copy when it fits.
    /// The default: ordinary ops, server-authored writes, and the 1s
    /// reliable playback-position tick.
    Eager,
    /// Datagram only, best-effort — no reliable copy.
    DatagramOnly,
}

/// The relay transport for `op`, given how it *arrived*.
///
/// A `PlaybackPosition` that came in on the 100ms datagram fast path is
/// relayed datagram-only: re-fanning every stale position out reliably to
/// all peers is exactly the head-of-line blocking the datagram-only
/// position transport exists to avoid (docs/network-design.md, "Exception
/// -- playback position"; docs/sync-state.md, Playback Position). The rule
/// mirrors the inbound transport — a position that arrived reliably (the
/// 1s catch-up tick, sent eager by the client) and every other op type
/// relay [`RelayTransport::Eager`].
fn relay_transport(op: &CrdtOp, via_datagram: bool) -> RelayTransport {
    if via_datagram && matches!(op, CrdtOp::PlaybackPosition(_)) {
        RelayTransport::DatagramOnly
    } else {
        RelayTransport::Eager
    }
}

struct PeerEntry<T> {
    /// Id of the connection backing this entry (live or last).
    conn_id: u64,
    /// The live connection; `None` once Lost or Departed.
    conn: Option<Arc<PeerConn<T>>>,
    /// The token this session's `AuthOk` issued; the transfer
    /// connection must present it in `TransferAuth` to bind.
    transfer_token: u64,
    /// The bound transfer connection, if the client has dialed one.
    /// Dies with the control connection (the token dies with the
    /// session); its own death only clears itself — presence is keyed
    /// to the control connection alone.
    transfer_conn: Option<Arc<T>>,
    /// Id of the bound transfer connection (its accept loop's own
    /// counter domain, distinct from `conn_id`'s).
    transfer_conn_id: Option<u64>,
    /// Queue onto the peer's relay stream (file transfer), if it has
    /// opened one on its transfer connection. Cleared with the transfer
    /// connection.
    relay_tx: Option<Outbox>,
    info: PeerInfo,
    /// Shared-clock millis when the connection died (drives the
    /// Lost -> Departed promotion).
    lost_at: Option<u64>,
}

struct Registry<T> {
    peers: HashMap<UserId, PeerEntry<T>>,
    /// The now-playing file the open outage grace windows were opened on
    /// (`Some` iff at least one is open). Windows live only while that
    /// file keeps playing — see [`Shared::reconcile_grace_windows`].
    grace_file: Option<Ed2kHash>,
}

impl<T> Registry<T> {
    fn peer_infos(&self) -> Vec<PeerInfo> {
        let mut infos: Vec<PeerInfo> = self.peers.values().map(|p| p.info.clone()).collect();
        infos.sort_by(|a, b| a.username.cmp(&b.username));
        infos
    }
}

/// State shared by all connection tasks.
struct Shared<T> {
    registry: Mutex<Registry<T>>,
    state: Mutex<CrdtState>,
    /// Memoized season/episode catalog index so EOF advance never rescans
    /// the whole file catalog.
    catalog_index: Mutex<CatalogEpisodeIndexCache>,
    /// Read or written only while holding the `state` lock, so epoch
    /// and state are always observed as a consistent pair.
    epoch: AtomicU64,
    /// Monotonic-stamp bookkeeping for server-authored ops.
    last_issued: AtomicU64,
    dirty: AtomicBool,
    storage: Mutex<Option<ServerStorage>>,
    clock: Clock,
    /// Failed-password budgets per source address.
    auth_limiter: Mutex<AuthLimiter>,
    /// Bounded in-memory Houseguest v2 trace ring buffer (strictly off CRDT
    /// state and off SQLite; survives client disconnects until server restart).
    trace_store: Mutex<crate::trace::FactoryTraceStore>,
}

impl<T: Transport> Shared<T> {
    /// A consistent (epoch, state) snapshot.
    fn snapshot(&self) -> StateSnapshot {
        let state = lock(&self.state);
        StateSnapshot {
            epoch: Epoch(self.epoch.load(Ordering::SeqCst)),
            state: state.clone(),
        }
    }

    /// Lamport-monotonic shared-clock stamp for server-authored ops.
    /// Server writes are LWW like everyone else's; the floor is raised
    /// by [`Self::observe`] for every client timestamp seen, so a
    /// server write issued causally after a client's (forced pause
    /// after a play press, in the same millisecond) always dominates.
    fn stamp(&self) -> SharedTimestamp {
        let now = (self.clock)();
        let prev = self
            .last_issued
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |last| {
                Some(now.max(last + 1))
            })
            .unwrap_or(0);
        SharedTimestamp(now.max(prev + 1))
    }

    /// Raise the Lamport floor to an observed client timestamp.
    fn observe(&self, ts: Option<SharedTimestamp>) {
        if let Some(ts) = ts {
            self.last_issued.fetch_max(ts.0, Ordering::SeqCst);
        }
    }

    fn flush(&self) {
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return;
        }
        let snapshot = self.snapshot();
        let now = (self.clock)() as i64;
        if let Some(storage) = &*lock(&self.storage)
            && let Err(e) = storage.save_state(&snapshot, now)
        {
            tracing::error!("server state flush failed: {e}");
            self.dirty.store(true, Ordering::SeqCst);
        }
    }

    /// All live connections, optionally excluding one.
    fn live_conns(&self, skip: Option<u64>) -> Vec<Arc<PeerConn<T>>> {
        lock(&self.registry)
            .peers
            .values()
            .filter(|p| Some(p.conn_id) != skip)
            .filter_map(|p| p.conn.clone())
            .collect()
    }

    /// Broadcast one message to every live connection, on the channel
    /// [`RelayTransport`] selects.
    ///
    /// [`RelayTransport::Eager`] (ordinary ops and server-authored
    /// writes): reliable control stream, plus an eager datagram copy when
    /// it fits. [`RelayTransport::DatagramOnly`]: datagram only,
    /// best-effort — used to mirror the 100ms position fast path so stale
    /// positions never queue on the control stream (see
    /// [`relay_transport`]).
    async fn broadcast_op(&self, msg: ServerControl, skip: Option<u64>, transport: RelayTransport) {
        let name = msg.variant_name();
        let Ok(frame) = wire::encode(&WireMessage::Control(msg)) else {
            return;
        };
        let frame: Frame = frame.into();
        let conns = self.live_conns(skip);
        tracing::trace!(
            msg = name,
            bytes = frame.len(),
            recipients = conns.len(),
            ?transport,
            "broadcast"
        );
        for conn in conns {
            let fits_datagram = conn
                .max_datagram_size()
                .is_some_and(|max| frame.len() <= max);
            if matches!(transport, RelayTransport::Eager) {
                conn.send(Arc::clone(&frame));
            }
            // Eager: an extra datagram copy (pure latency win, receivers
            // dedup). DatagramOnly: the *only* copy — and if it won't fit
            // a datagram we drop it rather than fall back to the control
            // stream (the next position, or the 1s reliable tick,
            // supersedes it), since that fallback is the very head-of-line
            // blocking this path exists to avoid.
            if fits_datagram {
                let _ = conn.send_datagram(&frame).await;
            }
        }
    }

    /// Broadcast a `ServerControl` message to every live connection
    /// (optionally excluding one), encoding the frame once and reusing
    /// it for every recipient -- mirrors [`Self::broadcast_op`]'s
    /// single-encode discipline. The naive per-connection
    /// `send_control(conn, &msg)` loop clones and postcard-encodes
    /// `msg` fresh for *each* recipient; for a large message (e.g. a
    /// compaction's full `StateSnapshot`) that is N redundant clones of
    /// the entire CRDT state for N live peers (2026-07-03: the resulting
    /// allocation burst fragmented the allocator badly enough that
    /// `malloc_trim` recovered ~360MB RSS on the rendezvous server).
    fn broadcast_control(&self, msg: &ServerControl, skip: Option<u64>) {
        let Ok(frame) = wire::encode(&WireMessage::Control(msg.clone())) else {
            return;
        };
        let frame: Frame = frame.into();
        for conn in self.live_conns(skip) {
            conn.send(Arc::clone(&frame));
        }
    }

    /// Forward a peer message to `to`, wrapped as `Forwarded { from }`.
    /// Dropped silently if the target has no live relay stream (absent
    /// or not yet opened) — the design's "drop envelopes addressed to
    /// non-Present peers". Queued, never awaited: a target that stops
    /// reading must not stall the sender's relays to anyone else.
    /// Returns whether it was queued.
    fn forward(&self, from: &UserId, to: &UserId, message: Vec<u8>) -> bool {
        let relay_tx = {
            let registry = lock(&self.registry);
            registry.peers.get(to).and_then(|p| p.relay_tx.clone())
        };
        let Some(relay_tx) = relay_tx else {
            tracing::trace!(%from, %to, "relay: target has no stream; dropping");
            return false;
        };
        let envelope = RelayEnvelope::Forwarded {
            from: from.clone(),
            message,
        };
        let Ok(frame) = wire::encode(&envelope) else {
            return false;
        };
        let queued = relay_tx.push(frame.into());
        if !queued {
            tracing::debug!(%to, "relay queue closed; dropping");
        }
        queued
    }

    /// Apply a server-authored mutation and broadcast it to everyone.
    async fn server_write(
        &self,
        mutate: impl FnOnce(&mut CrdtState, ActorId, SharedTimestamp) -> CrdtOp,
    ) {
        let ts = self.stamp();
        let (epoch, op) = {
            let mut state = lock(&self.state);
            let op = mutate(&mut state, ActorId::SERVER, ts);
            (Epoch(self.epoch.load(Ordering::SeqCst)), op)
        };
        self.dirty.store(true, Ordering::SeqCst);
        self.broadcast_op(
            ServerControl::StateOp { epoch, op },
            None,
            RelayTransport::Eager,
        )
        .await;
    }

    /// Force the playback-intent latch to Paused (lost connection,
    /// graceful quit, outage grace expiry), closing every open outage
    /// grace window: they exist only while the video plays (design.md,
    /// Presence), and one left open over a paused room would keep it
    /// locked and excuse its dropped user from gating. Pause first, then
    /// the peer list: clients see the latch land while the window still
    /// excuses the absent user, so a window's end never flashes up as a
    /// committed-absent block over a still-Playing intent. Idempotent in
    /// effect.
    async fn force_pause(&self) {
        tracing::debug!("forcing playback intent to Paused");
        self.server_write(|state, actor, ts| {
            state.set_playback_intent(actor, ts, PlaybackIntent::Paused)
        })
        .await;
        let file = lock(&self.registry).grace_file;
        if self.close_grace_windows() {
            tracing::info!("forced pause; closing outage grace windows");
            if let Some(file) = file {
                self.follow_laggard(file).await;
            }
            broadcast_peer_list(self);
        }
    }

    /// The saved-position write for `file` as the group stops watching it
    /// (design.md, Playback Rules: Saved position), against `peers` as
    /// they were just before the change. Call under the `state` lock and
    /// before the change reaches any client, so no client's position tick
    /// for the next file can have replaced its sample for this one yet.
    /// (A switching client's first tick for the new file can still
    /// overtake its `NowPlaying` op by datagram; that only drops it from
    /// the median, and mpv's load-confirm delay before tagging makes it
    /// rare.) `None` when nobody had `file` loaded.
    fn saved_position_op(
        &self,
        state: &mut CrdtState,
        peers: &[PeerInfo],
        file: Ed2kHash,
    ) -> Option<CrdtOp> {
        let millis = derive::saved_position(&state.view(), peers, file)?;
        tracing::info!(%file, millis, "saving the group position");
        Some(state.set_saved_position(ActorId::SERVER, self.stamp(), file, millis))
    }

    /// Broadcast a server-originated op computed under the `state` lock.
    async fn broadcast_server_op(&self, epoch: Epoch, op: CrdtOp) {
        self.dirty.store(true, Ordering::SeqCst);
        self.broadcast_op(
            ServerControl::StateOp { epoch, op },
            None,
            RelayTransport::Eager,
        )
        .await;
    }

    /// Try to open an outage grace window for `user`, who just went Lost
    /// on connection `conn_id` (design.md, Presence: outage grace). Opens
    /// only if the video was playing just before they dropped, judged
    /// against `before_leave` (the peers with the leaver still Present)
    /// plus the week of known-offline users clients gate on. Returns
    /// whether a window opened; the caller broadcasts the peer list.
    fn open_grace_window(&self, user: &UserId, conn_id: u64, before_leave: &[PeerInfo]) -> bool {
        let now = (self.clock)();
        let view = lock(&self.state).view();
        let gating =
            derive::merge_known_offline(before_leave, &known_offline(self, before_leave), now);
        if !derive::playback_active(&view, &gating) {
            return false;
        }
        let mut registry = lock(&self.registry);
        let Registry { peers, grace_file } = &mut *registry;
        match peers.get_mut(user) {
            Some(entry) if entry.conn_id == conn_id && entry.info.presence == Presence::Lost => {
                let until = now + derive::OUTAGE_GRACE_MILLIS;
                entry.info.grace_until = Some(until);
                *grace_file = view.now_playing;
                tracing::info!(user = %user.0, until, "playing on through an outage grace window");
                true
            }
            _ => false,
        }
    }

    /// Close every open outage grace window. Returns whether any was open
    /// (the caller then broadcasts the peer list).
    fn close_grace_windows(&self) -> bool {
        let mut registry = lock(&self.registry);
        let Registry { peers, grace_file } = &mut *registry;
        let mut any = grace_file.take().is_some();
        for entry in peers.values_mut() {
            any |= entry.info.grace_until.take().is_some();
        }
        any
    }

    /// Outage grace windows exist only while their file keeps playing:
    /// close them all if the intent latch went Paused or now-playing moved
    /// off that file (a client write or merge, which clients refuse inside
    /// a window but a race can still land). Without this a window would
    /// outlive the playback it protects, and a later play press would play
    /// past a dropped committed user. A pause on the same file is a
    /// window-ending pause like any other, so the group then follows the
    /// furthest-behind peer ([`Self::follow_laggard`]); a file change
    /// needs no rejoin (everyone starts the new file afresh). Cheap when no
    /// window is open (one lock, no view).
    async fn reconcile_grace_windows(&self) {
        let Some(file) = lock(&self.registry).grace_file else {
            return;
        };
        let (paused, moved) = {
            let state = lock(&self.state);
            (
                dessplay_core::resolve_value(&state.playback_intent)
                    != Some(PlaybackIntent::Playing),
                dessplay_core::resolve_value(&state.now_playing)
                    .flatten()
                    .map(|np| np.file)
                    != Some(file),
            )
        };
        if !(paused || moved) || !self.close_grace_windows() {
            return;
        }
        tracing::info!(
            paused,
            moved,
            "playback stopped; closing outage grace windows"
        );
        if !moved {
            self.follow_laggard(file).await;
        }
        broadcast_peer_list(self);
    }

    /// A pause just ended outage grace windows on `file` while the dropped
    /// users may still be away, playing on alone and drifting from the
    /// group (each side paused when its own clock said so). Hand authority
    /// to the furthest-behind peer (design.md, Presence: outage grace):
    /// following the front instead would skip the rest of the room
    /// forward to a returning client that played on longer, or skip that
    /// client forward if it played on shorter.
    async fn follow_laggard(&self, file: Ed2kHash) {
        let still_on_file = dessplay_core::resolve_value(&lock(&self.state).now_playing)
            .flatten()
            .map(|np| np.file)
            == Some(file);
        if still_on_file {
            tracing::info!(%file, "outage pause: following the furthest-behind peer");
            self.server_write(|state, actor, ts| {
                state.set_seek_authority(actor, ts, SeekAuthority::Laggard(file))
            })
            .await;
        }
    }

    /// Playback resumed after an outage pause: pin whoever is
    /// furthest behind right now as the group's position source
    /// ([`SeekAuthority::Anchor`]), followed like a seeker until the next
    /// seek, file change or EOF. Following the furthest-behind peer live
    /// while playing would let any momentary stall drag the room back
    /// again and again. With nobody loaded, back to Server authority.
    ///
    /// "Resumed" means intent Playing **and** nobody blocking. A play press
    /// into a block still latches Playing (design.md, Playback Rules), and
    /// pinning then would anchor a paused room: a blocking user who later
    /// returns behind would follow the anchor forward and skip video. The
    /// hook runs on every client op and merge, so the pin lands within a
    /// position tick of the last blocker clearing. Cheap unless the
    /// Laggard is in force with intent Playing (one lock, no view); then
    /// positions tick at the paused 1s cadence.
    async fn pin_rejoin_anchor(&self) {
        let laggard_file = {
            let state = lock(&self.state);
            match dessplay_core::resolve_value(&state.seek_authority) {
                Some(SeekAuthority::Laggard(file))
                    if dessplay_core::resolve_value(&state.playback_intent)
                        == Some(PlaybackIntent::Playing) =>
                {
                    Some(file)
                }
                _ => None,
            }
        };
        let Some(file) = laggard_file else {
            return;
        };
        let peers = lock(&self.registry).peer_infos();
        let gating =
            derive::merge_known_offline(&peers, &known_offline(self, &peers), (self.clock)());
        let authority = {
            let view = lock(&self.state).view();
            if view.now_playing != Some(file) {
                return; // a file change resets authority on its own
            }
            if !derive::playback_active(&view, &gating) {
                return; // pressed play into a block: not resumed yet
            }
            match derive::rejoin_laggard(&view, &peers) {
                Some((user, pos)) => {
                    tracing::info!(
                        user = %user.0,
                        position_millis = pos.position_millis,
                        "unpaused after an outage pause; anchoring on the furthest-behind peer"
                    );
                    SeekAuthority::Anchor { user, file }
                }
                None => SeekAuthority::Server,
            }
        };
        self.server_write(|state, actor, ts| state.set_seek_authority(actor, ts, authority))
            .await;
    }

    /// If `user` holds seek authority, the server takes it (so nobody
    /// syncs to a ghost).
    async fn take_authority_from(&self, user: &UserId) {
        let holds = {
            let state = lock(&self.state);
            matches!(
                dessplay_core::resolve_value(&state.seek_authority),
                Some(SeekAuthority::User(UserSeek { user: holder, .. })
                    | SeekAuthority::Anchor { user: holder, .. })
                    if holder == *user
            )
        };
        if holds {
            tracing::debug!(user = %user.0, "rescuing seek authority from a gone user");
            self.server_write(|state, actor, ts| {
                state.set_seek_authority(actor, ts, SeekAuthority::Server)
            })
            .await;
        }
    }
}

/// The AniDB worker's view of the server: the shared clock, the
/// resolved state, server-authored writes, and the queue storage.
struct SharedHost<T>(Arc<Shared<T>>);

impl<T: Transport> AniDbHost for SharedHost<T> {
    fn now(&self) -> u64 {
        (self.0.clock)()
    }

    fn view(&self) -> StateView {
        lock(&self.0.state).view()
    }

    async fn write_metadata(&self, hash: Ed2kHash, metadata: AniDbMetadata) {
        self.0
            .server_write(move |state, actor, ts| {
                state.set_anidb_metadata(actor, ts, hash, Some(metadata))
            })
            .await;
    }

    async fn write_relations(&self, series: AniDbSeriesId, relations: SeriesRelations) {
        self.0
            .server_write(move |state, actor, ts| {
                state.set_series_relations(actor, ts, series, relations)
            })
            .await;
    }

    async fn write_catalog(&self, hash: Ed2kHash, entry: FileCatalogEntry) {
        self.0
            .server_write(move |state, actor, ts| state.set_file_catalog(actor, ts, hash, entry))
            .await;
    }

    fn with_storage<R>(&self, f: impl FnOnce(&mut ServerStorage) -> R) -> Option<R> {
        lock(&self.0.storage).as_mut().map(f)
    }
}

/// Default [`ServerConfig::peer_outbox_limit`]: 64 MiB, room for several
/// full-state frames (a snapshot measured ~9 MiB in 2026-10) queued
/// behind a slow but honest reader before it is written off.
pub const PEER_OUTBOX_LIMIT: usize = 64 * 1024 * 1024;

/// Cadence of StateHash broadcasts and storage flushes.
const HASH_INTERVAL: Duration = Duration::from_secs(30);
const FLUSH_INTERVAL: Duration = Duration::from_secs(30);
/// How often the presence sweeper looks for Lost -> Departed promotions.
const SWEEP_INTERVAL: Duration = Duration::from_secs(1);
/// How long after the connection died (~30s of silence, the QUIC idle
/// timeout) a Lost peer becomes Departed — 60s of silence total, per
/// docs/design.md (Presence).
const DEPART_AFTER_MILLIS: u64 = 30_000;
/// How long a known user stays visible in `known_offline` after their last
/// connect/disconnect, per docs/design.md #15 ("hidden after 30 days").
const KNOWN_USER_RETENTION_MILLIS: u64 = 30 * 24 * 60 * 60 * 1000;

/// Resolve the snapshot the server starts from.
///
/// - `None` storage, or `Ok(None)` (no stored row) — a genuine first run:
///   fresh epoch-1 state.
/// - `Ok(Some(snapshot))` — the stored snapshot, used as-is.
/// - `Err(e)` — a load failure (a corrupt/truncated blob, a layout the
///   forward-compat [`CrdtState::decode_snapshot`] cannot read, or a
///   SQLite read error). This is **fatal**: the server is authoritative
///   and cannot re-sync its lost state from anyone, so it refuses to
///   start rather than silently discard the playlist/List/metadata/...
///   and reset the epoch to 1. An operator can then investigate or
///   restore the database.
fn initial_snapshot(storage: Option<&ServerStorage>) -> Result<StateSnapshot, String> {
    let fresh = || StateSnapshot {
        epoch: Epoch(1),
        state: CrdtState::new(),
    };
    match storage.map(ServerStorage::load_state) {
        // No storage, or no stored row: a genuine first run.
        None | Some(Ok(None)) => Ok(fresh()),
        // A stored snapshot: use it.
        Some(Ok(Some(snapshot))) => Ok(snapshot),
        // A load failure must never be collapsed into "first run": doing
        // so silently discards authoritative state and resets the epoch.
        Some(Err(e)) => Err(format!(
            "refusing to start: cannot load the authoritative state snapshot from \
             the server database ({e}); the snapshot may be corrupt or from an \
             incompatible version — investigate or restore the database rather \
             than losing server state (playlist, the List, watched flags, AniDB \
             metadata, file catalog, relations, chat) and resetting the epoch"
        )),
    }
}

/// One-time startup migration collapsing legacy standalone AniDB-linked
/// playlist files into `Series` entries. Gated on the `kv` flag
/// [`crate::storage::PLAYLIST_SERIES_MIGRATED_KEY`] so future manually
/// added standalone files are never auto-converted on restart. Bumps the
/// epoch and persists when the collapse modifies the playlist so upgrading
/// clients adopt wholesale.
fn maybe_migrate_playlist_series(
    snapshot: &mut StateSnapshot,
    storage: Option<&ServerStorage>,
    clock: &Clock,
) -> Result<(), String> {
    let Some(storage) = storage else {
        return Ok(());
    };
    let already = storage
        .kv_get(crate::storage::PLAYLIST_SERIES_MIGRATED_KEY)
        .map_err(|e| format!("reading playlist series migration flag: {e}"))?;
    if already.as_deref() == Some("1") {
        return Ok(());
    }
    let now = (clock)();
    let mut last = snapshot.state.max_lww_timestamp().0.max(now);
    let mut stamp = || {
        last = last.saturating_add(1);
        SharedTimestamp(last)
    };
    let ops = dessplay_core::playlist::collapse_files_to_series(
        &mut snapshot.state,
        ActorId::SERVER,
        &mut stamp,
    );
    if !ops.is_empty() {
        snapshot.epoch = Epoch(snapshot.epoch.0 + 1);
        storage
            .save_state(snapshot, now as i64)
            .map_err(|e| format!("persisting collapsed series playlist snapshot: {e}"))?;
        tracing::info!(
            epoch = snapshot.epoch.0,
            ops = ops.len(),
            "collapsed legacy playlist files into series entries"
        );
    }
    storage
        .kv_set(crate::storage::PLAYLIST_SERIES_MIGRATED_KEY, "1")
        .map_err(|e| format!("recording playlist series migration flag: {e}"))?;
    Ok(())
}

/// Run the accept loop until the listener fails. Each connection gets
/// its own task. State is loaded from `storage` if present; a fresh
/// server starts at epoch 1 (clients persist real epochs, so epoch 0
/// always reads as stale and gets a snapshot).
///
/// Returns `Err` (refusing to start) if the stored snapshot exists but
/// cannot be loaded — see [`initial_snapshot`]. The server is
/// authoritative and cannot re-sync its lost state from anyone, so a
/// load failure must never be silently treated as a fresh start.
pub async fn run<L: Listener>(
    listener: L,
    transfer_listener: L,
    config: ServerConfig,
    clock: Clock,
    storage: Option<ServerStorage>,
) -> Result<(), String>
where
    L::Conn: Transport,
{
    let config = Arc::new(config);
    let mut initial = initial_snapshot(storage.as_ref())?;
    maybe_migrate_playlist_series(&mut initial, storage.as_ref(), &clock)?;
    // Lamport floor from stored state: a restart must not re-issue
    // stamps the previous incarnation already spent.
    let last_issued = initial.state.max_lww_timestamp().0;
    let shared = Arc::new(Shared::<L::Conn> {
        registry: Mutex::new(Registry {
            peers: HashMap::new(),
            grace_file: None,
        }),
        state: Mutex::new(initial.state),
        catalog_index: Mutex::new(CatalogEpisodeIndexCache::new()),
        epoch: AtomicU64::new(initial.epoch.0),
        last_issued: AtomicU64::new(last_issued),
        dirty: AtomicBool::new(false),
        storage: Mutex::new(storage),
        clock: Arc::clone(&clock),
        auth_limiter: Mutex::new(AuthLimiter::new(config.auth_limit)),
        trace_store: Mutex::new(crate::trace::FactoryTraceStore::new()),
    });
    let mut next_conn_id: u64 = 0;

    // Divergence-alarm hashes.
    {
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(HASH_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tick.tick().await; // skip the immediate tick
            loop {
                tick.tick().await;
                let msg = {
                    let state = lock(&shared.state);
                    ServerControl::StateHash {
                        epoch: Epoch(shared.epoch.load(Ordering::SeqCst)),
                        hash: state.view_hash(),
                    }
                };
                shared.broadcast_control(&msg, None);
            }
        });
    }
    // Periodic persistence.
    {
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(FLUSH_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tick.tick().await;
            loop {
                tick.tick().await;
                shared.flush();
            }
        });
    }
    // Presence sweeper: Lost -> Departed promotions, outage grace expiry.
    {
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(SWEEP_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                sweep_departed(&shared).await;
                sweep_grace(&shared).await;
            }
        });
    }
    // The AniDB worker (needs storage for its queues).
    if let Some(anidb) = config.anidb.clone() {
        if lock(&shared.storage).is_some() {
            let host = SharedHost(Arc::clone(&shared));
            tokio::spawn(worker::run(host, anidb.api, anidb.titles, anidb.curator));
        } else {
            tracing::warn!("AniDB configured but the server has no storage; disabled");
        }
    }
    // Scheduled compaction.
    match config.compaction {
        CompactionSchedule::Disabled => {}
        CompactionSchedule::Every(period) => {
            let shared = Arc::clone(&shared);
            let chat_keep = config.chat_keep;
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(period).await;
                    run_compaction(&shared, chat_keep).await;
                }
            });
        }
        CompactionSchedule::DailyUtc { hour, minute } => {
            let shared = Arc::clone(&shared);
            let chat_keep = config.chat_keep;
            tokio::spawn(async move {
                loop {
                    let wait = millis_until_daily_utc((shared.clock)(), hour, minute);
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    run_compaction(&shared, chat_keep).await;
                }
            });
        }
    }

    // Transfer connections: the second, bulk-DSCP QUIC connection each
    // client dials after AuthOk (control port + 1). Bound to a session
    // by TransferAuth's token; carries relay streams and nothing else.
    {
        let config = Arc::clone(&config);
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let mut next_transfer_id: u64 = 0;
            loop {
                let (conn, remote) = match transfer_listener.accept().await {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        tracing::info!("transfer listener stopped: {e}");
                        return;
                    }
                };
                let transfer_id = next_transfer_id;
                next_transfer_id += 1;
                let config = Arc::clone(&config);
                let shared = Arc::clone(&shared);
                tokio::spawn(async move {
                    serve_transfer_connection(Arc::new(conn), transfer_id, remote, config, shared)
                        .await;
                });
            }
        });
    }

    loop {
        let (conn, remote) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                tracing::info!("listener stopped: {e}");
                shared.flush();
                return Ok(());
            }
        };
        let conn_id = next_conn_id;
        next_conn_id += 1;
        let config = Arc::clone(&config);
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            serve_connection(Arc::new(conn), conn_id, remote, config, shared).await;
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Milliseconds from `now` (unix millis) until the next daily UTC
/// occurrence of `hour:minute`. Never returns 0 — an exact hit waits a
/// full day, which keeps the schedule loop from spinning.
fn millis_until_daily_utc(now: u64, hour: u8, minute: u8) -> u64 {
    const DAY: u64 = 24 * 60 * 60 * 1000;
    let target = (hour as u64 * 60 + minute as u64) * 60 * 1000;
    let into_day = now % DAY;
    let wait = (target + DAY - into_day) % DAY;
    if wait == 0 { DAY } else { wait }
}

async fn send_control<T: Transport>(conn: &T, msg: &ServerControl) -> bool {
    let Ok(frame) = wire::encode(&WireMessage::Control(msg.clone())) else {
        return false;
    };
    conn.send_control(&frame).await.is_ok()
}

/// Queue a message on an authenticated peer's control stream.
fn send_to<T: Transport>(peer: &PeerConn<T>, msg: &ServerControl) -> bool {
    let Ok(frame) = wire::encode(&WireMessage::Control(msg.clone())) else {
        return false;
    };
    peer.send(frame.into())
}

/// Send a terminal rejection, then wait (bounded) for the client to act
/// on it before closing: closing immediately can discard the unflushed
/// frame, leaving the client with a generic connection loss it would
/// retry forever (the Goodbye pattern, server-side).
async fn reject_and_close<T: Transport>(conn: &T, msg: &ServerControl, reason: &str) {
    send_control(conn, msg).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match conn.recv().await {
                Ok(TransportEvent::Closed { .. }) | Err(_) => break,
                Ok(_) => continue,
            }
        }
    })
    .await;
    conn.close(reason).await;
}

/// Every known user (design.md #15) not currently **Present**, within the
/// retention window — the persisted counterpart to the in-memory registry,
/// so a user who hasn't connected this session (possibly not since a
/// server restart) can still be named and acted on.
///
/// Only `Presence::Present` peers are excluded here, not Lost/Departed
/// ones: those still hold a `registry.peers` entry (it is never removed,
/// only its presence flips), but they are *not* "fully represented"
/// on-screen the way a Present peer is -- a Departed peer's only client-side
/// display today is the plain dim line this field replaces. The finer
/// dedup (Lost peers already get a row; a committed-absent Departed peer
/// gets a blocker row) happens client-side against `rows`, which is built
/// from the full peer list and knows about that gating state; this
/// function only needs to avoid listing someone who is plainly, currently
/// here.
fn known_offline<T>(shared: &Shared<T>, peers: &[PeerInfo]) -> Vec<KnownUser> {
    let Some(storage) = &*lock(&shared.storage) else {
        return Vec::new();
    };
    let cutoff = (shared.clock)().saturating_sub(KNOWN_USER_RETENTION_MILLIS) as i64;
    let known = match storage.known_users(cutoff) {
        Ok(known) => known,
        Err(e) => {
            tracing::error!("loading known_users: {e}");
            return Vec::new();
        }
    };
    known
        .into_iter()
        .filter(|(username, _)| {
            !peers
                .iter()
                .any(|p| &p.username == username && p.presence == Presence::Present)
        })
        .map(|(username, last_seen)| KnownUser {
            username,
            last_seen: last_seen as u64,
        })
        .collect()
}

/// Record `username`'s last-seen timestamp (design.md #15), on connect and
/// disconnect alike. Best-effort: a storage error only logs, since presence
/// tracking must not depend on it.
fn record_seen<T>(shared: &Shared<T>, username: &UserId, at: u64) {
    if let Some(storage) = &*lock(&shared.storage)
        && let Err(e) = storage.record_seen(username, at as i64)
    {
        tracing::error!(user = %username.0, "recording known_users last_seen: {e}");
    }
}

/// Push the current peer list (all presence stages) to every live
/// connection.
fn broadcast_peer_list<T: Transport>(shared: &Shared<T>) {
    let peers = lock(&shared.registry).peer_infos();
    let known_offline = known_offline(shared, &peers);
    let msg = ServerControl::PeerList {
        peers,
        known_offline,
    };
    shared.broadcast_control(&msg, None);
}

/// Promote Lost peers past the departure threshold, then apply the
/// departure consequences (peer-list push, forced pause, seek-authority
/// rescue).
async fn sweep_departed<T: Transport>(shared: &Shared<T>) {
    let now = (shared.clock)();
    let promoted: Vec<(UserId, Role)> = {
        let mut registry = lock(&shared.registry);
        registry
            .peers
            .iter_mut()
            .filter(|(_, entry)| {
                entry.info.presence == Presence::Lost
                    && entry
                        .lost_at
                        .is_some_and(|t| now.saturating_sub(t) >= DEPART_AFTER_MILLIS)
            })
            .map(|(user, entry)| {
                entry.info.presence = Presence::Departed;
                (user.clone(), entry.info.role)
            })
            .collect()
    };
    if promoted.is_empty() {
        return;
    }
    broadcast_peer_list(shared);
    for (user, role) in promoted {
        tracing::info!("{user:?} departed");
        if role == Role::Interactive {
            // No force_pause here. A timeout-ladder departure was already
            // force-paused at its Lost transition 30s earlier; the peer is
            // only promoted here from Presence::Lost. Re-pausing would
            // clobber a legitimate resume that the *present* users made
            // during the Lost window -- an absent Maybe/NotWatching/Away
            // peer is non-blocking, so pressing play then is valid -- with
            // a strictly-later Lamport stamp that wins the LWW. Departed
            // only changes gating. (The graceful-quit path force-pauses on
            // its own immediate-departure arm, which never enters Lost.)
            // We still reclaim seek authority from a departed holder.
            shared.take_authority_from(&user).await;
        }
    }
}

/// End expired outage grace windows (design.md, Presence): the first to
/// run out pauses everyone, and the forced pause closes every window —
/// the group stops waiting on all its absent members at once, a later
/// drop's included.
async fn sweep_grace<T: Transport>(shared: &Shared<T>) {
    let now = (shared.clock)();
    let expired: Vec<UserId> = lock(&shared.registry)
        .peers
        .iter()
        .filter(|(_, entry)| entry.info.grace_until.is_some_and(|until| until <= now))
        .map(|(user, _)| user.clone())
        .collect();
    if expired.is_empty() {
        return;
    }
    tracing::info!(users = ?expired, "outage grace ran out; pausing everyone");
    shared.force_pause().await;
}

/// How an authenticated connection ended.
enum AuthedEnd {
    /// The client said Goodbye: depart immediately (Present -> Departed),
    /// skipping the Lost stage but staying listed.
    Goodbye,
    /// The connection died: the user becomes Lost.
    Lost(String),
}

async fn serve_connection<T: Transport>(
    conn: Arc<T>,
    conn_id: u64,
    remote: SocketAddr,
    config: Arc<ServerConfig>,
    shared: Arc<Shared<T>>,
) {
    let clock = Arc::clone(&shared.clock);
    // ---- Await Auth or pre-session FetchFactoryTrace (bounded).
    enum AuthOutcome {
        Auth {
            username: UserId,
            password: String,
            role: Role,
            epoch: Epoch,
            protocol_version: u32,
        },
        FetchFactoryTrace {
            password: String,
            protocol_version: u32,
            target: UserId,
            since_wall_ms: Option<u64>,
        },
        /// A control frame that does not decode as `Auth` — the
        /// signature of a pre-versioning client, whose `Auth` is a
        /// strict prefix of the current shape (or of plain garbage).
        Undecodable,
        /// Closed, or a decodable-but-wrong first message.
        Dead,
    }
    let auth = tokio::time::timeout(config.auth_timeout, async {
        loop {
            match conn.recv().await {
                Ok(TransportEvent::Control(bytes)) => {
                    match wire::decode::<WireMessage>(&bytes) {
                        Ok(WireMessage::Control(ServerControl::Auth {
                            username,
                            password,
                            role,
                            epoch,
                            protocol_version,
                        })) => {
                            return AuthOutcome::Auth {
                                username,
                                password,
                                role,
                                epoch,
                                protocol_version,
                            };
                        }
                        Ok(WireMessage::Control(ServerControl::FetchFactoryTrace {
                            password,
                            protocol_version,
                            target,
                            since_wall_ms,
                        })) => {
                            return AuthOutcome::FetchFactoryTrace {
                                password,
                                protocol_version,
                                target,
                                since_wall_ms,
                            };
                        }
                        Ok(_) => return AuthOutcome::Dead, // protocol violation
                        Err(_) => return AuthOutcome::Undecodable,
                    }
                }
                Ok(TransportEvent::Closed { .. }) | Err(_) => return AuthOutcome::Dead,
                Ok(_) => continue, // ignore datagrams/streams pre-auth
            }
        }
    })
    .await;

    let (username, password, role, client_epoch) = match auth {
        Err(_) | Ok(AuthOutcome::Dead) => {
            tracing::debug!(%remote, "connection closed before authenticating");
            conn.close("authentication required").await;
            return;
        }
        Ok(AuthOutcome::Undecodable) => {
            // An old binary cannot decode ProtocolMismatch; AuthFailed
            // has kept its discriminant since v0, so it at least fails
            // fast with a readable (if generic) refusal.
            tracing::warn!(%remote, "undecodable Auth: pre-versioning client (or garbage)");
            reject_and_close(
                &*conn,
                &ServerControl::AuthFailed,
                "protocol version too old",
            )
            .await;
            return;
        }
        Ok(AuthOutcome::FetchFactoryTrace {
            password,
            protocol_version,
            target,
            since_wall_ms,
        }) => {
            serve_fetch_factory_trace(
                &*conn,
                remote,
                &config,
                &shared,
                password,
                protocol_version,
                target,
                since_wall_ms,
            )
            .await;
            return;
        }
        Ok(AuthOutcome::Auth {
            username,
            password,
            role,
            epoch,
            protocol_version,
        }) => {
            // Version before password: a mismatched client should hear
            // "update" even when its stored password is also stale.
            if protocol_version != PROTOCOL_VERSION {
                tracing::warn!(
                    user = %username.0,
                    %remote,
                    client_version = protocol_version,
                    server_version = PROTOCOL_VERSION,
                    "auth refused: protocol version mismatch"
                );
                reject_and_close(
                    &*conn,
                    &ServerControl::ProtocolMismatch {
                        server_version: PROTOCOL_VERSION,
                    },
                    "protocol version mismatch",
                )
                .await;
                return;
            }
            (username, password, role, epoch)
        }
    };
    // After the version check, so a stale client behind a throttled
    // address still hears "update". A throttled refusal is the same
    // terminal AuthFailed: a bare close would read as a network blip,
    // and the client would keep redialing into the throttle.
    let verdict =
        lock(&shared.auth_limiter).judge(remote.ip(), tokio::time::Instant::now(), || {
            password == config.password
        });
    match verdict {
        Verdict::Accept => {}
        Verdict::Reject => {
            tracing::warn!(user = %username.0, %remote, "auth failed: bad password");
            reject_and_close(&*conn, &ServerControl::AuthFailed, "bad password").await;
            return;
        }
        Verdict::Throttled => {
            tracing::warn!(
                user = %username.0,
                %remote,
                "auth refused: too many failed attempts from this address"
            );
            reject_and_close(
                &*conn,
                &ServerControl::AuthFailed,
                "too many failed attempts",
            )
            .await;
            return;
        }
    }
    // Authenticated: only now may the peer send more than its
    // handshake-sized `Auth` (Transport::admit).
    conn.admit();

    // From here on every reliable send to this peer is queued on its
    // own writer (see `outbox`): no broadcast ever waits on it.
    let peer = Arc::new(PeerConn::new(
        Arc::clone(&conn),
        username.0.clone(),
        config.peer_outbox_limit,
    ));
    let transfer_token: u64 = rand::random();

    // ---- Register, superseding any existing entry for this user (a
    // reconnecting client — possibly one whose old connection hasn't
    // died yet, possibly one currently Lost or Departed). AuthOk is
    // queued under the registry lock, just before the insert: it
    // precedes anything a broadcast can queue for this connection (a
    // broadcast finds it only through the registry), and a client
    // quick to present its token in `TransferAuth` finds the session
    // already registered.
    let superseded = {
        let mut registry = lock(&shared.registry);
        send_to(
            &peer,
            &ServerControl::AuthOk {
                observed_addr: remote,
                transfer_token,
            },
        );
        let superseded = registry.peers.insert(
            username.clone(),
            PeerEntry {
                conn_id,
                conn: Some(Arc::clone(&peer)),
                transfer_token,
                transfer_conn: None,
                transfer_conn_id: None,
                relay_tx: None,
                info: PeerInfo {
                    username: username.clone(),
                    role,
                    presence: Presence::Present,
                    addresses: vec![remote],
                    connected_since: clock(),
                    // A return closes the user's window.
                    grace_until: None,
                },
                lost_at: None,
            },
        );
        // The return may have closed the last open window.
        if !registry
            .peers
            .values()
            .any(|p| p.info.grace_until.is_some())
        {
            registry.grace_file = None;
        }
        superseded
    };
    if let Some(old) = superseded {
        tracing::debug!(user = %username.0, "superseding the user's old connection");
        if let Some(conn) = old.conn {
            conn.close("superseded by a new connection").await;
        }
        // The old session's transfer connection dies with it — its
        // token is no longer valid, and the new session binds its own.
        if let Some(transfer) = old.transfer_conn {
            transfer.close("superseded by a new connection").await;
        }
    }
    // Seeders are never listed as users (design.md, Client Roles) and are
    // excluded from every presence-derived line -- including known_offline,
    // which they would otherwise leak into once no longer Present.
    if role == Role::Interactive {
        record_seen(&shared, &username, clock());
    }
    broadcast_peer_list(&shared);

    // ---- Initial state sync: since protocol v13 the server does NOT
    // volunteer one here. It waits for the client's post-auth
    // `SyncStatus` (epoch + view hash) and decides in `serve_authed` —
    // merge iff both match, snapshot otherwise. Deciding on `Auth`'s
    // bare epoch was the DB-restore hole: a restored backup colliding
    // with the clients' epoch bought a merge, and the union re-polluted
    // the freshly restored state. `client_epoch` is informational now.
    tracing::debug!(
        user = %username.0,
        client_epoch = client_epoch.0,
        "authenticated; awaiting SyncStatus for the initial sync"
    );
    tracing::info!("{username:?} connected from {remote} as {role:?}");

    // ---- Serve until the connection ends.
    let end = serve_authed(&peer, conn_id, &username, role, &shared).await;

    // A newer connection may have superseded us while we were closing;
    // in that case the registry entry is no longer ours to touch.
    let (still_ours, dead_transfer, last_viewer_left, before_leave) = {
        let mut registry = lock(&shared.registry);
        // The peers as they were before this leave, for the last-viewer
        // saved position (the leaver counts) and the outage grace decision.
        let before_leave = registry.peer_infos();
        let (still_ours, dead_transfer) = match registry.peers.get_mut(&username) {
            Some(entry) if entry.conn_id == conn_id => {
                // The transfer connection dies with the session that
                // authorized it (closed outside the lock, below).
                let dead_transfer = entry.transfer_conn.take();
                entry.transfer_conn_id = None;
                match end {
                    // A clean quit is an *immediate departure*, not a
                    // registry removal: the peer stays listed as Departed
                    // (the dim "left" line), and a committed (Watching)
                    // quitter keeps gating until acknowledged — design.md
                    // (User States) waits for a committed user even when
                    // absent, "Lost, Departed, or quit". Skipping the Lost
                    // stage is the only thing a Goodbye buys over a timeout.
                    AuthedEnd::Goodbye => {
                        entry.conn = None;
                        entry.relay_tx = None;
                        entry.info.presence = Presence::Departed;
                        entry.lost_at = Some(clock());
                    }
                    AuthedEnd::Lost(_) => {
                        entry.conn = None;
                        entry.relay_tx = None;
                        entry.info.presence = Presence::Lost;
                        entry.lost_at = Some(clock());
                    }
                }
                (true, dead_transfer)
            }
            _ => (false, None),
        };
        let nobody_watching = !registry
            .peers
            .values()
            .any(|p| p.info.presence == Presence::Present && p.info.role == Role::Interactive);
        let last_viewer_left = (still_ours && role == Role::Interactive && nobody_watching)
            .then(|| before_leave.clone());
        (still_ours, dead_transfer, last_viewer_left, before_leave)
    };
    if let Some(transfer) = dead_transfer {
        transfer.close("session ended").await;
    }
    if !still_ours {
        return;
    }

    if role == Role::Interactive {
        record_seen(&shared, &username, clock());
    }
    // The last present viewer leaving mid-file saves where they were
    // (design.md, Playback Rules: Saved position). Lost counts as leaving
    // here; the later Lost -> Departed promotion (`sweep_departed`) is not
    // a second leave, and their samples are unchanged by then anyway.
    if let Some(peers) = last_viewer_left {
        let saved = {
            let mut state = lock(&shared.state);
            dessplay_core::resolve_value(&state.now_playing)
                .flatten()
                .and_then(|np| shared.saved_position_op(&mut state, &peers, np.file))
                .map(|op| (Epoch(shared.epoch.load(Ordering::SeqCst)), op))
        };
        if let Some((epoch, op)) = saved {
            shared.broadcast_server_op(epoch, op).await;
        }
    }
    match end {
        AuthedEnd::Goodbye => {
            tracing::info!("{username:?} quit");
            peer.close("goodbye").await;
            broadcast_peer_list(&shared);
            if role == Role::Interactive {
                shared.force_pause().await;
                shared.take_authority_from(&username).await;
            }
        }
        AuthedEnd::Lost(reason) => {
            tracing::info!("{username:?} lost: {reason}");
            // Dropped mid-play: play on through an outage grace window
            // instead of pausing (design.md, Presence). The window must be
            // in the same peer list that first shows them Lost — a list
            // without it would make a committed user block at once.
            let windowed = role == Role::Interactive
                && shared.open_grace_window(&username, conn_id, &before_leave);
            broadcast_peer_list(&shared);
            if role == Role::Interactive {
                if !windowed {
                    shared.force_pause().await;
                }
                // The group goes on without them either way: hand seek
                // authority to whoever is still here (Server authority
                // follows the furthest-ahead present peer).
                shared.take_authority_from(&username).await;
            }
        }
    }
}

/// Serve one **transfer connection**: await its `TransferAuth`, bind it
/// to the session whose token it presents, then accept relay streams
/// until it dies. Its death clears only itself — presence is keyed to
/// the control connection, so a flaky transfer path degrades transfers,
/// never liveness.
async fn serve_transfer_connection<T: Transport>(
    conn: Arc<T>,
    transfer_id: u64,
    remote: SocketAddr,
    config: Arc<ServerConfig>,
    shared: Arc<Shared<T>>,
) {
    // ---- Await TransferAuth (bounded, like Auth). The client opens
    // its relay stream right after sending TransferAuth — there is no
    // bind ack to wait for — so a stream can arrive here first. Such
    // early streams are kept and classified after binding: dropping one
    // resets the client's freshly-announced relay stream, which tears
    // down its whole transfer link and leaves it redialing on backoff.
    let mut early_streams: Vec<BiStream> = Vec::new();
    let auth = tokio::time::timeout(config.auth_timeout, async {
        loop {
            match conn.recv().await {
                Ok(TransportEvent::Control(bytes)) => {
                    match wire::decode::<WireMessage>(&bytes) {
                        Ok(WireMessage::Control(ServerControl::TransferAuth {
                            username,
                            token,
                        })) => return Some((username, token)),
                        _ => return None, // protocol violation
                    }
                }
                Ok(TransportEvent::IncomingStream(stream)) => early_streams.push(stream),
                Ok(TransportEvent::Closed { .. }) | Err(_) => return None,
                Ok(_) => continue, // ignore datagrams pre-bind
            }
        }
    })
    .await;
    let Ok(Some((username, token))) = auth else {
        tracing::debug!(%remote, "transfer connection closed before binding");
        conn.close("transfer authentication required").await;
        return;
    };

    // ---- Validate against the live session and bind. The token is the
    // whole credential: it proves this dialer heard our AuthOk over the
    // authenticated control connection.
    let superseded = {
        let mut registry = lock(&shared.registry);
        match registry.peers.get_mut(&username) {
            Some(entry) if entry.conn.is_some() && entry.transfer_token == token => {
                let old = entry.transfer_conn.replace(Arc::clone(&conn));
                entry.transfer_conn_id = Some(transfer_id);
                // A fresh transfer connection invalidates the old one's
                // relay stream registration.
                entry.relay_tx = None;
                Ok(old)
            }
            Some(_) => Err("stale or invalid transfer token"),
            None => Err("no such session"),
        }
    };
    let superseded = match superseded {
        Ok(old) => old,
        Err(reason) => {
            tracing::warn!(user = %username.0, %remote, "transfer bind refused: {reason}");
            conn.close(reason).await;
            return;
        }
    };
    if let Some(old) = superseded {
        old.close("superseded by a new transfer connection").await;
    }
    // Bound: the token proved the session. Nothing further is expected
    // on this control stream, but an unadmitted connection also keeps
    // its pre-admission receive window, which would throttle every
    // relayed upload through it.
    conn.admit();
    tracing::debug!(user = %username.0, %remote, "transfer connection bound");

    // Streams that raced ahead of the TransferAuth frame classify now,
    // exactly as if they had arrived after the bind.
    for stream in early_streams {
        tokio::spawn(classify_stream(
            stream,
            username.clone(),
            Arc::clone(&conn),
            transfer_id,
            Arc::clone(&shared),
        ));
    }

    // ---- Accept streams until the connection ends. Each incoming
    // stream classifies itself by its first frame: `Hello` makes it the
    // peer's long-lived relay stream (small peer messages); an
    // `OpenTransfer` header makes it a per-transfer data stream, which
    // the server pumps byte-for-byte to the target (see `pump_transfer`)
    // so QUIC stream backpressure runs downloader <-> uploader end to
    // end.
    loop {
        match conn.recv().await {
            Ok(TransportEvent::IncomingStream(stream)) => {
                tokio::spawn(classify_stream(
                    stream,
                    username.clone(),
                    Arc::clone(&conn),
                    transfer_id,
                    Arc::clone(&shared),
                ));
            }
            Ok(TransportEvent::Closed { .. }) | Err(_) => break,
            Ok(_) => continue, // stray control frames / datagrams
        }
    }

    // Clear our registration — only if a newer transfer connection
    // hasn't already replaced it. Presence is deliberately untouched.
    let mut registry = lock(&shared.registry);
    if let Some(entry) = registry.peers.get_mut(&username)
        && entry.transfer_conn_id == Some(transfer_id)
    {
        entry.transfer_conn = None;
        entry.transfer_conn_id = None;
        entry.relay_tx = None;
        tracing::debug!(user = %username.0, "transfer connection ended");
    }
}

/// How long a fresh incoming stream may sit silent before its first
/// (classifying) frame; unclassified streams are dropped.
const STREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// Read a fresh incoming stream's first frame and become what it says:
/// the peer's relay stream (`Hello` — register the write half, then read
/// `Forward` envelopes for the connection's lifetime) or a data-stream
/// pump (`OpenTransfer` — see [`pump_transfer`]).
async fn classify_stream<T: Transport>(
    stream: BiStream,
    from: UserId,
    transfer_conn: Arc<T>,
    transfer_id: u64,
    shared: Arc<Shared<T>>,
) {
    let BiStream { send, mut recv } = stream;
    let header = tokio::time::timeout(STREAM_HEADER_TIMEOUT, read_frame(&mut recv)).await;
    let Ok(Ok(frame)) = header else {
        tracing::debug!(%from, "stream closed or silent before classifying; dropping");
        return;
    };
    match wire::decode::<RelayEnvelope>(&frame) {
        Ok(RelayEnvelope::Hello) => {
            // The peer's relay stream: register a queue onto its write
            // half so other peers can forward to it, then read its
            // envelopes here. A peer that stops reading it loses its
            // transfer connection, never anyone else's relays.
            let on_overflow = move || {
                tokio::spawn(async move {
                    transfer_conn.close("not reading its relay stream").await;
                });
            };
            let relay_tx = Outbox::spawn(
                format!("{} relay", from.0),
                RELAY_OUTBOX_LIMIT,
                send,
                on_overflow,
            );
            {
                let mut registry = lock(&shared.registry);
                if let Some(entry) = registry.peers.get_mut(&from)
                    && entry.transfer_conn_id == Some(transfer_id)
                {
                    entry.relay_tx = Some(relay_tx);
                }
            }
            tracing::debug!(user = %from.0, "relay stream opened");
            relay_reader(recv, from, shared).await;
        }
        Ok(RelayEnvelope::OpenTransfer { to, file }) => {
            pump_transfer(send, recv, from, to, file, shared).await;
        }
        Ok(other) => {
            tracing::warn!(%from, header = ?other, "stream opened with a non-header envelope");
        }
        Err(e) => tracing::warn!(%from, "undecodable stream header: {e}"),
    }
}

/// Pump a data stream between downloader and uploader: open the matching
/// stream on the target's transfer connection, announce it with a
/// `TransferFrom` header, then copy bytes both ways until either side
/// closes. The pump never decodes past the header — per-transfer
/// scheduling lives in the peers — and its bounded copy buffers are what
/// let QUIC's per-stream flow control propagate end to end: a slow
/// downloader stalls this pump, which stalls the uploader's stream, and
/// nobody's queue grows.
async fn pump_transfer<T: Transport>(
    down_send: Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    down_recv: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    from: UserId,
    to: UserId,
    file: dessplay_core::types::Ed2kHash,
    shared: Arc<Shared<T>>,
) {
    let target = {
        let registry = lock(&shared.registry);
        registry
            .peers
            .get(&to)
            .and_then(|p| p.transfer_conn.clone())
    };
    let Some(target) = target else {
        tracing::debug!(%from, %to, "transfer target has no transfer connection; dropping");
        return; // both halves drop; the downloader sees the close
    };
    let up = match target.open_stream().await {
        Ok(stream) => stream,
        Err(e) => {
            tracing::debug!(%from, %to, "opening pump stream to target: {e}");
            return;
        }
    };
    let BiStream {
        send: mut up_send,
        recv: mut up_recv,
    } = up;
    let header = RelayEnvelope::TransferFrom {
        from: from.clone(),
        file,
    };
    let Ok(frame) = wire::encode(&header) else {
        return;
    };
    if let Err(e) = write_frame(&mut up_send, &frame).await {
        tracing::debug!(%from, %to, "announcing pump stream: {e}");
        return;
    }
    tracing::debug!(%from, %to, %file, "transfer pump up");
    // Copy both directions; when either ends, the whole pump ends (a
    // half-closed transfer stream has no meaning — the downloader owns
    // the stream's lifetime).
    let mut down_recv = down_recv;
    let mut down_send = down_send;
    let a_to_b = async {
        let _ = tokio::io::copy(&mut down_recv, &mut up_send).await;
    };
    let b_to_a = async {
        let _ = tokio::io::copy(&mut up_recv, &mut down_send).await;
    };
    tokio::select! {
        _ = a_to_b => {}
        _ = b_to_a => {}
    }
    tracing::debug!(%from, %to, %file, "transfer pump down");
}

/// Read a peer's relay stream, forwarding each `Forward` envelope to its
/// target. Exits when the stream closes (connection gone). Lives as a
/// task for the connection's lifetime; clients only send `Forward`, so
/// a stray `Forwarded` is ignored.
async fn relay_reader<T: Transport>(
    mut recv: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    from: UserId,
    shared: Arc<Shared<T>>,
) {
    loop {
        let frame = match read_frame(&mut recv).await {
            Ok(frame) => frame,
            Err(_) => break,
        };
        match wire::decode::<RelayEnvelope>(&frame) {
            // Hello only classifies the stream; a repeat is harmless.
            Ok(RelayEnvelope::Hello) => {}
            Ok(RelayEnvelope::Forward { to, message }) => {
                shared.forward(&from, &to, message);
            }
            Ok(other) => {
                tracing::warn!(%from, envelope = ?other, "unexpected relay envelope; ignoring");
            }
            Err(e) => tracing::warn!(%from, "undecodable relay envelope: {e}"),
        }
    }
    tracing::trace!(%from, "relay reader exiting");
}

/// The post-auth message loop.
async fn serve_authed<T: Transport>(
    conn: &PeerConn<T>,
    conn_id: u64,
    username: &UserId,
    role: Role,
    shared: &Arc<Shared<T>>,
) -> AuthedEnd {
    let clock = &shared.clock;
    // Whether this connection's initial sync (the SyncStatus reply) has
    // been sent. The client sends SyncStatus exactly once per
    // connection; a duplicate is a protocol oddity and is ignored
    // rather than re-answered (a second snapshot could wipe ops the
    // now-Synced client generated after the first).
    let mut initial_sync_sent = false;
    // Per-connection rate limit for Houseguest v2 trace batches (1/15s, burst 4).
    let mut trace_limiter = crate::trace::ConnectionRateLimiter::new();
    loop {
        let event = match conn.recv().await {
            Ok(event) => event,
            Err(e) => return AuthedEnd::Lost(e.to_string()),
        };
        let (payload, via_datagram) = match event {
            TransportEvent::Control(bytes) => (bytes, false),
            TransportEvent::Datagram(bytes) => (bytes, true),
            TransportEvent::IncomingStream(_) => {
                // Relay streams belong on the transfer connection since
                // protocol v8; a stream here is a protocol violation
                // (and unreachable for a version-matched client).
                tracing::warn!(user = %username.0, "stream on the control connection; ignoring");
                continue;
            }
            TransportEvent::Closed { reason } => return AuthedEnd::Lost(reason),
        };
        let msg: WireMessage = match wire::decode(&payload) {
            Ok(msg) => msg,
            Err(e) => {
                tracing::warn!("undecodable client message: {e}");
                continue;
            }
        };
        let WireMessage::Control(msg) = msg;
        tracing::trace!(
            user = %username.0,
            msg = msg.variant_name(),
            bytes = payload.len(),
            via_datagram,
            "recv"
        );
        match msg {
            ServerControl::Goodbye => return AuthedEnd::Goodbye,
            ServerControl::TimeSyncRequest { client_send } => {
                let server_recv = clock();
                let response = ServerControl::TimeSyncResponse {
                    client_send,
                    server_recv,
                    server_send: clock(),
                };
                // Answer on the channel the probe used, so stream
                // retransmissions never pollute datagram RTTs.
                let Ok(frame) = wire::encode(&WireMessage::Control(response)) else {
                    continue;
                };
                let sent = via_datagram && conn.send_datagram(&frame).await.is_ok();
                if !sent && !conn.send(frame.into()) {
                    return AuthedEnd::Lost("send failed".into());
                }
            }
            ServerControl::StateOp { epoch, op } => {
                shared.observe(op.lww_timestamp());
                // A now-playing write may end the outgoing file's
                // viewing; its saved position needs the peers as they
                // were. Only fetched for that op (positions are 10Hz).
                let peers = matches!(op, CrdtOp::NowPlaying(_))
                    .then(|| lock(&shared.registry).peer_infos());
                let mut saved = None;
                let applied = {
                    let mut state = lock(&shared.state);
                    if epoch != Epoch(shared.epoch.load(Ordering::SeqCst)) {
                        // Op from across a compaction boundary: applying
                        // it would pollute the rebuilt state's dot
                        // sequences. The client adopts the new snapshot
                        // and pushes a merge if it had anything to say.
                        tracing::warn!("dropping stale-epoch op from {username:?}");
                        false
                    } else {
                        // Apply and decide whether to re-fan-out. Every
                        // eager op arrives twice (reliable + datagram); only
                        // the copy that actually advances state is
                        // rebroadcast, so we don't broadcast each op twice.
                        // The datagram path also drops out-of-sequence map
                        // ops (its reliable copy fills the gap).
                        let before = dessplay_core::resolve_value(&state.now_playing)
                            .flatten()
                            .map(|np| np.file);
                        let applied = state.apply_for_broadcast(op.clone(), via_datagram);
                        if applied
                            && let (Some(peers), Some(before)) = (&peers, before)
                            && dessplay_core::resolve_value(&state.now_playing)
                                .flatten()
                                .map(|np| np.file)
                                != Some(before)
                        {
                            saved = shared
                                .saved_position_op(&mut state, peers, before)
                                .map(|op| (Epoch(shared.epoch.load(Ordering::SeqCst)), op));
                        }
                        applied
                    }
                };
                if !applied {
                    continue;
                }
                shared.dirty.store(true, Ordering::SeqCst);
                // `applied` already means "this copy changed now-playing":
                // both transports route through change-detecting applies, so
                // whichever copy effected the change (and only that one)
                // reaches here, taking seek authority exactly once.
                let now_playing_changed = matches!(op, CrdtOp::NowPlaying(_));
                // Mirror the inbound transport: a 100ms datagram position
                // is relayed datagram-only, never re-fanned-out reliably.
                let transport = relay_transport(&op, via_datagram);
                shared
                    .broadcast_op(
                        ServerControl::StateOp { epoch, op },
                        Some(conn_id),
                        transport,
                    )
                    .await;
                // File change: the server takes seek authority so the
                // transition has one position source (everyone resets
                // to 0; a real user seek will take it right back).
                if now_playing_changed {
                    if let Some((epoch, op)) = saved {
                        shared.broadcast_server_op(epoch, op).await;
                    }
                    shared
                        .server_write(|state, actor, ts| {
                            state.set_seek_authority(actor, ts, SeekAuthority::Server)
                        })
                        .await;
                }
                shared.reconcile_grace_windows().await;
                shared.pin_rejoin_anchor().await;
            }
            ServerControl::EofReached { file } => {
                handle_eof(shared, username, role, file).await;
            }
            ServerControl::MarkWatched { file, watched } => {
                handle_mark_watched(shared, file, watched).await;
            }
            ServerControl::AniDbSearch { query } => {
                // A LIKE scan over the whole titles table (~1M rows,
                // tens of ms). Searches are manual and rare; fine to
                // answer inline.
                let results = {
                    let storage = lock(&shared.storage);
                    storage.as_ref().map_or_else(Vec::new, |storage| {
                        storage
                            .search_titles(&query, 20)
                            .map_err(|e| tracing::error!("title search failed: {e}"))
                            .unwrap_or_default()
                            .into_iter()
                            .map(|hit| AniDbSearchHit {
                                series: hit.series,
                                title: hit.title,
                                matched: hit.matched,
                            })
                            .collect()
                    })
                };
                tracing::debug!(user = %username.0, %query, hits = results.len(), "anidb search");
                send_to(conn, &ServerControl::AniDbSearchResults { query, results });
            }
            ServerControl::SetAnthropicToken { token } => {
                // Client-provisioned curator credential (design.md, The
                // List): stored in the kv table, read by the worker per
                // pass — so it takes effect, rotates, or vanishes
                // without a restart. Presence is logged; the value
                // never is.
                let stored = {
                    let storage = lock(&shared.storage);
                    storage.as_ref().map(|storage| match &token {
                        Some(token) => storage.kv_set(crate::storage::ANTHROPIC_TOKEN_KEY, token),
                        None => storage.kv_delete(crate::storage::ANTHROPIC_TOKEN_KEY),
                    })
                };
                match stored {
                    Some(Ok(())) => tracing::info!(
                        user = %username.0,
                        present = token.is_some(),
                        "anthropic token updated"
                    ),
                    Some(Err(e)) => tracing::error!("storing anthropic token: {e}"),
                    None => tracing::warn!(
                        user = %username.0,
                        "anthropic token ignored: server is running storageless"
                    ),
                }
            }
            ServerControl::SyncStatus { epoch, state_hash } => {
                // The connect handshake's server half: answer with a
                // merge only when the client's replica is *identical*
                // (epoch AND view hash) — anything else gets a
                // snapshot. The hash gate is what makes a server DB
                // restore self-healing: a restored backup colliding
                // with the clients' epoch differs in hash, so the
                // clients adopt it instead of merging their stale
                // unions back in.
                if initial_sync_sent {
                    tracing::warn!(user = %username.0, "duplicate SyncStatus; ignoring");
                    continue;
                }
                initial_sync_sent = true;
                let snapshot = shared.snapshot();
                let identical = epoch == snapshot.epoch && state_hash == snapshot.state.view_hash();
                let initial = if identical {
                    ServerControl::StateMerge(snapshot)
                } else {
                    ServerControl::StateSnapshot(snapshot)
                };
                tracing::debug!(
                    user = %username.0,
                    client_epoch = epoch.0,
                    hash_match = identical,
                    decision = initial.variant_name(),
                    "initial sync"
                );
                send_to(conn, &initial);
            }
            ServerControl::RequestMerge => {
                // Curative by design: the requester's view hash
                // mismatched twice, so its replica holds (or lacks)
                // something the server's does not. A snapshot removes
                // client-local garbage; a merge would union it back in
                // and re-spread it.
                tracing::warn!("client requested a divergence heal; sending a snapshot");
                send_to(conn, &ServerControl::StateSnapshot(shared.snapshot()));
            }
            ServerControl::StateMerge(client_state) => {
                // The reconnect handshake's upward half: the client
                // pushes its full state so ops that died with its old
                // connection still land. If it taught us anything,
                // everyone gets a merge broadcast.
                let peers = lock(&shared.registry).peer_infos();
                let (now_playing_changed, saved) = {
                    let mut state = lock(&shared.state);
                    let server_epoch = Epoch(shared.epoch.load(Ordering::SeqCst));
                    if client_state.epoch != server_epoch {
                        tracing::warn!(
                            "ignoring client merge with stale epoch {:?}",
                            client_state.epoch
                        );
                        continue;
                    }
                    let before = dessplay_core::resolve_value(&state.now_playing)
                        .flatten()
                        .map(|np| np.file);
                    state.merge(client_state.state);
                    shared.observe(Some(state.max_lww_timestamp()));
                    let changed = before
                        != dessplay_core::resolve_value(&state.now_playing)
                            .flatten()
                            .map(|np| np.file);
                    // The merge may carry the client's positions too; they
                    // are the freshest we have for the outgoing file.
                    let saved = before
                        .filter(|_| changed)
                        .and_then(|file| shared.saved_position_op(&mut state, &peers, file));
                    (changed, saved.map(|op| (server_epoch, op)))
                };
                shared.dirty.store(true, Ordering::SeqCst);
                tracing::debug!(user = %username.0, "client merge applied; rebroadcasting");
                // Always rebroadcast: cheap (reconnects are rare), and
                // any change-detection that ignores playback positions
                // (as view_hash must) would fail to propagate a
                // recovered position.
                let merge = ServerControl::StateMerge(shared.snapshot());
                shared.broadcast_control(&merge, None);
                if now_playing_changed {
                    if let Some((epoch, op)) = saved {
                        shared.broadcast_server_op(epoch, op).await;
                    }
                    shared
                        .server_write(|state, actor, ts| {
                            state.set_seek_authority(actor, ts, SeekAuthority::Server)
                        })
                        .await;
                }
                shared.reconcile_grace_windows().await;
                shared.pin_rejoin_anchor().await;
            }
            ServerControl::FactoryTraceBatch {
                session_id,
                seq,
                first_wall_ms,
                last_wall_ms,
                payload,
            } => {
                // Reliable control stream only, rate-limited per connection,
                // bounded in RAM, never broadcast and never touches CRDT/SQLite.
                if via_datagram {
                    tracing::debug!(user = %username.0, "dropping datagram FactoryTraceBatch");
                    continue;
                }
                if !trace_limiter.allow(clock()) {
                    tracing::debug!(user = %username.0, seq, "rate-limiting FactoryTraceBatch");
                    continue;
                }
                let accepted = lock(&shared.trace_store).push(
                    username,
                    crate::trace::TraceChunk {
                        session_id,
                        seq,
                        first_wall_ms,
                        last_wall_ms,
                        payload,
                    },
                );
                if !accepted {
                    tracing::debug!(user = %username.0, seq, "dropping oversized FactoryTraceBatch");
                }
            }
            other => {
                tracing::debug!("ignoring unexpected client message: {other:?}");
            }
        }
    }
}

/// Pre-session one-shot handler for [`ServerControl::FetchFactoryTrace`]:
/// verifies protocol version + room password (without ever touching
/// `registry.peers`, superseding any live user, broadcasting `PeerList`, or
/// sending a CRDT snapshot), streams matching trace chunks, and closes cleanly.
#[allow(clippy::too_many_arguments)]
async fn serve_fetch_factory_trace<T: Transport>(
    conn: &T,
    remote: SocketAddr,
    config: &ServerConfig,
    shared: &Shared<T>,
    password: String,
    protocol_version: u32,
    target: UserId,
    since_wall_ms: Option<u64>,
) {
    if protocol_version != PROTOCOL_VERSION {
        tracing::warn!(
            %remote,
            client_version = protocol_version,
            server_version = PROTOCOL_VERSION,
            "fetch-trace refused: protocol version mismatch"
        );
        reject_and_close(
            conn,
            &ServerControl::ProtocolMismatch {
                server_version: PROTOCOL_VERSION,
            },
            "protocol version mismatch",
        )
        .await;
        return;
    }
    let verdict =
        lock(&shared.auth_limiter).judge(remote.ip(), tokio::time::Instant::now(), || {
            password == config.password
        });
    match verdict {
        Verdict::Accept => {}
        Verdict::Reject => {
            tracing::warn!(%remote, "fetch-trace auth failed: bad password");
            reject_and_close(conn, &ServerControl::AuthFailed, "bad password").await;
            return;
        }
        Verdict::Throttled => {
            tracing::warn!(%remote, "fetch-trace refused: too many failed attempts");
            reject_and_close(conn, &ServerControl::AuthFailed, "too many failed attempts").await;
            return;
        }
    }
    conn.admit();
    let chunks = lock(&shared.trace_store).query(&target, since_wall_ms.unwrap_or(0));
    let total_chunks = u32::try_from(chunks.len()).unwrap_or(u32::MAX);
    tracing::info!(
        %remote,
        target = %target.0,
        chunks = total_chunks,
        "serving pre-session factory trace dump"
    );
    for chunk in chunks {
        send_control(
            conn,
            &ServerControl::FactoryTraceDumpChunk {
                session_id: chunk.session_id,
                seq: chunk.seq,
                first_wall_ms: chunk.first_wall_ms,
                last_wall_ms: chunk.last_wall_ms,
                payload: chunk.payload,
            },
        )
        .await;
    }
    reject_and_close(
        conn,
        &ServerControl::FactoryTraceDumpEnd {
            target,
            total_chunks,
        },
        "trace dump complete",
    )
    .await;
}

/// The EOF -> next-file transition (docs/design.md, Playback Rules).
/// The first report matching now-playing from a present, watching,
/// interactive user wins; later duplicates no longer match now-playing
/// and fall through, making the transition idempotent.
async fn handle_eof<T: Transport>(
    shared: &Shared<T>,
    reporter: &UserId,
    role: Role,
    file: Ed2kHash,
) {
    if role != Role::Interactive {
        return; // seeders don't watch
    }
    let peers = lock(&shared.registry).peer_infos();
    let ops = {
        let mut state = lock(&shared.state);
        let view = state.view();
        if view.now_playing != Some(file) {
            return; // duplicate or stale report
        }
        match derive::user_state(&view, reporter) {
            // Only a present *watching* reporter advances the group —
            // committed (Ready) or opportunistic (Maybe), per
            // docs/design.md, Playback Rules / EOF. A manually-Paused
            // reporter is not actively watching, and NotWatching/Away never
            // gate, so none of them advance now-playing.
            DerivedUserState::Ready | DerivedUserState::Maybe => {}
            DerivedUserState::Paused
            | DerivedUserState::NotWatching
            | DerivedUserState::Away { .. } => return,
        }
        let mut index_cache = lock(&shared.catalog_index);
        let index = index_cache.get(&view);

        // Identify the owning playlist entry: prefer `now_playing_entry`
        // (verified still live), else fall back to the entry whose standalone
        // hash or resolved head / pinned file matches `file`.
        let owner_entry = view
            .now_playing_entry
            .filter(|id| view.playlist.iter().any(|e| e.id == *id))
            .or_else(|| {
                view.playlist.iter().find_map(|e| match e.id {
                    PlaylistEntryId::File(h) if h == file => Some(e.id),
                    PlaylistEntryId::Series(sid) => {
                        let matches_head = series_order::resolve_series_entry(&view, index, sid)
                            .first()
                            .is_some_and(|r| r.hash == file);
                        let matches_pinned =
                            view.series_cursor_of(sid).and_then(|c| c.selected_file) == Some(file);
                        (matches_head || matches_pinned).then_some(e.id)
                    }
                    _ => None,
                })
            });

        let epoch = Epoch(shared.epoch.load(Ordering::SeqCst));
        // Pre-advance derivations (computed on pre-advance `view` while the
        // finished file's duration and filename are still present).
        let saved = shared.saved_position_op(&mut state, &peers, file);
        let advances = list_advances(&view, file);

        let mut cursor_update: Option<(SeriesPlaylistId, SeriesCursor)> = None;
        let mut count_update: Option<(SeriesPlaylistId, u16)> = None;
        let next_now_playing: Option<NowPlaying> = match owner_entry {
            // Case 4: orphan (owning entry removed via `d` before EOF).
            None => None,
            // Case 1: standalone File entry finishes.
            Some(entry_id @ PlaylistEntryId::File(_)) => {
                series_order::next_playable_after(&view, index, entry_id)
            }
            // Cases 2 & 3: Series entry finishes.
            Some(entry_id @ PlaylistEntryId::Series(sid)) => {
                let count = view.series_count_of(sid);
                let next_cursor = view.series_cursor_of(sid).map(|c| {
                    // Ensure the finished file's filename anchors variant matching
                    // even when `selected_file` wasn't pinned explicitly.
                    let mut effective = c.clone();
                    if effective.selected_file.is_none() {
                        effective.selected_file = Some(file);
                    }
                    series_order::advance_series_cursor(&view, index, &effective)
                });
                if let Some(ref nc) = next_cursor {
                    cursor_update = Some((sid, nc.clone()));
                }
                if count >= 2 {
                    // Case 2: tick N down (N >= 2 -> N - 1).
                    count_update = Some((sid, count - 1));
                    // Case 2a: next ep resolved to a distinct file -> stay on series.
                    // Case 2b: next ep missing/unreleased (or degenerate same hash) ->
                    // park cursor and advance now-playing off `file` so duplicate
                    // peer EOF reports cannot double-advance.
                    match next_cursor.as_ref().and_then(|c| c.selected_file) {
                        Some(next_hash) if next_hash != file => {
                            Some(NowPlaying::series(sid, next_hash))
                        }
                        _ => series_order::next_playable_after(&view, index, entry_id),
                    }
                } else {
                    // Case 3: N == 1 stays 1, N == 0 stays 0 -> move to next playable entry.
                    series_order::next_playable_after(&view, index, entry_id)
                }
            }
        };

        // Mandatory broadcast order: watched, cursor, count, saved_position,
        // Paused, Server seek authority BEFORE now_playing so clients see the
        // prior watched flip (for "Up next:" narration), updated resolved_files,
        // and Paused intent atomically with the now_playing transition.
        let mut ops = vec![state.set_watched(ActorId::SERVER, shared.stamp(), file, true)];
        if let Some((sid, nc)) = cursor_update {
            ops.push(state.set_series_cursor(ActorId::SERVER, shared.stamp(), sid, nc));
        }
        if let Some((sid, new_count)) = count_update {
            ops.push(state.set_series_count(ActorId::SERVER, shared.stamp(), sid, new_count));
        }
        ops.extend(saved);
        // The next episode loads paused; anyone presses play.
        ops.push(state.set_playback_intent(
            ActorId::SERVER,
            shared.stamp(),
            PlaybackIntent::Paused,
        ));
        ops.push(state.set_seek_authority(ActorId::SERVER, shared.stamp(), SeekAuthority::Server));
        ops.push(state.set_now_playing(ActorId::SERVER, shared.stamp(), next_now_playing));
        // The List: auto-advance next_ep for linked entries whose
        // numeric next_ep matches the episode that just finished
        // (docs/design.md, The List). `available` resets — the new
        // next episode is presumably not out yet.
        for (id, new_state) in advances {
            tracing::info!(next_ep = ?new_state.next_ep, "advancing List entry");
            ops.push(state.set_next_ep(ActorId::SERVER, shared.stamp(), id, new_state));
        }
        ops.into_iter()
            .map(|op| ServerControl::StateOp { epoch, op })
            .collect::<Vec<_>>()
    };
    shared.dirty.store(true, Ordering::SeqCst);
    tracing::info!("EOF on {file:?} reported by {reporter:?}; advancing");
    for op in ops {
        shared.broadcast_op(op, None, RelayTransport::Eager).await;
    }
    // The next episode loads paused, which ends any outage grace (design.md,
    // Presence): a dropped committed user gates the new file normally.
    shared.reconcile_grace_windows().await;
}

/// Manual mark-watched from the episode browser (docs/design.md #10):
/// unlike `handle_eof` this is not scoped to now-playing and touches no
/// playback register -- just the watched flag, plus (when setting `true`)
/// the same List `next_ep` auto-advance the EOF path gets. A request that
/// would not change the flag is a no-op, making repeats idempotent.
async fn handle_mark_watched<T: Transport>(shared: &Shared<T>, file: Ed2kHash, watched: bool) {
    let ops = {
        let mut state = lock(&shared.state);
        let view = state.view();
        if view.watched.get(&file) == Some(&watched) {
            return; // already at the requested value
        }
        let epoch = Epoch(shared.epoch.load(Ordering::SeqCst));
        let mut ops = vec![state.set_watched(ActorId::SERVER, shared.stamp(), file, watched)];
        if watched {
            for (id, new_state) in list_advances(&view, file) {
                tracing::info!(next_ep = ?new_state.next_ep, "advancing List entry");
                ops.push(state.set_next_ep(ActorId::SERVER, shared.stamp(), id, new_state));
            }
        }
        ops.into_iter()
            .map(|op| ServerControl::StateOp { epoch, op })
            .collect::<Vec<_>>()
    };
    shared.dirty.store(true, Ordering::SeqCst);
    tracing::info!(watched, "manual mark-watched on {file:?}");
    for op in ops {
        shared.broadcast_op(op, None, RelayTransport::Eager).await;
    }
}

/// List entries to auto-advance when `file` finishes: the entry claiming
/// `file` (design.md, Series Identity -- linked or not), with a numeric
/// `next_ep` equal to the file's numeric episode number. Returns the new
/// progress states (at most one; `resolve_series_entry_for_file` resolves
/// to a single entry).
fn list_advances(
    view: &StateView,
    file: Ed2kHash,
) -> Vec<(dessplay_core::types::ListEntryId, NextEpState)> {
    let Some(id) = dessplay_core::series_identity::resolve_series_entry_for_file(view, file) else {
        return Vec::new();
    };
    // The episode that just finished. A *linked* entry bumps only from
    // AniDB's own episode number -- the authoritative source; a
    // non-numeric one (a special, "S1") means no advance, never a guess.
    // Only an *unlinked* entry falls back to parsing the file's own name
    // (design.md, Advancing next_ep -- no ambiguity there either: it's a
    // fact about a file already confirmed watched, and the filename is
    // all an unlinked series has).
    let linked = view
        .list_entries
        .get(&id)
        .is_some_and(|entry| entry.anidb_series_id.is_some());
    let episode = view
        .anidb_metadata
        .get(&file)
        .and_then(|m| m.as_ref())
        .and_then(|m| m.episode_number.as_deref())
        .and_then(|ep| ep.trim().parse::<u32>().ok())
        .or_else(|| {
            if linked {
                return None;
            }
            let filename = view.filename_of(file)?;
            dessplay_core::episode_parse::parse_episode_number(filename)?
                .parse::<u32>()
                .ok()
        });
    let Some(episode) = episode else {
        return Vec::new(); // no AniDB episode number, and no parseable one either
    };
    let Some(progress) = view.list_next_ep.get(&id) else {
        return Vec::new();
    };
    let Some(next) = progress
        .next_ep
        .as_deref()
        .and_then(|s| s.trim().parse::<u32>().ok())
    else {
        return Vec::new(); // free-text next_ep ("movie 5?"): manual bump only
    };
    if next != episode {
        return Vec::new();
    }
    vec![(
        id,
        NextEpState {
            next_ep: Some((episode + 1).to_string()),
            available: false,
        },
    )]
}

/// Compact the state and broadcast the fresh snapshot to every live
/// connection.
async fn run_compaction<T: Transport>(shared: &Shared<T>, chat_keep: usize) {
    let started = std::time::Instant::now();
    let snapshot = compact_state(shared, chat_keep);
    tracing::info!(
        epoch = snapshot.epoch.0,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "compacted state"
    );
    shared.broadcast_control(&ServerControl::StateSnapshot(snapshot), None);
    shared.flush();
}

/// Rebuild the state from its resolved view under the server actor and
/// bump the epoch (docs/sync-state.md, Compaction). The rebuild itself
/// is the pure, property-tested [`dessplay_core::compact::rebuild`];
/// this wrapper supplies the server's Lamport stamps, swaps the state
/// in atomically with the epoch bump, and archives the chat.
fn compact_state<T: Transport>(shared: &Shared<T>, chat_keep: usize) -> StateSnapshot {
    let view = {
        let mut guard = lock(&shared.state);
        let view = guard.view();
        let fresh =
            dessplay_core::compact::rebuild(&view, ActorId::SERVER, chat_keep, || shared.stamp());
        // Replace state and bump the epoch while holding the lock, so
        // concurrent snapshot() calls never see a torn pair.
        *guard = fresh;
        shared.epoch.fetch_add(1, Ordering::SeqCst);
        view
    };
    tracing::debug!(
        playlist_entries = view.playlist.len(),
        chat_before = view.chat.len(),
        chat_after = view.chat.len().min(chat_keep),
        "compaction rebuilt the state"
    );

    // Archive the full pre-compaction chat (idempotent: the table is
    // unique on (timestamp, sender, text)).
    if let Some(storage) = &mut *lock(&shared.storage)
        && let Err(e) = storage.archive_chat(&view.chat)
    {
        tracing::error!("chat archive failed (continuing with trim): {e}");
    }
    shared.dirty.store(true, Ordering::SeqCst);
    shared.snapshot()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use dessplay_core::test_support::{ClusterEvent, ScriptOp, run_cluster};

    use super::*;

    /// A small snapshot with one playlist entry, for the load tests.
    fn sample_snapshot(epoch: u64) -> StateSnapshot {
        let cluster = run_cluster(&[ClusterEvent::ServerOp {
            ts: 1,
            op: ScriptOp::AddPlaylist {
                file: 1,
                after: None,
            },
        }]);
        StateSnapshot {
            epoch: Epoch(epoch),
            state: cluster.server,
        }
    }

    /// No storage at all (e.g. an ephemeral server) is a genuine first
    /// run: fresh epoch-1 state.
    #[test]
    fn initial_snapshot_without_storage_is_fresh_epoch_1() {
        let snapshot = initial_snapshot(None).expect("no storage must be a fresh start");
        assert_eq!(snapshot.epoch, Epoch(1));
        assert_eq!(snapshot.state, CrdtState::new());
    }

    /// Storage with no stored row is also a genuine first run.
    #[test]
    fn initial_snapshot_with_empty_storage_is_fresh_epoch_1() {
        let storage = ServerStorage::open_in_memory().unwrap();
        let snapshot = initial_snapshot(Some(&storage)).expect("empty storage must be fresh");
        assert_eq!(snapshot.epoch, Epoch(1));
        assert_eq!(snapshot.state, CrdtState::new());
    }

    /// A valid stored blob loads as-is (epoch and state preserved).
    #[test]
    fn initial_snapshot_loads_a_valid_stored_blob() {
        let storage = ServerStorage::open_in_memory().unwrap();
        let snapshot = sample_snapshot(9);
        storage.save_state(&snapshot, 1000).unwrap();
        let loaded = initial_snapshot(Some(&storage)).expect("valid blob must load");
        assert_eq!(loaded, snapshot);
    }

    /// Regression (2026-06-27): a corrupt/undecodable stored blob must
    /// **abort startup**, not be silently treated as "first run" — which
    /// would discard the authoritative playlist/List/metadata/... and
    /// reset the epoch to 1. The server cannot re-sync this from anyone.
    #[test]
    fn initial_snapshot_aborts_on_a_corrupt_blob() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rendezvous.db");

        // Persist a real snapshot, then overwrite its blob with bytes that
        // decode as neither the current layout nor the CrdtStateV1 prefix.
        {
            let storage = ServerStorage::open(&path).unwrap();
            storage.save_state(&sample_snapshot(5), 1000).unwrap();
        }
        {
            let raw = rusqlite::Connection::open(&path).unwrap();
            raw.execute(
                "UPDATE crdt_state SET state = ?1 WHERE room = 'default'",
                rusqlite::params![vec![0xFF_u8; 64]],
            )
            .unwrap();
        }

        let storage = ServerStorage::open(&path).unwrap();
        // Sanity: the storage layer itself reports the decode failure.
        assert!(
            storage.load_state().is_err(),
            "load_state must surface the corrupt blob as an error"
        );

        // The startup resolver must propagate it, not swallow it.
        assert!(
            initial_snapshot(Some(&storage)).is_err(),
            "a corrupt snapshot must abort startup, not silently reset to epoch 1"
        );
    }

    /// One-time startup collapse: legacy AniDB-linked playlist files
    /// collapse into `Series` entries once, bump the epoch, persist, and set
    /// `playlist_series_migrated_v1 = "1"`. A second startup does NOT
    /// re-collapse standalone files added afterwards.
    #[test]
    fn startup_migration_collapses_legacy_files_once_and_bumps_epoch() {
        use dessplay_core::playlist::NewPlaylistEntry;
        use dessplay_core::types::{EpisodeKey, MetadataSource, PlaylistEntryKind};

        let storage = ServerStorage::open_in_memory().unwrap();
        let clock: Clock = Arc::new(|| 1_700_000_000_000);
        let h = |i: u8| Ed2kHash([i; 16]);
        let mut state = CrdtState::new();
        let series = AniDbSeriesId(42);
        for (i, ep) in [(1u8, "1"), (2u8, "2"), (3u8, "3")] {
            state.push_playlist_entry(
                ActorId::SERVER,
                SharedTimestamp(i as u64),
                NewPlaylistEntry {
                    hash: h(i),
                    added_by: UserId::new("kim"),
                    filename: format!("[Sub] Show - 0{i}.mkv"),
                    size_bytes: 1_000 * i as u64,
                    duration_millis: None,
                },
            );
            state.set_anidb_metadata(
                ActorId::SERVER,
                SharedTimestamp(10 + i as u64),
                h(i),
                Some(AniDbMetadata {
                    source: MetadataSource::AniDb,
                    series_name: "Show".into(),
                    series_id: Some(series),
                    episode_number: Some(ep.into()),
                }),
            );
        }
        // Unlinked file must remain a standalone File entry.
        state.push_playlist_entry(
            ActorId::SERVER,
            SharedTimestamp(4),
            NewPlaylistEntry {
                hash: h(9),
                added_by: UserId::new("kim"),
                filename: "random_clip.mkv".into(),
                size_bytes: 500,
                duration_millis: None,
            },
        );
        state.set_watched(ActorId::SERVER, SharedTimestamp(20), h(1), true);
        state.set_now_playing(
            ActorId::SERVER,
            SharedTimestamp(21),
            Some(NowPlaying::file(h(2))),
        );
        storage
            .save_state(
                &StateSnapshot {
                    epoch: Epoch(5),
                    state,
                },
                1000,
            )
            .unwrap();

        let mut loaded = initial_snapshot(Some(&storage)).unwrap();
        maybe_migrate_playlist_series(&mut loaded, Some(&storage), &clock).unwrap();

        assert_eq!(loaded.epoch, Epoch(6), "collapse must bump epoch");
        assert_eq!(
            storage
                .kv_get(crate::storage::PLAYLIST_SERIES_MIGRATED_KEY)
                .unwrap()
                .as_deref(),
            Some("1")
        );
        let view = loaded.state.view();
        assert_eq!(
            view.playlist.len(),
            2,
            "3 linked eps -> 1 series + 1 unlinked file"
        );
        let series_id = view.playlist[0].series_id().expect("first entry is series");
        assert!(matches!(
            view.playlist[1].state.kind,
            PlaylistEntryKind::File { .. }
        ));
        assert_eq!(
            view.watched.get(&h(1)),
            Some(&true),
            "watched flag survives"
        );
        assert_eq!(view.now_playing, Some(h(2)));
        assert_eq!(
            view.now_playing_entry,
            Some(PlaylistEntryId::Series(series_id))
        );
        assert_eq!(view.series_count_of(series_id), 2, "2 unwatched eps queued");
        assert_eq!(
            view.series_cursor_of(series_id).and_then(|c| c.episode),
            Some(EpisodeKey::regular(2))
        );

        // Second restart after adding a new standalone AniDB-linked file:
        // must NOT auto-convert or bump the epoch again.
        let mut persisted = initial_snapshot(Some(&storage)).unwrap();
        assert_eq!(persisted.epoch, Epoch(6));
        persisted.state.push_playlist_entry(
            ActorId::SERVER,
            SharedTimestamp(persisted.state.max_lww_timestamp().0 + 1),
            NewPlaylistEntry {
                hash: h(7),
                added_by: UserId::new("kim"),
                filename: "[Sub] Other - 01.mkv".into(),
                size_bytes: 777,
                duration_millis: None,
            },
        );
        persisted.state.set_anidb_metadata(
            ActorId::SERVER,
            SharedTimestamp(persisted.state.max_lww_timestamp().0 + 1),
            h(7),
            Some(AniDbMetadata {
                source: MetadataSource::AniDb,
                series_name: "Other".into(),
                series_id: Some(AniDbSeriesId(99)),
                episode_number: Some("1".into()),
            }),
        );
        storage.save_state(&persisted, 2000).unwrap();

        let mut second = initial_snapshot(Some(&storage)).unwrap();
        maybe_migrate_playlist_series(&mut second, Some(&storage), &clock).unwrap();
        assert_eq!(second.epoch, Epoch(6), "flag gates second run");
        assert!(
            second
                .state
                .view()
                .playlist
                .iter()
                .any(|e| e.id == PlaylistEntryId::File(h(7))),
            "newly added standalone File must not be auto-collapsed"
        );
    }

    /// End-to-end v15 → v16 server startup upgrade: load the frozen v15
    /// fixture blob from SQLite (triggering `decode_snapshot_flagged` +
    /// pre-migration backup + epoch bump), run `maybe_migrate_playlist_series`,
    /// and verify the persisted v16 state reloads cleanly and idempotently.
    #[test]
    fn startup_upgrades_frozen_v15_snapshot_and_runs_series_collapse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rendezvous.db");
        let v15_blob = include_bytes!("../../dessplay-core/tests/fixtures/snapshot-v15.bin");

        // Seed the database with a real v15 snapshot row at epoch 4.
        {
            let _storage = ServerStorage::open(&path).unwrap();
            let raw = rusqlite::Connection::open(&path).unwrap();
            raw.execute(
                "INSERT INTO crdt_state (room, epoch, state, saved_at)
                 VALUES ('default', 4, ?1, 1000)",
                rusqlite::params![v15_blob.as_slice()],
            )
            .unwrap();
        }

        let storage = ServerStorage::open(&path).unwrap();
        let clock: Clock = Arc::new(|| 1_700_000_000_000);
        let mut loaded = initial_snapshot(Some(&storage)).unwrap();
        assert_eq!(loaded.epoch, Epoch(5), "v15 decode must bump epoch 4 -> 5");
        maybe_migrate_playlist_series(&mut loaded, Some(&storage), &clock).unwrap();
        assert_eq!(
            storage
                .kv_get(crate::storage::PLAYLIST_SERIES_MIGRATED_KEY)
                .unwrap()
                .as_deref(),
            Some("1")
        );
        // The v15 fixture carries an AniDB-linked playlist entry, so
        // collapse turns it into a Series entry and bumps the epoch once more.
        let view = loaded.state.view();
        assert!(
            view.playlist.iter().any(|e| e.series_id().is_some()),
            "v15 linked playlist entry must collapse into a Series entry: {:?}",
            view.playlist
        );
        assert!(loaded.epoch.0 >= 6);

        // Reloading afterwards is a clean no-op with the same epoch and view.
        let mut reloaded = initial_snapshot(Some(&storage)).unwrap();
        let epoch_before = reloaded.epoch;
        maybe_migrate_playlist_series(&mut reloaded, Some(&storage), &clock).unwrap();
        assert_eq!(reloaded.epoch, epoch_before);
        assert_eq!(reloaded.state.view(), view);
    }
}
