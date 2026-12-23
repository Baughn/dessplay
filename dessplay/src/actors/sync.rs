//! The sync actor: owns the replicated CRDT state.
//!
//! Responsibilities (docs/sync-state.md):
//! - Apply local mutations, stamping them with **monotonic** shared-clock
//!   timestamps (`max(shared_now, last_issued + 1)` — pure LWW means an
//!   older-stamped write never wins, so a client's own sequential writes
//!   must have increasing stamps even if NTP slews the clock backward).
//! - Route ops outward: reliable + eager datagram for ordinary ops;
//!   datagram-only for playback positions, with a reliable tick at most
//!   once per second.
//! - Apply remote ops (FIFO-guarded when they arrived by datagram),
//!   merges (same epoch), and snapshots (epoch adoption).
//! - Buffer ops generated while disconnected (positions coalesced to
//!   the latest), replaying them on reconnect.
//! - Watch the server's periodic `StateHash`; two consecutive
//!   mismatches trigger a loud log and a `RequestMerge` self-heal;
//!   three consecutive failed heals escalate to the user
//!   ([`SyncEvent::DivergencePersisted`] → the `/resync` advisory).
//! - Flush snapshots to SQLite periodically and at shutdown.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dessplay_core::derive::OutageGrace;
use dessplay_core::net::{PeerInfo, ServerControl};
use dessplay_core::playlist::NewPlaylistEntry;
use dessplay_core::types::{
    ActorId, AniDbMetadata, AniDbSeriesId, Ed2kHash, Epoch, FileAvailability, FileCatalogEntry,
    FileHashInfo, ListEntryId, ManualState, MarqueeMessage, NextEpState, NowPlaying,
    PlaybackIntent, PlaybackPosition, PlaylistEntryId, SeekAuthority, SeriesCursor,
    SeriesListEntry, SeriesPlaylistId, SeriesRelations, SeriesWatchState, SharedTimestamp, UserId,
};
use dessplay_core::{ChatMessage, CrdtOp, CrdtState, StateSnapshot, StateView};
use tokio::sync::{mpsc, oneshot, watch};

use super::network::{Clock, NetworkCommand};
use crate::sync_storage::SyncStorage;

/// A state mutation requested by the UI or player layers. The sync
/// actor supplies identity (actor, user) and timestamps.
#[derive(Debug, Clone, PartialEq)]
pub enum Mutation {
    /// Add a standalone file after `anchor` (`None` = front). Also
    /// writes `FileDuration` if `new.duration_millis` is known.
    AddPlaylistAfter {
        /// Anchor entry, if any.
        anchor: Option<PlaylistEntryId>,
        /// The new entry.
        new: NewPlaylistEntry,
    },
    /// Append a standalone file at the end of the playlist. Also writes
    /// `FileDuration` if `new.duration_millis` is known.
    PushPlaylist {
        /// The new entry.
        new: NewPlaylistEntry,
    },
    /// Add a series entry after `anchor` (`None` = front), writing its
    /// cursor, count, and structural playlist row in FIFO order.
    AddSeriesAfter {
        /// Anchor entry, if any.
        anchor: Option<PlaylistEntryId>,
        /// Fresh series playlist entry id.
        id: SeriesPlaylistId,
        /// Initial season / episode / pinned file cursor.
        cursor: SeriesCursor,
        /// Number of consecutive episodes queued for tonight (`>= 0`).
        count: u16,
    },
    /// Move an entry (file or series) after `anchor` (`None` = front).
    MovePlaylistAfter {
        /// The entry to move.
        id: PlaylistEntryId,
        /// Anchor entry, if any.
        anchor: Option<PlaylistEntryId>,
    },
    /// Tombstone an entry (file or series).
    RemovePlaylist {
        /// The entry to remove.
        id: PlaylistEntryId,
    },
    /// Set a watched flag (server-side use).
    SetWatched {
        /// The file.
        hash: Ed2kHash,
        /// The flag.
        watched: bool,
    },
    /// Set now-playing (owning playlist entry + concrete file hash).
    SetNowPlaying {
        /// The now-playing pair, or `None` to clear.
        now_playing: Option<NowPlaying>,
    },
    /// Update a series entry's season / episode / variant cursor.
    SetSeriesCursor {
        /// The series playlist entry.
        id: SeriesPlaylistId,
        /// The new cursor.
        cursor: SeriesCursor,
    },
    /// Update a series entry's queued episode count `N` (`>= 0`).
    SetSeriesCount {
        /// The series playlist entry.
        id: SeriesPlaylistId,
        /// The new count.
        count: u16,
    },
    /// Take or assign seek authority.
    SetSeekAuthority {
        /// The new authority.
        authority: SeekAuthority,
    },
    /// Record an explicit user seek and grant that user authority.
    SetUserSeek {
        /// The now-playing file on which the seek occurred.
        file: Ed2kHash,
        /// Position when scrubbing began.
        from_millis: u64,
        /// Final position after debouncing.
        to_millis: u64,
    },
    /// Write the play/pause latch. The player layer pairs this with a
    /// manual-override write (pause sets both; play clears the override
    /// and writes `Playing`).
    SetPlaybackIntent {
        /// The new intent.
        intent: PlaybackIntent,
    },
    /// Set a per-user series preference.
    SetSeriesPreference {
        /// Whose preference (usually our own user, but `n` / `/skip <name>`
        /// can target another).
        user: UserId,
        /// The List entry (design.md, Series Identity -- not the AniDB
        /// series id; AniDB linking is enrichment only).
        entry: ListEntryId,
        /// Watching or not.
        pref: SeriesWatchState,
        /// Who wrote this, if not `user` themself (design.md #7/#13).
        /// `None` for every self-directed write and system auto-write.
        set_by: Option<UserId>,
    },
    /// Set a manual override (own user; `Away` may target others).
    SetManualOverride {
        /// Whose override.
        user: UserId,
        /// The override; `None` clears.
        state: Option<ManualState>,
    },
    /// Set our availability for a file.
    SetFileAvailability {
        /// The file.
        file: Ed2kHash,
        /// Our availability.
        availability: FileAvailability,
    },
    /// Write file metadata (server-side use).
    SetAniDbMetadata {
        /// The file.
        hash: Ed2kHash,
        /// The metadata.
        metadata: Option<AniDbMetadata>,
    },
    /// Write series relations (server-side use).
    SetSeriesRelations {
        /// The series.
        series: AniDbSeriesId,
        /// Its relations.
        relations: SeriesRelations,
    },
    /// Write a file's catalog identity (server-side use).
    SetFileCatalog {
        /// The file.
        hash: Ed2kHash,
        /// Its identity.
        entry: FileCatalogEntry,
    },
    /// Create or edit a List entry.
    PutListEntry {
        /// Entry id.
        id: ListEntryId,
        /// The entry.
        entry: SeriesListEntry,
    },
    /// Update a List entry's progress.
    SetNextEp {
        /// Entry id.
        id: ListEntryId,
        /// The progress fields.
        next_ep: NextEpState,
    },
    /// Ask the server for an AniDB lookup.
    RequestLookup {
        /// What to look up.
        info: FileHashInfo,
    },
    /// Send a chat message as our user.
    Chat {
        /// Message text.
        text: String,
    },
    /// A durable local report with its original timestamp, replayed idempotently.
    LocalReport {
        /// Stable report text, including its local expedition identity.
        text: String,
        /// The report's saved shared-clock timestamp.
        timestamp: SharedTimestamp,
    },
    /// Report our playback position.
    SetPlaybackPosition {
        /// Position within the file, milliseconds.
        position_millis: u64,
        /// The file the position was sampled against (tags the synced
        /// position so a stale sample from a previous file is ignored after
        /// a now-playing transition).
        file: Ed2kHash,
    },
    /// Backfill a file's duration (probed by the player when unknown).
    SetFileDuration {
        /// The file.
        hash: Ed2kHash,
        /// Probed duration, milliseconds.
        duration_millis: NonZeroU64,
    },
    /// Acknowledge a committed-but-absent user for a file: a per-file
    /// one-shot that lets the group play past them (see
    /// docs/design.md, Playback Rules).
    AcknowledgeAbsent {
        /// The now-playing file the acknowledgement is scoped to.
        file: Ed2kHash,
        /// The committed-absent user being acknowledged.
        user: UserId,
    },
    /// Write (or clear) the synced marquee line (design.md, AI
    /// Commentary — every client scrolls it on update).
    SetMarquee {
        /// The line to show; `None` clears the register.
        message: Option<MarqueeMessage>,
    },
    /// Publish this user's Houseguest v2 ("Isako's Workshop") Slipstream depot
    /// manifest into `CrdtState::factory_depot` (single-writer per `UserId`).
    SetFactoryDepot {
        /// Compact manifest with monotonic counters and optional specialty claim.
        manifest: dessplay_core::FactoryDepotManifest,
    },
}

impl Mutation {
    /// The variant's name, for logging.
    pub fn name(&self) -> &'static str {
        match self {
            Mutation::AddPlaylistAfter { .. } => "AddPlaylistAfter",
            Mutation::PushPlaylist { .. } => "PushPlaylist",
            Mutation::AddSeriesAfter { .. } => "AddSeriesAfter",
            Mutation::MovePlaylistAfter { .. } => "MovePlaylistAfter",
            Mutation::RemovePlaylist { .. } => "RemovePlaylist",
            Mutation::SetWatched { .. } => "SetWatched",
            Mutation::SetNowPlaying { .. } => "SetNowPlaying",
            Mutation::SetSeriesCursor { .. } => "SetSeriesCursor",
            Mutation::SetSeriesCount { .. } => "SetSeriesCount",
            Mutation::SetSeekAuthority { .. } => "SetSeekAuthority",
            Mutation::SetUserSeek { .. } => "SetUserSeek",
            Mutation::SetPlaybackIntent { .. } => "SetPlaybackIntent",
            Mutation::SetSeriesPreference { .. } => "SetSeriesPreference",
            Mutation::SetManualOverride { .. } => "SetManualOverride",
            Mutation::SetFileAvailability { .. } => "SetFileAvailability",
            Mutation::SetAniDbMetadata { .. } => "SetAniDbMetadata",
            Mutation::SetSeriesRelations { .. } => "SetSeriesRelations",
            Mutation::SetFileCatalog { .. } => "SetFileCatalog",
            Mutation::PutListEntry { .. } => "PutListEntry",
            Mutation::SetNextEp { .. } => "SetNextEp",
            Mutation::RequestLookup { .. } => "RequestLookup",
            Mutation::Chat { .. } => "Chat",
            Mutation::LocalReport { .. } => "LocalReport",
            Mutation::SetPlaybackPosition { .. } => "SetPlaybackPosition",
            Mutation::SetFileDuration { .. } => "SetFileDuration",
            Mutation::AcknowledgeAbsent { .. } => "AcknowledgeAbsent",
            Mutation::SetMarquee { .. } => "SetMarquee",
            Mutation::SetFactoryDepot { .. } => "SetFactoryDepot",
        }
    }
}

/// Commands into the sync actor.
#[derive(Debug)]
pub enum SyncCommand {
    /// Publish a local outbox report and acknowledge only after a disk flush.
    PublishLocalReport {
        /// Stable text to deduplicate on retry.
        text: String,
        /// Original shared-clock timestamp from the outbox.
        timestamp: SharedTimestamp,
        /// Whether the local replica durably contains this report.
        reply: oneshot::Sender<bool>,
    },
    /// A local mutation.
    Mutate(Box<Mutation>),
    /// A state-sync message from the server.
    Server {
        /// The message.
        msg: Box<ServerControl>,
        /// Arrived as a datagram (unordered path)?
        via_datagram: bool,
    },
    /// The connection authenticated (replay any offline buffer).
    Connected,
    /// The connection dropped (start buffering).
    Disconnected,
    /// New clock offset from time sync.
    ClockSync {
        /// Server-minus-local offset, milliseconds.
        offset_millis: i64,
    },
    /// Our own outage grace ran out while the link is still down: serve
    /// the view paused until the server's state is back (design.md,
    /// Presence: outage grace). Local only — nothing is written, so a
    /// play press the group makes after the server's own pause can never
    /// lose to a buffered offline pause. Cleared by the next full sync.
    OfflineHold,
    /// Fetch the current resolved view.
    GetView(oneshot::Sender<StateView>),
    /// Fetch the current epoch.
    GetEpoch(oneshot::Sender<Epoch>),
    // There is deliberately no in-place reset command. `/resync` is
    // clear-and-re-exec (run.rs): the process tears down, clears the
    // sync database with the `--reset-sync` routine, and exec's itself.
    // An in-place reset kept the session `ActorId` (post-reset dots
    // collided with the server's memory of them and replayed offline
    // edits were silently swallowed) and published a transiently-empty
    // replica that derived layers trusted (2026-08-21 review).
    /// Flush to storage and exit.
    Shutdown,
}

/// Events out of the sync actor (toward the UI layer).
#[derive(Debug)]
pub enum SyncEvent {
    /// The state changed; pull a fresh view if you care.
    StateChanged,
    /// The divergence alarm fired (a `RequestMerge` was sent).
    Diverged,
    /// [`HEAL_ATTEMPTS_ESCALATE`] consecutive heals failed to produce a
    /// matching hash: auto-healing isn't working, tell the user to
    /// `/resync`. Emitted once per escalation (the advisor's flag is
    /// sticky; the chat line must not repeat every hash period).
    DivergencePersisted,
    /// A matching `StateHash` arrived after at least one failed heal or
    /// an escalation: the divergence is over. Clears the advisor's
    /// sticky flag — `HealthLevel::Ok` deliberately does not, because a
    /// healthy link says nothing about replica equality.
    DivergenceHealed,
    /// A local write was refused because an outage grace window is open
    /// (design.md, Presence). Tell the user why nothing happened.
    GraceRefused {
        /// What kind of write was refused.
        refusal: GraceRefusal,
        /// The window in force.
        grace: OutageGrace,
    },
}

/// A local write refused because an outage grace window is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraceRefusal {
    /// A pause: playback intent Paused, or a manual Paused override.
    Pause,
    /// A seek (writing seek authority).
    Seek,
    /// Switching now-playing to a different file.
    FileChange,
}

/// Whether `mutation` must be refused while an outage grace window is
/// open (design.md, Presence: outage grace): anything that would pause
/// everyone, move everyone, or switch the file under someone
/// dead-reckoning through an outage. Re-selecting the current
/// now-playing file is not a change. Every local write passes through
/// here (the sync actor's write path), so no UI, IRC or player path can
/// bypass the lock.
pub fn grace_refusal(mutation: &Mutation, now_playing: Option<NowPlaying>) -> Option<GraceRefusal> {
    match mutation {
        Mutation::SetPlaybackIntent {
            intent: PlaybackIntent::Paused,
        }
        | Mutation::SetManualOverride {
            state: Some(ManualState::Paused),
            ..
        } => Some(GraceRefusal::Pause),
        Mutation::SetUserSeek { .. } | Mutation::SetSeekAuthority { .. } => {
            Some(GraceRefusal::Seek)
        }
        Mutation::SetNowPlaying { now_playing: next } if *next != now_playing => {
            Some(GraceRefusal::FileChange)
        }
        Mutation::SetSeriesCursor { id, .. }
            if now_playing.is_some_and(|np| np.entry == PlaylistEntryId::Series(*id)) =>
        {
            Some(GraceRefusal::FileChange)
        }
        _ => None,
    }
}

/// Static sync actor configuration.
pub struct SyncConfig {
    /// Our user.
    pub user: UserId,
    /// Our session-scoped actor.
    pub actor: ActorId,
    /// Local clock (unix millis).
    pub clock: Clock,
    /// Stored snapshot to start from, if any.
    pub initial: Option<StateSnapshot>,
    /// Persistence (the sync database); `None` runs stateless (tests).
    pub storage: Option<SyncStorage>,
    /// Snapshot flush cadence.
    pub flush_interval: Duration,
    /// Epoch cell shared with the network actor (drives reconnect auth).
    pub epoch: Arc<AtomicU64>,
    /// Publishes whether a state has been loaded from disk or adopted
    /// from the server this session (see [`SyncConfig::subscribe_adopted`]).
    adopted: watch::Sender<bool>,
    /// The client's peer list (the one gating derives from), for the
    /// outage grace write lock. `None` (tests) never locks.
    pub peers: Option<watch::Receiver<Vec<PeerInfo>>>,
}

impl SyncConfig {
    /// Defaults: 30s flush.
    pub fn new(user: UserId, actor: ActorId, clock: Clock, epoch: Arc<AtomicU64>) -> Self {
        Self {
            user,
            actor,
            clock,
            initial: None,
            storage: None,
            flush_interval: Duration::from_secs(30),
            epoch,
            adopted: watch::Sender::new(false),
            peers: None,
        }
    }

    /// Subscribe to the adoption flag: `false` until a state is loaded
    /// from disk at startup or adopted from the server (the connect
    /// handshake's merge/snapshot), then `true` for the rest of the
    /// session. A watch, not an event — consumers sample it (the
    /// eviction gate reads it per snapshot), so it must never compete
    /// with reliable events for channel capacity or be droppable.
    pub fn subscribe_adopted(&self) -> watch::Receiver<bool> {
        self.adopted.subscribe()
    }
}

/// At most one reliable playback-position send per second; the rest go
/// datagram-only.
const POSITION_RELIABLE_INTERVAL: Duration = Duration::from_secs(1);

/// Consecutive failed heals tolerated before escalating to the user.
/// Three, not two: an op sent between our `RequestMerge` and the
/// server's curative snapshot re-diverges the replica once through no
/// fault of the mechanism (~one hash period to re-converge), so the
/// second alarm can be that race rather than a real failure.
const HEAL_ATTEMPTS_ESCALATE: u32 = 3;

/// Connection lifecycle as the sync actor sees it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Link {
    /// No connection: buffer everything.
    Down,
    /// Authenticated, but the initial StateMerge/StateSnapshot hasn't
    /// landed yet. Keep buffering: ops sent now could be wiped locally
    /// by a bootstrap snapshot that predates them server-side.
    AwaitingSync,
    /// Fully synced: ops flow immediately.
    Synced,
}

struct SyncActor {
    state: CrdtState,
    user: UserId,
    actor: ActorId,
    clock: Clock,
    epoch_cell: Arc<AtomicU64>,
    /// Mutex only to make the actor `Sync` (rusqlite connections are
    /// not); accessed solely from this task, never across an await.
    storage: std::sync::Mutex<Option<SyncStorage>>,
    offset_millis: i64,
    last_issued: u64,
    link: Link,
    /// Ops generated while disconnected, replayed on reconnect.
    offline_buffer: Vec<CrdtOp>,
    /// Latest position op while disconnected (coalesced).
    offline_position: Option<CrdtOp>,
    last_reliable_position: Option<tokio::time::Instant>,
    hash_mismatches: u32,
    /// Consecutive divergence alarms without a matching hash between
    /// them — the escalation ladder (docs/sync-state.md).
    heal_attempts: u32,
    /// `DivergencePersisted` has been emitted and no matching hash has
    /// arrived since. Dies with the process on `/resync` (the reset is
    /// a re-exec), so the advisor's sticky flag restarts clean too.
    escalated: bool,
    dirty: bool,
    net: mpsc::Sender<NetworkCommand>,
    events: mpsc::Sender<SyncEvent>,
    /// Adoption flag published to the session layer (the eviction
    /// gate): flipped once when a state is loaded from disk or adopted
    /// from the server, never back. See [`SyncConfig::subscribe_adopted`].
    adopted: watch::Sender<bool>,
    /// See [`SyncConfig::peers`].
    peers: Option<watch::Receiver<Vec<PeerInfo>>>,
    /// See [`SyncCommand::OfflineHold`].
    offline_hold: bool,
    /// When the last [`SyncEvent::GraceRefused`] went out. One user action
    /// often makes several refused writes (Ctrl-R writes the override and
    /// the intent; a file select, the file and the intent): one notice.
    last_grace_refusal: Option<tokio::time::Instant>,
}

/// Refusals closer together than this are one user action.
const GRACE_REFUSAL_COALESCE: Duration = Duration::from_secs(1);

/// Run the sync actor until shutdown.
pub async fn run(
    mut config: SyncConfig,
    mut commands: mpsc::Receiver<SyncCommand>,
    net: mpsc::Sender<NetworkCommand>,
    events: mpsc::Sender<SyncEvent>,
) {
    let loaded_from_disk = config.initial.is_some();
    let (state, epoch) = match config.initial.take() {
        Some(snapshot) => (snapshot.state, snapshot.epoch),
        None => (CrdtState::new(), Epoch(0)),
    };
    config.epoch.store(epoch.0, Ordering::SeqCst);
    if loaded_from_disk {
        // A stored snapshot counts as adoption: the view it derives is
        // the group's last known truth, not a fresh replica's emptiness.
        let _ = config.adopted.send(true);
    }

    let storage = std::sync::Mutex::new(config.storage.take());
    // Lamport floor from stored state: a restart must not re-issue
    // stamps the previous incarnation already spent.
    let last_issued = state.max_lww_timestamp().0;
    let mut actor = SyncActor {
        state,
        user: config.user.clone(),
        actor: config.actor,
        clock: Arc::clone(&config.clock),
        epoch_cell: Arc::clone(&config.epoch),
        storage,
        offset_millis: 0,
        last_issued,
        link: Link::Down,
        offline_buffer: Vec::new(),
        offline_position: None,
        last_reliable_position: None,
        hash_mismatches: 0,
        heal_attempts: 0,
        escalated: false,
        dirty: false,
        net,
        events,
        adopted: config.adopted,
        peers: config.peers.take(),
        offline_hold: false,
        last_grace_refusal: None,
    };

    let mut flush = tokio::time::interval(config.flush_interval);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    flush.reset(); // don't flush immediately

    loop {
        tokio::select! {
            cmd = commands.recv() => {
                match cmd {
                    Some(SyncCommand::Shutdown) | None => {
                        actor.flush_to_storage();
                        return;
                    }
                    Some(cmd) => actor.handle(cmd).await,
                }
            }
            _ = flush.tick() => actor.flush_to_storage(),
        }
    }
}

impl SyncActor {
    fn epoch(&self) -> Epoch {
        Epoch(self.epoch_cell.load(Ordering::SeqCst))
    }

    fn set_epoch(&self, epoch: Epoch) {
        self.epoch_cell.store(epoch.0, Ordering::SeqCst);
    }

    /// Lamport-monotonic shared-clock stamp: above our own previous
    /// stamps *and* above everything we've observed (see
    /// [`Self::observe`]).
    fn stamp(&mut self) -> SharedTimestamp {
        let shared = (self.clock)().saturating_add_signed(self.offset_millis);
        let ts = shared.max(self.last_issued + 1);
        self.last_issued = ts;
        SharedTimestamp(ts)
    }

    /// Raise the Lamport floor to an observed remote timestamp, so our
    /// next write dominates it. Without this, a write issued in the
    /// same shared-clock millisecond as a just-received remote write
    /// would tie and fall to the value tiebreak — and causally-later
    /// writes must never lose.
    fn observe(&mut self, ts: Option<SharedTimestamp>) {
        if let Some(ts) = ts {
            self.last_issued = self.last_issued.max(ts.0);
        }
    }

    fn flush_to_storage(&mut self) {
        if !self.dirty {
            return;
        }
        let guard = match self.storage.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(storage) = &*guard {
            let started = std::time::Instant::now();
            let now = (self.clock)() as i64;
            match storage.save_state(self.epoch(), &self.state, now) {
                Ok(()) => {
                    self.dirty = false;
                    tracing::debug!(
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "state flushed to storage"
                    );
                }
                Err(e) => tracing::error!("state flush failed: {e}"),
            }
        } else {
            self.dirty = false;
        }
    }

    fn changed(&mut self) {
        self.dirty = true;
        // StateChanged is an edge-triggered "pull a view if you care"
        // signal, so dropping it when the channel is full is free
        // coalescing — and crucially, a stalled (or absent) consumer
        // must never block the sync actor. A blocking send here
        // deadlocked the whole client once >256 ops arrived unpolled.
        let _ = self.events.try_send(SyncEvent::StateChanged);
    }

    async fn send_out(&self, cmd: NetworkCommand) {
        if self.net.send(cmd).await.is_err() {
            tracing::warn!("network actor gone; op not sent");
        }
    }

    async fn handle(&mut self, cmd: SyncCommand) {
        match cmd {
            SyncCommand::PublishLocalReport {
                text,
                timestamp,
                reply,
            } => {
                self.mutate(Mutation::LocalReport { text, timestamp }).await;
                self.flush_to_storage();
                let _ = reply.send(!self.dirty);
            }
            SyncCommand::Mutate(mutation) => self.mutate(*mutation).await,
            SyncCommand::Server { msg, via_datagram } => {
                self.remote(*msg, via_datagram).await;
            }
            SyncCommand::Connected => {
                // Don't replay yet: wait for the initial merge/snapshot
                // (a bootstrap snapshot would wipe ops we sent early,
                // leaving the server with edits we ourselves lack).
                self.link = Link::AwaitingSync;
                tracing::debug!(
                    buffered_ops = self.offline_buffer.len(),
                    buffered_position = self.offline_position.is_some(),
                    "link: awaiting initial sync"
                );
                // The connect handshake (protocol v13): report what we
                // hold — epoch AND view hash — so the server can answer
                // with a merge only when our replica is identical, and
                // a snapshot otherwise. The hash is what protects a
                // restored server from our stale union when the epoch
                // counter collides.
                self.send_out(NetworkCommand::SendReliable(Box::new(
                    ServerControl::SyncStatus {
                        epoch: self.epoch(),
                        state_hash: self.state.view_hash(),
                    },
                )))
                .await;
            }
            SyncCommand::Disconnected => {
                self.link = Link::Down;
                self.hash_mismatches = 0;
                tracing::debug!(
                    buffered_ops = self.offline_buffer.len(),
                    "link: down; buffering ops locally"
                );
            }
            SyncCommand::ClockSync { offset_millis } => {
                self.offset_millis = offset_millis;
            }
            SyncCommand::OfflineHold => {
                if self.link != Link::Synced && !self.offline_hold {
                    tracing::info!("outage grace ran out offline; holding playback paused");
                    self.offline_hold = true;
                    self.changed();
                }
            }
            SyncCommand::GetView(reply) => {
                let _ = reply.send(self.served_view());
            }
            SyncCommand::GetEpoch(reply) => {
                let _ = reply.send(self.epoch());
            }
            SyncCommand::Shutdown => unreachable!("handled by the run loop"),
        }
    }

    /// The view consumers see: the resolved state, paused while an
    /// [`SyncCommand::OfflineHold`] is in force.
    fn served_view(&self) -> StateView {
        let mut view = self.state.view();
        if self.offline_hold {
            view.playback_intent = PlaybackIntent::Paused;
        }
        view
    }

    /// The outage grace window that refuses `mutation`, if one is open
    /// and the write is a pause, seek or file change. See
    /// [`grace_refusal`].
    fn grace_lock(&self, mutation: &Mutation) -> Option<(GraceRefusal, OutageGrace)> {
        let grace = dessplay_core::derive::outage_grace(&self.peers.as_ref()?.borrow())?;
        let now_playing = dessplay_core::resolve_value(&self.state.now_playing).flatten();
        Some((grace_refusal(mutation, now_playing)?, grace))
    }

    async fn mutate(&mut self, mutation: Mutation) {
        if let Some((refusal, grace)) = self.grace_lock(&mutation) {
            tracing::info!(
                mutation = mutation.name(),
                ?refusal,
                dropped = %grace.user,
                "write refused: outage grace window open"
            );
            let now = tokio::time::Instant::now();
            if self
                .last_grace_refusal
                .is_none_or(|at| now.duration_since(at) >= GRACE_REFUSAL_COALESCE)
            {
                let _ = self
                    .events
                    .try_send(SyncEvent::GraceRefused { refusal, grace });
            }
            self.last_grace_refusal = Some(now);
            return;
        }
        let actor = self.actor;
        let user = self.user.clone();
        let ts = self.stamp();
        let is_position = matches!(mutation, Mutation::SetPlaybackPosition { .. });
        // Position ticks fire at 10Hz — trace. Everything else is rare
        // and diagnosis-worthy, so it stays visible at debug.
        if is_position {
            tracing::trace!(mutation = mutation.name(), ts = ts.0, "local mutation");
        } else {
            tracing::debug!(mutation = mutation.name(), ts = ts.0, "local mutation");
        }

        let ops: Vec<CrdtOp> = match mutation {
            Mutation::AddPlaylistAfter { anchor, new } => {
                let dur = new.duration_millis.map(|d| (new.hash, d));
                let mut ops =
                    vec![
                        self.state
                            .add_playlist_entry_after(actor, ts, anchor.as_ref(), new),
                    ];
                if let Some((hash, duration_millis)) = dur {
                    let dur_ts = self.stamp();
                    ops.push(
                        self.state
                            .set_file_duration(actor, dur_ts, hash, duration_millis),
                    );
                }
                ops
            }
            Mutation::PushPlaylist { new } => {
                let dur = new.duration_millis.map(|d| (new.hash, d));
                let mut ops = vec![self.state.push_playlist_entry(actor, ts, new)];
                if let Some((hash, duration_millis)) = dur {
                    let dur_ts = self.stamp();
                    ops.push(
                        self.state
                            .set_file_duration(actor, dur_ts, hash, duration_millis),
                    );
                }
                ops
            }
            Mutation::AddSeriesAfter {
                anchor,
                id,
                cursor,
                count,
            } => {
                let ts2 = self.stamp();
                let ts3 = self.stamp();
                let mut stamps = [ts, ts2, ts3].into_iter();
                self.state
                    .add_series_after(
                        actor,
                        || stamps.next().unwrap_or(ts3),
                        anchor.as_ref(),
                        id,
                        user,
                        cursor,
                        count,
                    )
                    .into_iter()
                    .collect()
            }
            Mutation::MovePlaylistAfter { id, anchor } => {
                match self
                    .state
                    .move_playlist_entry_after(actor, ts, id, anchor.as_ref())
                {
                    Some(op) => vec![op],
                    None => return, // entry vanished; nothing to do
                }
            }
            Mutation::RemovePlaylist { id } => {
                vec![self.state.remove_playlist_entry(actor, ts, id)]
            }
            Mutation::SetWatched { hash, watched } => {
                vec![self.state.set_watched(actor, ts, hash, watched)]
            }
            Mutation::SetNowPlaying { now_playing } => {
                vec![self.state.set_now_playing(actor, ts, now_playing)]
            }
            Mutation::SetSeriesCursor { id, cursor } => {
                vec![self.state.set_series_cursor(actor, ts, id, cursor)]
            }
            Mutation::SetSeriesCount { id, count } => {
                vec![self.state.set_series_count(actor, ts, id, count)]
            }
            Mutation::SetSeekAuthority { authority } => {
                vec![self.state.set_seek_authority(actor, ts, authority)]
            }
            Mutation::SetUserSeek {
                file,
                from_millis,
                to_millis,
            } => vec![self.state.set_seek_authority(
                actor,
                ts,
                SeekAuthority::User(dessplay_core::types::UserSeek {
                    user,
                    file,
                    event_at: ts,
                    from_millis,
                    to_millis,
                }),
            )],
            Mutation::SetPlaybackIntent { intent } => {
                vec![self.state.set_playback_intent(actor, ts, intent)]
            }
            Mutation::SetSeriesPreference {
                user,
                entry,
                pref,
                set_by,
            } => vec![
                self.state
                    .set_series_preference(actor, ts, user, entry, pref, set_by),
            ],
            Mutation::SetManualOverride { user, state } => {
                vec![self.state.set_manual_override(actor, ts, user, state)]
            }
            Mutation::SetFileAvailability { file, availability } => vec![
                self.state
                    .set_file_availability(actor, ts, user, file, availability),
            ],
            Mutation::SetAniDbMetadata { hash, metadata } => {
                vec![self.state.set_anidb_metadata(actor, ts, hash, metadata)]
            }
            Mutation::SetSeriesRelations { series, relations } => vec![
                self.state
                    .set_series_relations(actor, ts, series, relations),
            ],
            Mutation::SetFileCatalog { hash, entry } => {
                vec![self.state.set_file_catalog(actor, ts, hash, entry)]
            }
            Mutation::PutListEntry { id, entry } => {
                vec![self.state.put_list_entry(actor, ts, id, entry)]
            }
            Mutation::SetNextEp { id, next_ep } => {
                vec![self.state.set_next_ep(actor, ts, id, next_ep)]
            }
            Mutation::RequestLookup { info } => vec![self.state.request_lookup(info)],
            Mutation::LocalReport { text, timestamp } => {
                let message = ChatMessage {
                    timestamp,
                    sender: user,
                    text,
                };
                if self
                    .state
                    .chat
                    .iter()
                    .any(|existing| existing.value() == &message)
                {
                    return;
                }
                self.observe(Some(timestamp));
                vec![self.state.append_chat(message)]
            }
            Mutation::Chat { text } => vec![self.state.append_chat(ChatMessage {
                timestamp: ts,
                sender: user,
                text,
            })],
            Mutation::SetPlaybackPosition {
                position_millis,
                file,
            } => vec![self.state.set_playback_position(
                actor,
                ts,
                user,
                PlaybackPosition {
                    position_millis,
                    timestamp: ts,
                    file,
                },
            )],
            Mutation::SetFileDuration {
                hash,
                duration_millis,
            } => vec![
                self.state
                    .set_file_duration(actor, ts, hash, duration_millis),
            ],
            Mutation::AcknowledgeAbsent { file, user } => {
                vec![self.state.acknowledge_absent(file, user)]
            }
            Mutation::SetMarquee { message } => vec![self.state.set_marquee(actor, ts, message)],
            Mutation::SetFactoryDepot { manifest } => {
                vec![
                    self.state
                        .set_factory_depot(actor, ts, self.user.clone(), manifest),
                ]
            }
        };

        for op in ops {
            if self.link == Link::Synced {
                let msg = Box::new(ServerControl::StateOp {
                    epoch: self.epoch(),
                    op,
                });
                if is_position {
                    let now = tokio::time::Instant::now();
                    let due_reliable = self
                        .last_reliable_position
                        .is_none_or(|last| now.duration_since(last) >= POSITION_RELIABLE_INTERVAL);
                    if due_reliable {
                        self.last_reliable_position = Some(now);
                        self.send_out(NetworkCommand::SendEager(msg)).await;
                    } else {
                        self.send_out(NetworkCommand::SendDatagramOnly(msg)).await;
                    }
                } else {
                    self.send_out(NetworkCommand::SendEager(msg)).await;
                }
            } else if is_position {
                self.offline_position = Some(op);
            } else {
                self.offline_buffer.push(op);
            }
        }

        self.changed();
    }

    /// The initial sync landed: re-apply anything generated while
    /// offline onto the adopted state (idempotent on the merge path,
    /// restorative on the snapshot path), then push our **full state**
    /// up as a `StateMerge` and open the gates.
    ///
    /// The upward merge — not per-op replay — is what makes reconnects
    /// self-healing: ops that were sent but undelivered when the old
    /// connection died exist only in our state, and no replay queue
    /// knows about them. CvRDT merge carries everything, including the
    /// offline buffer just re-applied. The server broadcasts a merge to
    /// all clients if ours changed anything.
    async fn synced(&mut self) {
        // Whatever else happens below, the caller just merged or adopted
        // the server's state: the view is the group's truth now. Publish
        // it before the Down guard — even the (should-be-unreachable)
        // merge-while-down case has already applied the server's data.
        let _ = self.adopted.send(true);
        if self.link == Link::Down {
            // A merge can also arrive from divergence healing while we
            // believe ourselves down; don't replay into a dead link.
            // With an ordered transport this should be unreachable —
            // Connected always precedes the first snapshot/merge. It
            // once fired anyway (the sim reordered frames, 2026-08-17)
            // and the resulting wedge was silent for 30s+, so shout.
            tracing::warn!("initial sync arrived while the link is down; not replaying");
            return;
        }
        let first_sync = self.link == Link::AwaitingSync;
        self.link = Link::Synced;
        if self.offline_hold {
            // The server's state is back; it decides from here.
            tracing::info!("synced; releasing the offline playback hold");
            self.offline_hold = false;
        }
        if !first_sync {
            tracing::debug!("link: synced (mid-session heal)");
            return; // mid-session heal: nothing to push
        }
        tracing::debug!(
            replayed_ops = self.offline_buffer.len(),
            replayed_position = self.offline_position.is_some(),
            "link: synced; replaying offline buffer and pushing upward merge"
        );
        for op in std::mem::take(&mut self.offline_buffer) {
            self.state.apply(op);
        }
        if let Some(op) = self.offline_position.take() {
            self.state.apply(op);
        }
        self.send_out(NetworkCommand::SendReliable(Box::new(
            ServerControl::StateMerge(StateSnapshot {
                epoch: self.epoch(),
                state: self.state.clone(),
            }),
        )))
        .await;
    }

    // `/resync` deliberately has no in-place reset here — it is
    // clear-and-re-exec (see `SyncCommand`'s note and run.rs).

    async fn remote(&mut self, msg: ServerControl, via_datagram: bool) {
        match msg {
            ServerControl::StateOp { epoch, op } => {
                if epoch != self.epoch() {
                    // Op from across a compaction boundary. The reliable
                    // copy of a post-compaction op always follows the
                    // snapshot on the ordered control stream; anything
                    // mismatching here is a stale datagram or a stale op,
                    // and applying it would corrupt dot sequences.
                    tracing::debug!(
                        op = op.variant_name(),
                        op_epoch = epoch.0,
                        our_epoch = self.epoch().0,
                        "dropping cross-epoch op"
                    );
                    return;
                }
                tracing::trace!(op = op.variant_name(), via_datagram, "applying remote op");
                self.observe(op.lww_timestamp());
                if via_datagram {
                    // Unordered path: only apply if it cannot mask a gap.
                    self.state.apply_if_orderly(op);
                } else {
                    self.state.apply(op);
                }
                self.changed();
            }
            ServerControl::StateMerge(snapshot) => {
                let ours = self.epoch();
                // The view hash is only worth computing when someone is
                // listening at debug — merges are rare, but not free.
                let before =
                    tracing::enabled!(tracing::Level::DEBUG).then(|| self.state.view_hash());
                if snapshot.epoch == ours {
                    self.state.merge(snapshot.state);
                } else if snapshot.epoch > ours {
                    // Compaction raced our merge: adopt wholesale.
                    tracing::debug!(
                        from = ours.0,
                        to = snapshot.epoch.0,
                        "adopting newer epoch via merge"
                    );
                    self.set_epoch(snapshot.epoch);
                    self.state = snapshot.state;
                } else if self.link == Link::AwaitingSync {
                    // Belt-and-braces: a v13 server answers the connect
                    // handshake's epoch mismatch with a snapshot, never
                    // a merge, so this arm should be unreachable — but
                    // if a backward-epoch merge does arrive during the
                    // connect window, adopting wholesale beats the
                    // pre-fix alternative (an early return that left
                    // the link wedged in AwaitingSync forever).
                    tracing::warn!(
                        from = ours.0,
                        to = snapshot.epoch.0,
                        "backward-epoch merge during the connect window; adopting wholesale"
                    );
                    self.set_epoch(snapshot.epoch);
                    self.state = snapshot.state;
                } else {
                    tracing::warn!("ignoring stale-epoch merge ({:?})", snapshot.epoch);
                    return;
                }
                if let Some(before) = before {
                    tracing::debug!(
                        epoch = self.epoch().0,
                        changed_view = before != self.state.view_hash(),
                        "merge applied"
                    );
                }
                self.observe(Some(self.state.max_lww_timestamp()));
                self.hash_mismatches = 0;
                self.synced().await;
                self.changed();
            }
            ServerControl::StateSnapshot(snapshot) => {
                if snapshot.epoch < self.epoch() {
                    // Mid-session, a backward snapshot is a stale frame
                    // (e.g. a reordered datagram-era leftover): refuse.
                    // During the connect window it is the server's
                    // *authoritative* answer to our SyncStatus — after
                    // a DB restore the server's epoch legitimately
                    // rolls backwards, and refusing here is exactly the
                    // wedge that stranded every client in the 2026-08
                    // tsugumi incident. The server is authoritative:
                    // adopt, loudly.
                    if self.link != Link::AwaitingSync {
                        tracing::warn!("ignoring stale snapshot ({:?})", snapshot.epoch);
                        return;
                    }
                    tracing::warn!(
                        from = self.epoch().0,
                        to = snapshot.epoch.0,
                        "server epoch went backwards (restored from backup?); \
                         adopting its snapshot"
                    );
                }
                tracing::debug!(
                    from = self.epoch().0,
                    to = snapshot.epoch.0,
                    "adopting snapshot"
                );
                self.set_epoch(snapshot.epoch);
                self.state = snapshot.state;
                self.observe(Some(self.state.max_lww_timestamp()));
                self.hash_mismatches = 0;
                self.synced().await;
                self.changed();
            }
            ServerControl::StateHash { epoch, hash } => {
                if epoch != self.epoch() {
                    return; // snapshot in flight; not comparable
                }
                if self.state.view_hash() == hash {
                    self.hash_mismatches = 0;
                    if self.heal_attempts > 0 || self.escalated {
                        tracing::info!(
                            failed_heals = self.heal_attempts,
                            "divergence healed: view hash matches the server again"
                        );
                        self.heal_attempts = 0;
                        self.escalated = false;
                        // Lossy for the same reason as Diverged below.
                        let _ = self.events.try_send(SyncEvent::DivergenceHealed);
                    }
                    return;
                }
                self.hash_mismatches += 1;
                if self.hash_mismatches >= 2 {
                    tracing::error!(
                        "DIVERGENCE: view hash mismatched the server twice; requesting merge"
                    );
                    self.hash_mismatches = 0;
                    self.heal_attempts += 1;
                    self.send_out(NetworkCommand::SendReliable(Box::new(
                        ServerControl::RequestMerge,
                    )))
                    .await;
                    // Diverged is an edge-triggered "you may want to react"
                    // signal, exactly like StateChanged in `changed()`: a
                    // stalled (or absent) consumer must never block the sync
                    // actor. The RequestMerge above is already queued to the
                    // network actor regardless of whether the UI observes
                    // this, so dropping it when the channel is full is safe.
                    let _ = self.events.try_send(SyncEvent::Diverged);
                    if self.heal_attempts == HEAL_ATTEMPTS_ESCALATE {
                        tracing::error!(
                            attempts = self.heal_attempts,
                            "divergence is not healing; advising a manual /resync"
                        );
                        self.escalated = true;
                        let _ = self.events.try_send(SyncEvent::DivergencePersisted);
                    }
                }
            }
            other => {
                tracing::debug!("sync actor ignoring: {other:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use dessplay_core::types::Epoch;

    use super::*;

    struct Rig {
        commands: mpsc::Sender<SyncCommand>,
        net: mpsc::Receiver<NetworkCommand>,
        events: mpsc::Receiver<SyncEvent>,
    }

    fn rig() -> Rig {
        let epoch = Arc::new(AtomicU64::new(0));
        let config = SyncConfig::new(
            UserId::new("baughn"),
            ActorId::session("baughn", 1),
            Arc::new(|| 1_000_000),
            epoch,
        );
        let (command_tx, command_rx) = mpsc::channel(64);
        let (net_tx, net_rx) = mpsc::channel(64);
        let (event_tx, event_rx) = mpsc::channel(64);
        tokio::spawn(run(config, command_rx, net_tx, event_tx));
        Rig {
            commands: command_tx,
            net: net_rx,
            events: event_rx,
        }
    }

    async fn view_of(rig: &Rig) -> StateView {
        let (tx, rx) = oneshot::channel();
        rig.commands.send(SyncCommand::GetView(tx)).await.unwrap();
        rx.await.unwrap()
    }

    fn hash(i: u8) -> Ed2kHash {
        Ed2kHash([i; 16])
    }

    /// Connected + empty same-epoch merge: the full open-gates
    /// handshake. Consumes the client's outgoing SyncStatus and its
    /// upward merge push.
    async fn go_online(rig: &mut Rig) {
        rig.commands.send(SyncCommand::Connected).await.unwrap();
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateMerge(StateSnapshot {
                    epoch: Epoch(0),
                    state: CrdtState::new(),
                })),
                via_datagram: false,
            })
            .await
            .unwrap();
        let status = rig.net.recv().await.unwrap();
        assert!(
            matches!(
                &status,
                NetworkCommand::SendReliable(msg)
                    if matches!(**msg, ServerControl::SyncStatus { .. })
            ),
            "expected the connect handshake's SyncStatus, got {status:?}"
        );
        let push = rig.net.recv().await.unwrap();
        assert!(
            matches!(
                &push,
                NetworkCommand::SendReliable(msg)
                    if matches!(**msg, ServerControl::StateMerge(_))
            ),
            "expected upward merge push, got {push:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn monotonic_stamps_survive_backward_clock() {
        // Clock pinned at 1_000_000; offset drops by 5000 between writes.
        let rig = rig();
        rig.commands
            .send(SyncCommand::ClockSync { offset_millis: 0 })
            .await
            .unwrap();
        rig.commands
            .send(SyncCommand::Mutate(Box::new(Mutation::SetNowPlaying {
                now_playing: Some(NowPlaying::file(hash(1))),
            })))
            .await
            .unwrap();
        rig.commands
            .send(SyncCommand::ClockSync {
                offset_millis: -5_000,
            })
            .await
            .unwrap();
        rig.commands
            .send(SyncCommand::Mutate(Box::new(Mutation::SetNowPlaying {
                now_playing: Some(NowPlaying::file(hash(2))),
            })))
            .await
            .unwrap();
        // The second write must win despite the backward clock step.
        assert_eq!(view_of(&rig).await.now_playing, Some(hash(2)));
    }

    #[tokio::test(start_paused = true)]
    async fn stamps_dominate_observed_remote_timestamps() {
        // The Lamport condition: a local write issued causally after a
        // remote op must out-stamp it, even when the remote stamp is
        // far ahead of our clock. Found by the Phase 5 EOF tests: the
        // server's forced Paused tied with (and lost to) a client's
        // Playing written in the same simulated millisecond.
        let mut rig = rig();
        go_online(&mut rig).await;

        // A remote write stamped way in our future.
        let mut origin = CrdtState::new();
        let op = origin.set_now_playing(
            ActorId::SERVER,
            SharedTimestamp(5_000_000),
            Some(NowPlaying::file(hash(1))),
        );
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateOp {
                    epoch: Epoch(0),
                    op,
                }),
                via_datagram: false,
            })
            .await
            .unwrap();

        // Our causally-later write must win despite our clock reading
        // 1_000_000.
        rig.commands
            .send(SyncCommand::Mutate(Box::new(Mutation::SetNowPlaying {
                now_playing: Some(NowPlaying::file(hash(2))),
            })))
            .await
            .unwrap();
        assert_eq!(view_of(&rig).await.now_playing, Some(hash(2)));
    }

    #[tokio::test(start_paused = true)]
    async fn slow_ui_consumer_never_wedges_the_sync_actor() {
        // The events receiver is held but never drained (a stalled or
        // absent UI). A flood of remote ops generates a StateChanged
        // per op; if those sends block, the actor deadlocks and stops
        // answering queries — found by the Phase 6 import test, which
        // was the first to push >256 ops through a handle nobody
        // polled.
        let mut rig = rig();
        go_online(&mut rig).await;

        let mut origin = CrdtState::new();
        let result = tokio::time::timeout(Duration::from_secs(30), async {
            for i in 0..600u64 {
                let op = origin.append_chat(dessplay_core::ChatMessage {
                    timestamp: SharedTimestamp(i + 1),
                    sender: UserId::new("kim"),
                    text: format!("m{i}"),
                });
                rig.commands
                    .send(SyncCommand::Server {
                        msg: Box::new(ServerControl::StateOp {
                            epoch: Epoch(0),
                            op,
                        }),
                        via_datagram: false,
                    })
                    .await
                    .unwrap();
            }
            view_of(&rig).await
        })
        .await;
        let view = result.expect("sync actor wedged by an undrained event channel");
        assert_eq!(view.chat.len(), 600);
    }

    #[tokio::test(start_paused = true)]
    async fn offline_buffer_replays_with_positions_coalesced() {
        let mut rig = rig();
        // Disconnected from the start: mutate twice + many positions.
        for text in ["one", "two"] {
            rig.commands
                .send(SyncCommand::Mutate(Box::new(Mutation::Chat {
                    text: text.into(),
                })))
                .await
                .unwrap();
        }
        for millis in [100, 200, 300] {
            rig.commands
                .send(SyncCommand::Mutate(Box::new(
                    Mutation::SetPlaybackPosition {
                        position_millis: millis,
                        file: Ed2kHash([1; 16]),
                    },
                )))
                .await
                .unwrap();
        }
        // Nothing sent while offline.
        tokio::task::yield_now().await;
        assert!(rig.net.try_recv().is_err());

        // The handshake's upward merge must carry the buffered edits,
        // with positions coalesced to the latest.
        rig.commands.send(SyncCommand::Connected).await.unwrap();
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateMerge(StateSnapshot {
                    epoch: Epoch(0),
                    state: CrdtState::new(),
                })),
                via_datagram: false,
            })
            .await
            .unwrap();
        let status = rig.net.recv().await.unwrap();
        assert!(
            matches!(
                &status,
                NetworkCommand::SendReliable(msg)
                    if matches!(**msg, ServerControl::SyncStatus { .. })
            ),
            "expected the connect handshake's SyncStatus, got {status:?}"
        );
        let push = rig.net.recv().await.unwrap();
        let NetworkCommand::SendReliable(msg) = push else {
            panic!("expected reliable push, got {push:?}");
        };
        let ServerControl::StateMerge(snapshot) = *msg else {
            panic!("expected upward merge, got {msg:?}");
        };
        let pushed = snapshot.state.view();
        assert_eq!(pushed.chat.len(), 2);
        let pos = pushed.playback_position.values().next().unwrap();
        assert_eq!(pos.position_millis, 300, "position not coalesced to latest");
        assert!(rig.net.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn position_cadence_one_reliable_per_second() {
        let mut rig = rig();
        go_online(&mut rig).await;

        let mut eager = 0;
        let mut datagram_only = 0;
        for i in 0..25u64 {
            rig.commands
                .send(SyncCommand::Mutate(Box::new(
                    Mutation::SetPlaybackPosition {
                        position_millis: i * 100,
                        file: Ed2kHash([1; 16]),
                    },
                )))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        while let Ok(cmd) = rig.net.try_recv() {
            match cmd {
                NetworkCommand::SendEager(_) => eager += 1,
                NetworkCommand::SendDatagramOnly(_) => datagram_only += 1,
                other => panic!("unexpected: {other:?}"),
            }
        }
        // 2.5 simulated seconds of 100ms updates: ~3 reliable ticks,
        // the rest datagram-only.
        assert!((2..=4).contains(&eager), "eager: {eager}");
        assert_eq!(eager + datagram_only, 25);
    }

    #[tokio::test(start_paused = true)]
    async fn divergence_alarm_after_two_mismatches() {
        let mut rig = rig();
        go_online(&mut rig).await;

        let bogus = ServerControl::StateHash {
            epoch: Epoch(0),
            hash: [0xAB; 32],
        };
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(bogus.clone()),
                via_datagram: false,
            })
            .await
            .unwrap();
        tokio::task::yield_now().await;
        // One mismatch: no alarm yet (StateChanged events are fine).
        while let Ok(event) = rig.events.try_recv() {
            assert!(!matches!(event, SyncEvent::Diverged));
        }
        assert!(rig.net.try_recv().is_err());

        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(bogus),
                via_datagram: false,
            })
            .await
            .unwrap();
        // Second mismatch: RequestMerge + Diverged.
        let cmd = rig.net.recv().await.unwrap();
        assert!(matches!(
            cmd,
            NetworkCommand::SendReliable(msg) if matches!(*msg, ServerControl::RequestMerge)
        ));
        loop {
            match rig.events.recv().await.unwrap() {
                SyncEvent::Diverged => break,
                other => {
                    assert!(
                        matches!(other, SyncEvent::StateChanged),
                        "unexpected event before Diverged: {other:?}"
                    );
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn divergence_never_wedges_a_stalled_consumer() {
        // A stalled (or absent) UI: rig.events is held but never drained.
        // The same hazard slow_ui_consumer_never_wedges_the_sync_actor
        // guards for StateChanged — but the Diverged send must obey the
        // same non-blocking contract, or two consecutive hash mismatches
        // arriving while the events channel is full deadlock the actor.
        let mut rig = rig();
        go_online(&mut rig).await;

        // Flood remote ops to fill (and keep full) the undrained events
        // channel: each op fires a StateChanged.
        let mut origin = CrdtState::new();
        for i in 0..200u64 {
            let op = origin.append_chat(dessplay_core::ChatMessage {
                timestamp: SharedTimestamp(i + 1),
                sender: UserId::new("kim"),
                text: format!("m{i}"),
            });
            rig.commands
                .send(SyncCommand::Server {
                    msg: Box::new(ServerControl::StateOp {
                        epoch: Epoch(0),
                        op,
                    }),
                    via_datagram: false,
                })
                .await
                .unwrap();
        }

        // Two consecutive hash mismatches → divergence, which sends
        // SyncEvent::Diverged. With a blocking send and a full, undrained
        // channel this wedges the actor; with try_send it does not.
        let bogus = ServerControl::StateHash {
            epoch: Epoch(0),
            hash: [0xAB; 32],
        };
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(bogus.clone()),
                via_datagram: false,
            })
            .await
            .unwrap();
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(bogus),
                via_datagram: false,
            })
            .await
            .unwrap();

        // The actor must still answer queries (RequestMerge already queued
        // to the net actor regardless of whether the UI observes Diverged).
        let view = tokio::time::timeout(Duration::from_secs(30), view_of(&rig))
            .await
            .expect("sync actor wedged by a blocking Diverged send on a full event channel");
        assert_eq!(view.chat.len(), 200);
    }

    #[tokio::test(start_paused = true)]
    async fn matching_hash_resets_the_mismatch_counter() {
        let mut rig = rig();
        go_online(&mut rig).await;

        let bogus = ServerControl::StateHash {
            epoch: Epoch(0),
            hash: [0xAB; 32],
        };
        let honest_hash = {
            // An empty state's real hash.
            CrdtState::new().view_hash()
        };
        let honest = ServerControl::StateHash {
            epoch: Epoch(0),
            hash: honest_hash,
        };
        for msg in [bogus.clone(), honest, bogus] {
            rig.commands
                .send(SyncCommand::Server {
                    msg: Box::new(msg),
                    via_datagram: false,
                })
                .await
                .unwrap();
        }
        tokio::task::yield_now().await;
        // mismatch, match (reset), mismatch: never two in a row.
        assert!(rig.net.try_recv().is_err());
        while let Ok(event) = rig.events.try_recv() {
            assert!(!matches!(event, SyncEvent::Diverged));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn snapshot_adoption_updates_epoch() {
        let rig = rig();
        let mut fresh = CrdtState::new();
        fresh.set_now_playing(
            ActorId::SERVER,
            SharedTimestamp(5),
            Some(NowPlaying::file(hash(7))),
        );
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateSnapshot(StateSnapshot {
                    epoch: Epoch(9),
                    state: fresh,
                })),
                via_datagram: false,
            })
            .await
            .unwrap();
        assert_eq!(view_of(&rig).await.now_playing, Some(hash(7)));

        let (tx, rx) = oneshot::channel();
        rig.commands.send(SyncCommand::GetEpoch(tx)).await.unwrap();
        assert_eq!(rx.await.unwrap(), Epoch(9));

        // A stale snapshot is refused.
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateSnapshot(StateSnapshot {
                    epoch: Epoch(3),
                    state: CrdtState::new(),
                })),
                via_datagram: false,
            })
            .await
            .unwrap();
        assert_eq!(view_of(&rig).await.now_playing, Some(hash(7)));
    }

    /// Regression coverage for the epoch-adoption-via-*snapshot* reconnect
    /// path. On a post-compaction reconnect the server sends a higher-epoch
    /// `StateSnapshot`; the actor must (1) adopt it wholesale, discarding
    /// stale local state absent from it, (2) replay the offline buffer onto
    /// the adopted state so unsent edits survive, (3) push those edits up as
    /// a `StateMerge`, and (4) advance the epoch and open the gates. The only
    /// prior snapshot test drove a fresh (never-`Connected`) actor, so link
    /// stayed `Down` and `synced()`'s replay/push never ran on this path.
    #[tokio::test(start_paused = true)]
    async fn snapshot_reconnect_discards_stale_replays_offline_and_advances_epoch() {
        let mut rig = rig();

        // Stale local state from a previous session: adopt an epoch-0
        // snapshot (now-playing hash(1)) while still Down. synced()
        // early-returns on Down, so this only seeds self.state — the gates
        // stay closed and nothing is pushed.
        let mut prev = CrdtState::new();
        prev.set_now_playing(
            ActorId::SERVER,
            SharedTimestamp(1),
            Some(NowPlaying::file(hash(1))),
        );
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateSnapshot(StateSnapshot {
                    epoch: Epoch(0),
                    state: prev,
                })),
                via_datagram: false,
            })
            .await
            .unwrap();
        assert_eq!(view_of(&rig).await.now_playing, Some(hash(1)));

        // An edit made while offline: it applies locally AND buffers, but
        // nothing goes out (we're Down).
        rig.commands
            .send(SyncCommand::Mutate(Box::new(Mutation::Chat {
                text: "offline edit".into(),
            })))
            .await
            .unwrap();
        tokio::task::yield_now().await;
        assert!(rig.net.try_recv().is_err(), "nothing sent while offline");

        // Reconnect: Connected -> AwaitingSync, then a higher-epoch snapshot
        // that knows nothing of hash(1) or our offline chat (post-compaction).
        rig.commands.send(SyncCommand::Connected).await.unwrap();
        let mut server = CrdtState::new();
        server.set_now_playing(
            ActorId::SERVER,
            SharedTimestamp(10),
            Some(NowPlaying::file(hash(2))),
        );
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateSnapshot(StateSnapshot {
                    epoch: Epoch(4),
                    state: server,
                })),
                via_datagram: false,
            })
            .await
            .unwrap();

        // The connect handshake's SyncStatus goes out first...
        let status = rig.net.recv().await.unwrap();
        assert!(
            matches!(
                &status,
                NetworkCommand::SendReliable(msg)
                    if matches!(**msg, ServerControl::SyncStatus { .. })
            ),
            "expected the connect handshake's SyncStatus, got {status:?}"
        );
        // ...then the upward merge push carries the adopted server state
        // PLUS the replayed offline edit — proof unsent ops survive the
        // snapshot path.
        let push = rig.net.recv().await.unwrap();
        let NetworkCommand::SendReliable(msg) = push else {
            panic!("expected reliable push, got {push:?}");
        };
        let ServerControl::StateMerge(snapshot) = *msg else {
            panic!("expected upward merge, got {msg:?}");
        };
        let pushed = snapshot.state.view();
        assert_eq!(
            pushed.now_playing,
            Some(hash(2)),
            "adopted the server's now-playing"
        );
        assert_eq!(pushed.chat.len(), 1, "offline edit replayed into the push");
        assert_eq!(snapshot.epoch, Epoch(4));

        // Local view: stale hash(1) discarded, server hash(2) adopted, the
        // offline chat restored, epoch advanced.
        let view = view_of(&rig).await;
        assert_eq!(view.now_playing, Some(hash(2)));
        assert_eq!(view.chat.len(), 1);
        let (tx, rx) = oneshot::channel();
        rig.commands.send(SyncCommand::GetEpoch(tx)).await.unwrap();
        assert_eq!(rx.await.unwrap(), Epoch(4));
    }

    /// One full connect window, from a stored state at `client_epoch`
    /// with `offline_chats` edits buffered, against a server snapshot at
    /// `server_epoch`. Asserts the window ALWAYS ends Synced: the upward
    /// `StateMerge` push arrives at the *adopted* (server) epoch, and
    /// the client's view is the server's view plus the replayed offline
    /// edits — regardless of how the epochs compare. The backward case
    /// (`server_epoch < client_epoch`) is the DB-restore incident: the
    /// pre-fix actor refused the snapshot and wedged in AwaitingSync.
    async fn connect_window_converges(
        client_epoch: u64,
        server_epoch: u64,
        client_chats: usize,
        server_chats: usize,
        offline_chats: usize,
    ) {
        // Stored state from a previous session, at an arbitrary epoch.
        let mut initial = CrdtState::new();
        for i in 0..client_chats {
            initial.append_chat(ChatMessage {
                timestamp: SharedTimestamp(100 + i as u64),
                sender: UserId::new("old-self"),
                text: format!("stale{i}"),
            });
        }
        let epoch_cell = Arc::new(AtomicU64::new(0));
        let mut config = SyncConfig::new(
            UserId::new("baughn"),
            ActorId::session("baughn", 1),
            Arc::new(|| 1_000_000),
            Arc::clone(&epoch_cell),
        );
        config.initial = Some(StateSnapshot {
            epoch: Epoch(client_epoch),
            state: initial,
        });
        let (command_tx, command_rx) = mpsc::channel(64);
        let (net_tx, mut net_rx) = mpsc::channel(64);
        let (event_tx, _event_rx) = mpsc::channel(64);
        tokio::spawn(run(config, command_rx, net_tx, event_tx));

        // Edits made while offline: buffered, replayed after the window.
        for i in 0..offline_chats {
            command_tx
                .send(SyncCommand::Mutate(Box::new(Mutation::Chat {
                    text: format!("offline{i}"),
                })))
                .await
                .unwrap();
        }

        // Connect; the server answers the handshake with a snapshot at
        // ITS epoch — which after a DB restore can be BELOW ours.
        command_tx.send(SyncCommand::Connected).await.unwrap();
        let mut server_state = CrdtState::new();
        for i in 0..server_chats {
            server_state.append_chat(ChatMessage {
                timestamp: SharedTimestamp(200 + i as u64),
                sender: UserId::new("server"),
                text: format!("srv{i}"),
            });
        }
        let server_view = server_state.view();
        command_tx
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateSnapshot(StateSnapshot {
                    epoch: Epoch(server_epoch),
                    state: server_state,
                })),
                via_datagram: false,
            })
            .await
            .unwrap();

        // The window must end Synced; the upward StateMerge push is the
        // observable proof (other sends — the handshake's own status
        // message — may precede it).
        let push = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match net_rx.recv().await {
                    Some(NetworkCommand::SendReliable(msg))
                        if matches!(*msg, ServerControl::StateMerge(_)) =>
                    {
                        let ServerControl::StateMerge(snapshot) = *msg else {
                            unreachable!()
                        };
                        break snapshot;
                    }
                    Some(_) => continue,
                    None => panic!("sync actor gone"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "connect window never converged: no upward merge after the \
                 snapshot (client epoch {client_epoch}, server epoch \
                 {server_epoch}) — the link is wedged in AwaitingSync"
            )
        });

        // The push rides the adopted epoch — even a backward one.
        assert_eq!(
            push.epoch,
            Epoch(server_epoch),
            "upward merge must carry the adopted (server) epoch"
        );
        assert_eq!(epoch_cell.load(Ordering::SeqCst), server_epoch);

        // Client view == server view + replayed offline edits; the
        // stale pre-connect chats are gone (snapshot adoption replaces
        // wholesale). Compared as multisets: GList interleaving may
        // order independently-authored messages either way.
        let mut expected: Vec<String> = server_view
            .chat
            .iter()
            .map(|m| m.text.clone())
            .chain((0..offline_chats).map(|i| format!("offline{i}")))
            .collect();
        expected.sort();
        let (tx, rx) = oneshot::channel();
        command_tx.send(SyncCommand::GetView(tx)).await.unwrap();
        let view = rx.await.unwrap();
        let mut got: Vec<String> = view.chat.iter().map(|m| m.text.clone()).collect();
        got.sort();
        assert_eq!(
            got, expected,
            "client view must be the server view plus the replayed offline edits"
        );
        let mut pushed: Vec<String> = push
            .state
            .view()
            .chat
            .iter()
            .map(|m| m.text.clone())
            .collect();
        pushed.sort();
        assert_eq!(
            pushed, expected,
            "the upward merge must carry the replayed offline edits"
        );
    }

    /// Drain everything currently queued on the events channel.
    fn drained_events(rig: &mut Rig) -> Vec<SyncEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rig.events.try_recv() {
            events.push(event);
        }
        events
    }

    fn count_persisted(events: &[SyncEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, SyncEvent::DivergencePersisted))
            .count()
    }

    fn count_healed(events: &[SyncEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, SyncEvent::DivergenceHealed))
            .count()
    }

    /// One failed heal cycle: two consecutive mismatching `StateHash`
    /// frames (the alarm threshold), consuming the `RequestMerge` the
    /// alarm sends. Waiting on the net channel also serializes with the
    /// actor, so the events it emitted are drainable on return.
    async fn fail_one_heal(rig: &mut Rig) {
        let bogus = ServerControl::StateHash {
            epoch: Epoch(0),
            hash: [0xAB; 32],
        };
        for _ in 0..2 {
            rig.commands
                .send(SyncCommand::Server {
                    msg: Box::new(bogus.clone()),
                    via_datagram: false,
                })
                .await
                .unwrap();
        }
        let cmd = rig.net.recv().await.unwrap();
        assert!(
            matches!(
                &cmd,
                NetworkCommand::SendReliable(msg)
                    if matches!(**msg, ServerControl::RequestMerge)
            ),
            "expected the alarm's RequestMerge, got {cmd:?}"
        );
    }

    /// A matching `StateHash` for an empty replica at epoch 0.
    async fn send_honest_hash(rig: &Rig) {
        rig.commands
            .send(SyncCommand::Server {
                msg: Box::new(ServerControl::StateHash {
                    epoch: Epoch(0),
                    hash: CrdtState::new().view_hash(),
                }),
                via_datagram: false,
            })
            .await
            .unwrap();
        // GetView round-trips through the actor, so the hash frame has
        // been fully handled (and its events emitted) on return.
        let _ = view_of(rig).await;
    }

    /// The escalation ladder (docs/sync-state.md, Divergence Alarm):
    /// the first two failed heals stay silent toward the user — the
    /// second can be the one-cycle heal race (an op sent between
    /// RequestMerge and the curative snapshot), not a real failure —
    /// the third emits `DivergencePersisted`, exactly once; the honest
    /// hash afterwards emits `DivergenceHealed`.
    #[tokio::test(start_paused = true)]
    async fn divergence_escalates_only_after_three_failed_heals() {
        let mut rig = rig();
        go_online(&mut rig).await;

        for _ in 0..2 {
            fail_one_heal(&mut rig).await;
        }
        let early = drained_events(&mut rig);
        assert_eq!(
            count_persisted(&early),
            0,
            "escalated before the third failed heal: {early:?}"
        );

        fail_one_heal(&mut rig).await;
        let third = drained_events(&mut rig);
        assert_eq!(
            count_persisted(&third),
            1,
            "the third failed heal must escalate exactly once: {third:?}"
        );

        // Divergence keeps failing to heal: no re-escalation (the
        // advisor flag is sticky; the chat line must not repeat every
        // hash period).
        fail_one_heal(&mut rig).await;
        let fourth = drained_events(&mut rig);
        assert_eq!(
            count_persisted(&fourth),
            0,
            "a later failed heal must not re-escalate: {fourth:?}"
        );

        // The honest hash ends it.
        send_honest_hash(&rig).await;
        let after = drained_events(&mut rig);
        assert_eq!(
            count_healed(&after),
            1,
            "a matching hash after failed heals must emit DivergenceHealed: {after:?}"
        );
    }

    /// A matching hash between failed heals resets the ladder: the
    /// count is of *consecutive* failures, so two failures, a heal, and
    /// two more failures never escalate — only a third consecutive one
    /// does.
    #[tokio::test(start_paused = true)]
    async fn a_matching_hash_resets_the_heal_ladder() {
        let mut rig = rig();
        go_online(&mut rig).await;

        for _ in 0..2 {
            fail_one_heal(&mut rig).await;
        }
        send_honest_hash(&rig).await;
        let healed = drained_events(&mut rig);
        assert_eq!(
            count_healed(&healed),
            1,
            "healing after failed attempts must announce itself: {healed:?}"
        );

        for _ in 0..2 {
            fail_one_heal(&mut rig).await;
        }
        let events = drained_events(&mut rig);
        assert_eq!(
            count_persisted(&events),
            0,
            "the ladder must restart after a heal: {events:?}"
        );
        fail_one_heal(&mut rig).await;
        let events = drained_events(&mut rig);
        assert_eq!(count_persisted(&events), 1);
    }

    // The in-place `ResetState` tests died with the command (2026-08-21
    // review): `/resync` is now clear-and-re-exec, so "reset while
    // down", the heal-ladder restart, and the Lamport-floor survival
    // are all properties of a fresh process instead. The restart flow
    // is pinned end-to-end in dessplay-rendezvous/tests/resync.rs.

    /// Retargeting the *currently-playing* series entry during an outage
    /// grace window is refused as a `FileChange` so `series_cursor` cannot
    /// desync from a refused `SetNowPlaying`; retargeting a *different*
    /// series entry is permitted.
    #[test]
    fn grace_refusal_blocks_retargeting_playing_series_only() {
        let s1 = SeriesPlaylistId(1);
        let s2 = SeriesPlaylistId(2);
        let playing = Some(NowPlaying::series(s1, hash(1)));
        let cursor = SeriesCursor {
            season: AniDbSeriesId(10),
            episode: Some(dessplay_core::types::EpisodeKey::regular(2)),
            selected_file: Some(hash(2)),
            reference_filename: None,
        };
        assert_eq!(
            grace_refusal(
                &Mutation::SetSeriesCursor {
                    id: s1,
                    cursor: cursor.clone(),
                },
                playing,
            ),
            Some(GraceRefusal::FileChange)
        );
        assert_eq!(
            grace_refusal(&Mutation::SetSeriesCursor { id: s2, cursor }, playing),
            None
        );
        // Adjusting N on the playing series (e.g. N=2 -> 1 or 1 -> 0) is allowed.
        assert_eq!(
            grace_refusal(&Mutation::SetSeriesCount { id: s1, count: 0 }, playing),
            None
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: 32,
            ..proptest::prelude::ProptestConfig::default()
        })]

        /// The connect window always converges — whatever the epoch
        /// relation. The name calls out the case that broke in
        /// production (the DB-restore incident): a snapshot at an epoch
        /// BELOW the client's, arriving while AwaitingSync, must be
        /// adopted, the offline buffer replayed, and the upward merge
        /// pushed at the adopted epoch.
        #[test]
        fn awaiting_sync_adopts_a_backward_epoch_snapshot(
            client_epoch in 0u64..6,
            server_epoch in 0u64..6,
            client_chats in 0usize..4,
            server_chats in 0usize..4,
            offline_chats in 0usize..4,
        ) {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            runtime.block_on(async move {
                tokio::time::pause();
                connect_window_converges(
                    client_epoch,
                    server_epoch,
                    client_chats,
                    server_chats,
                    offline_chats,
                )
                .await;
            });
        }
    }
}
