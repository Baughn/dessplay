//! Download coordination (Phase 9B-3): the scheduling brain for pulling
//! a file from peers through the relay. Synchronous and channel-free
//! like [`crate::session::PlayerWiring`] — it takes events (peer
//! messages, a clock tick, source-set updates) and returns
//! [`DownloadAction`]s, so the policy is deterministic and unit-testable
//! without async or real time.
//!
//! Design (informed by BitTorrent; see the network-design discussion):
//!
//! - **Pipeline depth** outstanding chunk requests *per source*, across
//!   up to `max_sources` peers. Since protocol v9 this window is a
//!   latency-hider, not a throttle: requests and data ride a dedicated
//!   per-transfer stream paced by BBR + end-to-end stream backpressure,
//!   so the window only needs to keep the uploader's queue non-empty
//!   across the relay round trip. The window is a **shared per-source
//!   budget across files**: every refill walks the active downloads in
//!   the priority order set by [`Downloads::set_priority`] (the
//!   session's anchored playlist ranking) and fills each source's
//!   pipeline front-to-back, so the file the group needs next gets the
//!   whole window and the queue behind it advances only on leftovers.
//!   A priority change needs no cancels — the next refill fills toward
//!   the new front and at most one window per source of already-issued
//!   requests drains out.
//! - **Chunk order**: a sequential window of ~20% of the file ahead of
//!   the playback position first (so playback can start), then
//!   **rarest-first** (fewest sources have it) for the rest.
//! - **Snub for silence, urgency for stalls.** A source that sends
//!   *nothing* for `snub_timeout` is dropped (snubbed) and its
//!   outstanding chunks are requeued elsewhere. A bulk chunk in transit
//!   is never re-requested — but the snub alone cannot protect the
//!   playable window: a slow-but-delivering source never trips it, and
//!   one whose stream keeps dying re-arms its clock on every requeue.
//! - **Urgent set**: a chunk whose absence gates a deadline — a playable
//!   -window chunk of the **now-playing file** (the one file with a
//!   playback deadline; see [`Downloads::set_priority`]) older than
//!   `urgent_age` since its *first* request, or any chunk of any file
//!   once its remainder fits in one pipeline (endgame, the special case
//!   where the completion deadline gates everything left) —
//!   may be requested from *several* sources at once; whichever arrives
//!   first wins and the losers are `Cancel`led, so neither playback nor
//!   the tail is stuck behind one slow source.
//! - **Verification** is the chunk store's (ed2k per block); a corrupt
//!   block's chunks are cleared and re-fetched.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use dessplay_core::hash::Ed2kBlockHash;
use dessplay_core::net::{Bitfield, PeerId, PeerMessage, chunk_count};
use dessplay_core::types::Ed2kHash;

use crate::chunkstore::ChunkStore;

/// Tunables for the download scheduler.
#[derive(Clone, Copy, Debug)]
pub struct DownloadConfig {
    /// Outstanding chunk requests per source — the latency-hiding
    /// request window, **not** a throughput throttle (per-transfer
    /// streams pace themselves; see the module docs). The production
    /// value (supplied by `run::download_config`) is 64; this struct's
    /// `Default` is 16 and is only used by tests.
    pub pipeline_depth: u32,
    /// Concurrent source peers per download.
    pub max_sources: u32,
    /// Drop a source that sends nothing for this long (millis).
    pub snub_timeout_millis: u64,
    /// How long a playable-window chunk of the now-playing file may sit
    /// requested-but-undelivered before it turns *urgent* and gets
    /// endgame semantics — duplicated to other sources, first delivery
    /// wins (see `plan_requests`; only the now-playing file's window
    /// has a playback deadline, so only it ages into urgency). Aged
    /// from the chunk's **first** request, not its latest: a source whose
    /// stream keeps dying requeues and re-grabs its chunks with a fresh
    /// request each cycle, and an age measured from the latest request
    /// would never trip (the 2026-08-14 pinned-window regression).
    pub urgent_age_millis: u64,
    /// How long a partial preferred source (a seeder downloading from a
    /// slow interactive uploader) may go without verifying a new ed2k
    /// block or delivering chunks before fallback sources unlock. Sized
    /// for one 9.7 MB ed2k block on a slow home uplink (180s ≈ 430 Kbps).
    pub preferred_stall_timeout_millis: u64,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        DownloadConfig {
            pipeline_depth: 16,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            urgent_age_millis: 5_000,
            preferred_stall_timeout_millis: 180_000,
        }
    }
}

/// A candidate source peer for a download, carrying its preference tier
/// and whether it currently holds only a partial copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSource {
    /// The source peer.
    pub peer: PeerId,
    /// Preferred sources (e.g. a colocated `Role::Seeder`) are used
    /// exclusively while any preferred source is healthy and making
    /// progress; fallback sources (interactive peers on slow home
    /// uplinks) are held in reserve so a sole interactive holder uploads
    /// once (to the seeder) instead of once per viewer.
    pub preferred: bool,
    /// Whether this source is actively downloading (serving verified
    /// blocks incrementally) rather than holding a complete `Ready` copy.
    /// A partial source legitimately answers solicitation with an empty
    /// bitfield before its first ed2k block verifies.
    pub partial: bool,
}

impl DownloadSource {
    /// A complete (`Ready`) fallback source (interactive peer, or any
    /// unranked peer in tests).
    pub fn ready(peer: PeerId) -> Self {
        Self {
            peer,
            preferred: false,
            partial: false,
        }
    }

    /// A complete (`Ready`) preferred source (e.g. a `Role::Seeder`).
    pub fn preferred_ready(peer: PeerId) -> Self {
        Self {
            peer,
            preferred: true,
            partial: false,
        }
    }

    /// An actively downloading preferred source serving verified blocks
    /// incrementally (e.g. a `Role::Seeder` in `Downloading`).
    pub fn preferred_partial(peer: PeerId) -> Self {
        Self {
            peer,
            preferred: true,
            partial: true,
        }
    }
}

impl From<PeerId> for DownloadSource {
    fn from(peer: PeerId) -> Self {
        Self::ready(peer)
    }
}

/// Read-only view of an active download for partial-file serving
/// (seeder-relayed fanout).
pub struct PartialServeInfo {
    /// Partial file path on disk (assembles in place at the final cache
    /// path, so open serve streams survive completion without interruption).
    pub path: PathBuf,
    /// Expected total file size in bytes.
    pub size_bytes: u64,
    /// Validated per-block hashes, if already received from an upstream
    /// source.
    pub block_hashes: Option<Vec<Ed2kBlockHash>>,
    /// Shared verified-only bitfield, updated as ed2k blocks verify.
    /// Serve tasks check this before reading a chunk so unverified or
    /// sparse zero bytes are never served.
    pub verified: Arc<RwLock<Bitfield>>,
}

/// Counters for the efficiency metrics the sim tests assert on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferStats {
    /// Total ChunkData bytes received (useful + wasted).
    pub bytes_received: u64,
    /// Bytes of chunks we already had (duplicate deliveries, mostly from
    /// endgame races).
    pub bytes_duplicate: u64,
    /// Bytes belonging to blocks that failed verification and were
    /// re-fetched.
    pub bytes_refetched: u64,
    /// Chunks dropped from a snubbed source and requeued.
    pub chunks_requeued: u64,
}

impl TransferStats {
    /// Fraction of received bytes that did useful work, in basis points
    /// (10000 = every byte was useful and sent once). `file_size` is the
    /// download's size.
    pub fn goodput_bps(&self, file_size: u64) -> u32 {
        if self.bytes_received == 0 {
            return 10_000;
        }
        ((file_size.min(self.bytes_received)).saturating_mul(10_000) / self.bytes_received) as u32
    }

    /// Fraction of received bytes that were wasted (duplicate or
    /// re-fetched), in basis points.
    pub fn retransmit_bps(&self) -> u32 {
        if self.bytes_received == 0 {
            return 0;
        }
        (self
            .bytes_duplicate
            .saturating_add(self.bytes_refetched)
            .saturating_mul(10_000)
            / self.bytes_received) as u32
    }
}

/// What the coordinator wants the actor to do.
#[derive(Debug, PartialEq, Eq)]
pub enum DownloadAction {
    /// Relay a peer message.
    Send {
        /// Destination peer.
        to: PeerId,
        /// The message.
        message: PeerMessage,
    },
    /// Close any open (or pending) data stream to `to` for `file`.
    /// Emitted when a source is snubbed, removed, denied, or demoted
    /// (e.g. a preferred seeder took over from an interactive fallback):
    /// closing the stream triggers QUIC `STOP_SENDING`, halting the
    /// server pump and uploader `serve_transfer` instead of letting up
    /// to 16 MiB of QUIC-buffered chunks drain out behind a `Cancel`.
    CloseStream {
        /// The source whose stream to close.
        to: PeerId,
        /// The file.
        file: Ed2kHash,
    },
    /// One or more ed2k blocks just verified on `file` (or block hashes
    /// first validated, making the partial servable). Carries the
    /// current verified-only bitfield so the file actor can answer
    /// waiting subscribers and push incremental `FileAvailability`
    /// updates to peers pulling through us.
    BlocksVerified {
        /// The file.
        file: Ed2kHash,
        /// Chunks belonging to verified blocks.
        bitfield: Bitfield,
    },
    /// The download's verified progress or playability changed. Becomes a
    /// `Downloading` / `DownloadingPlayable` availability write upstream
    /// (progress-only changes throttled; a `playable` flip written at
    /// once — it gates the whole group).
    Progress {
        /// The file.
        file: Ed2kHash,
        /// Verified fraction, basis points.
        progress_bps: u16,
        /// Whether the 20% window ahead of the playback anchor is fully
        /// verified ([`ChunkStore::playable_from`]).
        playable: bool,
    },
    /// The file finished and verified at `path`.
    Complete {
        /// The file.
        file: Ed2kHash,
        /// Where the complete file is.
        path: PathBuf,
        /// The validated per-block hashes, so the finished file can
        /// re-serve them (and they can be cached) without re-hashing.
        block_hashes: Vec<Ed2kBlockHash>,
    },
    /// The download was abandoned (e.g. no source could supply valid
    /// block hashes).
    Abandon {
        /// The file.
        file: Ed2kHash,
        /// Why.
        reason: String,
    },
}

/// State for fetching block hashes (needed before any chunk can verify).
enum BlockHashes {
    /// Not yet validated. Block hashes are solicited per-source (see
    /// [`Source::solicited`]) -- a `BlockHashRequest` is answered with both
    /// the per-block hashes and the source's bitfield -- so the lone
    /// asked-peer tracking that used to live here is gone.
    Pending,
    /// Validated against the file's root.
    Have(Vec<Ed2kBlockHash>),
}

struct Source {
    /// Whether this source is in the preferred tier (e.g. a colocated
    /// `Role::Seeder`). Preferred sources are used exclusively while
    /// healthy and progressing, keeping slow interactive uploaders out of
    /// the transfer path.
    preferred: bool,
    /// Whether this source is still downloading (serving verified blocks
    /// incrementally) rather than holding a complete `Ready` copy.
    partial: bool,
    /// What the source advertised it has.
    bitfield: Bitfield,
    /// Whether this source has answered solicitation with a
    /// `FileAvailability` bitfield (even an all-zero one from a partial
    /// seeder that hasn't verified block 0 yet). Distinguished from
    /// `bitfield.count_ones() > 0` so a 0%-so-far partial seeder is not
    /// mistaken for a silent source.
    bitfield_received: bool,
    /// Shared-clock millis when `bitfield.count_ones()` last grew (or
    /// when the source was added). Drives partial-preferred stall
    /// fallback (`DownloadConfig::preferred_stall_timeout_millis`).
    last_bitfield_growth: u64,
    /// Chunks we've requested and are awaiting from this source.
    in_flight: HashSet<u32>,
    /// Shared-clock millis of the last byte (or the request that armed
    /// the snub clock). Drives snub detection.
    last_progress: u64,
    /// Whether we've sent this source a `BlockHashRequest` (which doubles
    /// as a bitfield solicitation). Set once per source; a source dropped
    /// on departure is re-added fresh by `set_sources` and re-solicited.
    solicited: bool,
    /// Whether this source has answered our `BlockHashRequest` with a
    /// `BlockHashes` reply (valid or not -- an invalid reply drops the
    /// source outright via `on_block_hashes`, so this only ever stays
    /// observable as `true`). Tracked separately from the bitfield: the
    /// two replies (`BlockHashes` and `FileAvailability`) are sent
    /// together by an honest peer but travel as two independent
    /// messages, so one can arrive without the other (a dropped
    /// connection mid-reply, or any peer that broadcasts availability on
    /// its own initiative). `snub`'s stall detection used to treat a
    /// non-empty bitfield alone as "this source has answered", which
    /// silently stopped re-soliciting a source that had advertised
    /// availability but never actually supplied block hashes -- if every
    /// present source hit that interleaving, the file stayed `Pending`
    /// forever with no chunk ever requested, despite present, honest,
    /// fully-advertising sources sitting right there.
    hashes_replied: bool,
    /// How many times `snub` has re-solicited this source with no reply.
    /// Capped at [`MAX_SOLICIT_ATTEMPTS`] -- a source that never answers a
    /// `BlockHashRequest` (e.g. a manual mapping to a different encode,
    /// which `serve_block_hashes` silently refuses under this file's
    /// identity by design) would otherwise be re-asked every snub timeout
    /// forever. Past the cap, `snub` backs off for
    /// [`GIVE_UP_COOLDOWN_MULTIPLIER`] timeouts before resetting the
    /// budget and trying again -- *not* a permanent drop. An earlier
    /// version removed the source outright once the cap was hit, relying
    /// on a later external `set_sources`/`start` call to "re-add it
    /// fresh"; nothing in this module guarantees such a call ever
    /// happens again (the file actor never calls `set_sources` directly,
    /// only `start` via a `SetDownloads` the session re-emits whenever
    /// its synced state view changes -- reliably frequent in an active
    /// session via e.g. playback-position churn, but never for a
    /// seeder-only download nobody is watching). A solitary or
    /// persistently-silent source could then be lost forever with no
    /// recovery path and no visible signal. Backing off in place removes
    /// that external dependency.
    solicit_attempts: u32,
    /// Consecutive snubs with no chunk landing in between. Drives
    /// [`snub_backoff`] so a snubbed source yields to healthy peers (and
    /// never immediately re-requests on the same tick or the next
    /// snapshot) before opening a fresh stream. Reset by any `ChunkData`.
    snub_count: u32,
    /// Data streams to this source lost in a row with no chunk landing
    /// in between. The first loss re-plans at once (a reset of a
    /// working stream); each further data-less loss pushes
    /// [`Self::retry_at`] out exponentially — see [`stream_backoff`].
    /// Reset by any `ChunkData` from the source.
    dead_streams: u32,
    /// Shared-clock millis before which no chunk may be requested from
    /// this source (bulk *or* urgent): a source whose streams keep
    /// dying at once — no transfer connection on the uploader's side,
    /// a blocked transfer port — would otherwise be re-asked in the
    /// same breath as each close, a hot loop through the server
    /// (2026-10-14: ~10k round trips a second, for an hour).
    retry_at: u64,
}

/// Retry delay after the `losses`-th data-less stream loss in a row:
/// none for the first (one reset of a working stream re-plans at once),
/// then 1s doubling, capped at 30s — a source that can never open a
/// stream settles at one attempt per 30s.
fn stream_backoff(losses: u32) -> u64 {
    const BASE_MILLIS: u64 = 1_000;
    const CAP_MILLIS: u64 = 30_000;
    match losses {
        0 | 1 => 0,
        n => BASE_MILLIS
            .saturating_mul(1u64 << (n - 2).min(16))
            .min(CAP_MILLIS),
    }
}

/// Retry delay after the `snubs`-th consecutive snub without a chunk
/// landing: always nonzero (so `plan_all` on the same tick hands the
/// requeued work to healthy peers instead of immediately re-asking the
/// just-snubbed source), scaling from `timeout / 30` (1s at the 30s
/// production timeout) doubling up to `timeout` (30s).
fn snub_backoff(snubs: u32, timeout: u64) -> u64 {
    if snubs == 0 {
        return 0;
    }
    let base = (timeout / 30).max(1);
    base.saturating_mul(1u64 << (snubs - 1).min(16))
        .min(timeout.max(1))
}

/// How many silent `BlockHashRequest` re-solicitations a source gets before
/// `snub` backs off (see [`Source::solicit_attempts`]).
const MAX_SOLICIT_ATTEMPTS: u32 = 3;

/// How many extra snub timeouts a source that hit [`MAX_SOLICIT_ATTEMPTS`]
/// waits before its budget resets and solicitation resumes.
const GIVE_UP_COOLDOWN_MULTIPLIER: u32 = 10;

struct Download {
    store: ChunkStore,
    root: Ed2kHash,
    size_bytes: u64,
    block_hashes: BlockHashes,
    sources: HashMap<PeerId, Source>,
    /// Peers that answered a solicitation with [`PeerMessage::CannotServe`]:
    /// they advertise the file but *know* they can never serve it under
    /// this identity (a manual mapping to a different encode). Excluded
    /// from `set_sources` re-adds for as long as the advert that earned
    /// the denial persists — the session re-offers every synced-Ready
    /// holder on each refresh, and without this the denied holder would
    /// be re-added and re-solicited forever. The denial is *not* for the
    /// download's lifetime: a peer that drops out of the offered set had
    /// its Ready retracted (or left), and its next offer is a fresh
    /// claim — `set_sources` forgives it then (2026-08-20 review: a
    /// lifetime denial latched onto holders that merely hadn't
    /// re-registered their files yet, gating the group when the denied
    /// peer was the only holder).
    denied: HashSet<PeerId>,
    /// Chunk index playback is at (sequential-window anchor).
    play_chunk: u32,
    /// Shared-clock millis at which each chunk was *first* committed to
    /// a source, feeding the urgency check in `plan_requests`. First,
    /// not latest: a requeue-and-reassign cycle (a source whose stream
    /// keeps dying) issues a fresh request each pass, and a latest-stamp
    /// age would reset every cycle and never trip. Entries are never
    /// cleared while the download lives — for a delivered chunk the
    /// stamp is moot, and for a chunk re-needed after a block-hash
    /// mismatch the stale stamp means a playable-window re-fetch goes
    /// urgent immediately, which is the priority it deserves. Stale
    /// stamps on a file nobody is watching are harmless: window-age
    /// urgency applies only to the now-playing file
    /// ([`Downloads::now_playing`]), so a skipped-away file's aged
    /// stamps never resurrect its window as urgent.
    first_requested: HashMap<u32, u64>,
    stats: TransferStats,
    /// Shared verified-only bitfield for partial-file serving; updated
    /// whenever [`ChunkStore::verify`] verifies a new block.
    verified_bitfield: Arc<RwLock<Bitfield>>,
    /// Last reported progress (`None` until the first report after
    /// block hashes validate, so `0%` is announced as soon as a download
    /// actually begins pulling and a seeder becomes discoverable as a
    /// partial source right away).
    last_progress_bps: Option<u16>,
    /// Last reported [`ChunkStore::playable_from`] verdict, so a flip is
    /// reported even when the progress figure did not move (an anchor
    /// change alone can flip it).
    last_playable: bool,
}

/// The download manager: zero or more active downloads.
pub struct Downloads {
    config: DownloadConfig,
    files: HashMap<Ed2kHash, Download>,
    /// Cross-file fill order (hash → rank), from
    /// [`Downloads::set_priority`]. Files not in the map rank last, by
    /// hash — deterministic even before the first priority arrives.
    priority: HashMap<Ed2kHash, usize>,
    /// The file the group is positioned in (from
    /// [`Downloads::set_priority`], alongside the ranking it anchors):
    /// the one file with a playback deadline, and therefore the only
    /// file whose playable-window chunks may turn *urgent* by age (see
    /// `plan_requests`). Endgame urgency is unconditional — every file
    /// has a completion deadline once its remainder fits one pipeline.
    /// `None` while nothing is playing (and always for a seeder, which
    /// plays nothing): no window has a deadline then.
    now_playing: Option<Ed2kHash>,
}

/// Sequential window ahead of playback: the chunk store's playable
/// window (1/5 = 20%), shared so the scheduler always fetches exactly
/// the range whose absence gates playback.
const SEQUENTIAL_WINDOW_FRAC: u32 = crate::chunkstore::PLAYABLE_WINDOW_FRAC;

/// Active-download count that triggers a one-shot warning on the way up
/// (see [`Downloads::start`]).
const MANY_DOWNLOADS_WARN: usize = 128;

impl Downloads {
    /// A manager with the given tunables.
    pub fn new(config: DownloadConfig) -> Self {
        Downloads {
            config,
            files: HashMap::new(),
            priority: HashMap::new(),
            now_playing: None,
        }
    }

    /// Set the cross-file fill order (the session's anchored playlist
    /// ranking; hashes the manager doesn't hold are harmless) and the
    /// now-playing file the ranking is anchored at — the one file whose
    /// playable window has a deadline, so the only one eligible for
    /// window-age urgency (`None` when nothing is playing). Takes
    /// effect on the next refill — deliberately no replan and no
    /// cancels here: the ≤250ms tick (or the next chunk event)
    /// re-targets the budget toward the new front, and at most one
    /// pipeline per source of stale requests drains out.
    pub fn set_priority(&mut self, order: Vec<Ed2kHash>, now_playing: Option<Ed2kHash>) {
        self.priority = order.into_iter().enumerate().map(|(i, h)| (h, i)).collect();
        self.now_playing = now_playing;
    }

    /// Active downloads in fill order: `(rank, hash)`, unranked files
    /// last. Deterministic (reproducible plans), unlike the raw
    /// `HashMap` key order.
    fn priority_ordered_files(&self) -> Vec<Ed2kHash> {
        let mut files: Vec<Ed2kHash> = self.files.keys().copied().collect();
        files.sort_by_key(|h| (self.priority.get(h).copied().unwrap_or(usize::MAX), *h));
        files
    }

    /// Whether a download for `file` is active.
    pub fn is_active(&self, file: &Ed2kHash) -> bool {
        self.files.contains_key(file)
    }

    /// Every active download's file.
    pub fn active_files(&self) -> Vec<Ed2kHash> {
        self.files.keys().copied().collect()
    }

    /// Transfer counters for `file` (tests / progress display).
    pub fn stats(&self, file: &Ed2kHash) -> Option<TransferStats> {
        self.files.get(file).map(|d| d.stats)
    }

    /// Read-only view of an active download for partial-file serving
    /// (seeder-relayed fanout): exposes its backing path, expected size,
    /// validated block hashes (once received), and shared verified-only
    /// bitfield.
    pub fn partial_serve_info(&self, file: &Ed2kHash) -> Option<PartialServeInfo> {
        let d = self.files.get(file)?;
        let block_hashes = match &d.block_hashes {
            BlockHashes::Have(hashes) => Some(hashes.clone()),
            BlockHashes::Pending => None,
        };
        Some(PartialServeInfo {
            path: d.store.path().to_path_buf(),
            size_bytes: d.size_bytes,
            block_hashes,
            verified: Arc::clone(&d.verified_bitfield),
        })
    }

    /// Diagnostic snapshot of per-source in-flight chunks for `file`,
    /// sorted for stable output. Read-only; exists so the property
    /// harness (`tests/download_props.rs`) can print the scheduler's
    /// side of a budget-bound violation next to its own mirror —
    /// telling a real overshoot apart from a harness desync is
    /// otherwise guesswork.
    pub fn debug_in_flight(&self, file: &Ed2kHash) -> Vec<(String, Vec<u32>)> {
        let Some(d) = self.files.get(file) else {
            return vec![];
        };
        let mut out: Vec<(String, Vec<u32>)> = d
            .sources
            .iter()
            .map(|(p, s)| {
                let mut v: Vec<u32> = s.in_flight.iter().copied().collect();
                v.sort_unstable();
                (p.to_string(), v)
            })
            .collect();
        out.sort();
        out
    }

    /// Begin downloading `file` (size + root from the playlist entry)
    /// into `path`, pulling from `sources`. Idempotent: re-calling
    /// updates the source set and playback anchor.
    // The args are a coherent "start this download" bundle; and the
    // fallible ChunkStore::open before insert doesn't fit the entry API.
    #[allow(clippy::too_many_arguments, clippy::map_entry)]
    pub fn start(
        &mut self,
        file: Ed2kHash,
        size_bytes: u64,
        root: Ed2kHash,
        path: PathBuf,
        sources: impl IntoIterator<Item = impl Into<DownloadSource>>,
        play_chunk: u32,
        now: u64,
    ) -> Vec<DownloadAction> {
        if !self.files.contains_key(&file) {
            let store = match ChunkStore::open(&path, size_bytes) {
                Ok(store) => store,
                Err(e) => {
                    return vec![DownloadAction::Abandon {
                        file,
                        reason: format!("opening download file: {e}"),
                    }];
                }
            };
            let verified_bitfield = Arc::new(RwLock::new(store.available()));
            self.files.insert(
                file,
                Download {
                    store,
                    root,
                    size_bytes,
                    block_hashes: BlockHashes::Pending,
                    sources: HashMap::new(),
                    denied: HashSet::new(),
                    play_chunk,
                    first_requested: HashMap::new(),
                    stats: TransferStats::default(),
                    verified_bitfield,
                    last_progress_bps: None,
                    last_playable: false,
                },
            );
            // Each active download holds an open fd and a sparse partial.
            // A whole-playlist want-set can legitimately get large (the
            // startup rlimit raise covers the fds); leave a breadcrumb in
            // case disk or fd pressure shows up later.
            if self.files.len() == MANY_DOWNLOADS_WARN {
                tracing::warn!(
                    active = self.files.len(),
                    "many concurrent downloads active (each holds an open file and a partial)"
                );
            }
        }
        self.set_sources(file, sources, play_chunk, now)
    }

    /// Update which peers we may pull `file` from (presence/availability
    /// changed) and the playback anchor.
    pub fn set_sources(
        &mut self,
        file: Ed2kHash,
        sources: impl IntoIterator<Item = impl Into<DownloadSource>>,
        play_chunk: u32,
        now: u64,
    ) -> Vec<DownloadAction> {
        let Some(d) = self.files.get_mut(&file) else {
            return vec![];
        };
        d.play_chunk = play_chunk;
        let offered: Vec<DownloadSource> = sources.into_iter().map(Into::into).collect();
        let keep: HashSet<PeerId> = offered.iter().map(|s| s.peer.clone()).collect();
        // Drop sources no longer present, closing any open data stream so
        // a returning peer never inherits a stale stream.
        let mut actions = Vec::new();
        let removed: Vec<PeerId> = d
            .sources
            .keys()
            .filter(|peer| !keep.contains(*peer))
            .cloned()
            .collect();
        for peer in removed {
            d.sources.remove(&peer);
            actions.push(DownloadAction::CloseStream { to: peer, file });
        }
        // A denial lives exactly as long as the advert that earned it:
        // the offer set is "Present + usable", so a denied peer missing
        // from it has had its advert retracted (or has left) — the next
        // offer is a fresh claim (a re-resolved copy), not the stale
        // advert we denied. Forgive it; if the fresh claim is still wrong
        // the peer answers CannotServe again and is re-denied (one
        // round-trip per reappearance, self-limiting). While the advert
        // persists unbroken, the denial holds — the case it exists for.
        d.denied.retain(|peer| keep.contains(peer));
        // Add new sources with an empty bitfield (they'll advertise);
        // update tier/partial status on existing ones. A denied peer
        // (replied CannotServe) is never re-added.
        for src_info in offered {
            if d.denied.contains(&src_info.peer) {
                continue;
            }
            match d.sources.get_mut(&src_info.peer) {
                Some(existing) => {
                    existing.preferred = src_info.preferred;
                    if existing.partial && !src_info.partial {
                        // Source transitioned Downloading -> Ready: if we
                        // haven't seen a complete bitfield yet (e.g. a
                        // dropped final push), re-solicit its full bitfield.
                        existing.partial = false;
                        if !existing.bitfield.is_complete() {
                            existing.solicited = false;
                            existing.bitfield_received = false;
                        }
                    } else {
                        existing.partial = src_info.partial;
                    }
                }
                None => {
                    d.sources.insert(
                        src_info.peer,
                        Source {
                            preferred: src_info.preferred,
                            partial: src_info.partial,
                            bitfield: Bitfield::new(chunk_count(d.size_bytes)),
                            bitfield_received: false,
                            last_bitfield_growth: now,
                            in_flight: HashSet::new(),
                            last_progress: now,
                            solicited: false,
                            hashes_replied: false,
                            solicit_attempts: 0,
                            snub_count: 0,
                            dead_streams: 0,
                            retry_at: 0,
                        },
                    );
                }
            }
        }
        actions.extend(self.progress_and_refill(file, now));
        actions
    }

    /// Stop downloading `file`: drop its state and tell every source to
    /// forget the chunks still in flight with it. Used when a local copy
    /// turns up through another channel (library scan / resolve) — the
    /// peers no longer need to relay us the rest.
    pub fn cancel(&mut self, file: &Ed2kHash) -> Vec<DownloadAction> {
        let Some(d) = self.files.remove(file) else {
            return vec![];
        };
        let mut actions = Vec::new();
        for (peer, src) in d.sources {
            if src.in_flight.is_empty() {
                continue;
            }
            let mut chunks: Vec<u32> = src.in_flight.into_iter().collect();
            chunks.sort_unstable();
            actions.push(DownloadAction::Send {
                to: peer,
                message: PeerMessage::Cancel {
                    file: *file,
                    chunks,
                },
            });
        }
        actions
    }

    /// Handle a relayed peer message addressed to a download.
    pub fn on_peer_message(
        &mut self,
        from: PeerId,
        message: PeerMessage,
        now: u64,
    ) -> Vec<DownloadAction> {
        match message {
            PeerMessage::FileAvailability { file, bitfield } => {
                let Some(d) = self.files.get_mut(&file) else {
                    return vec![];
                };
                if !bitfield.is_valid_for(chunk_count(d.size_bytes)) {
                    tracing::warn!(%from, "invalid bitfield; ignoring");
                    return vec![];
                }
                if let Some(src) = d.sources.get_mut(&from) {
                    let prev_ones = src.bitfield.count_ones();
                    let new_ones = bitfield.count_ones();
                    src.bitfield = bitfield;
                    src.bitfield_received = true;
                    src.solicit_attempts = 0;
                    if new_ones > prev_ones {
                        src.last_bitfield_growth = now;
                    }
                }
                self.progress_and_refill(file, now)
            }
            PeerMessage::BlockHashes { file, hashes } => {
                self.on_block_hashes(file, from, hashes, now)
            }
            PeerMessage::CannotServe { file } => {
                let Some(d) = self.files.get_mut(&file) else {
                    return vec![];
                };
                // A definitive "never" from the holder (a manual mapping
                // to a different encode): drop it and never re-add it for
                // this download, unlike a snub (which is a *maybe* and
                // retries after a cooldown).
                tracing::info!(%from, %file, "source says it can never serve; denying it");
                d.sources.remove(&from);
                d.denied.insert(from.clone());
                let mut actions = vec![DownloadAction::CloseStream { to: from, file }];
                actions.extend(self.progress_and_refill(file, now));
                actions
            }
            PeerMessage::ChunkData { file, index, data } => {
                self.on_chunk_data(file, from, index, data, now)
            }
            // Serve-side messages are handled by the file actor, not here.
            PeerMessage::BlockHashRequest { .. }
            | PeerMessage::ChunkRequest { .. }
            | PeerMessage::Cancel { .. } => vec![],
        }
    }

    /// The data stream carrying `peer`'s transfer died (closed or
    /// reset). The proposal treats this as the same signal as a snub —
    /// "a closed/reset stream is the same signal" — so the source's
    /// in-flight chunks requeue and re-plan **immediately** instead of
    /// sitting dead until the 30s snub. Unlike a snub the *source* is
    /// kept: the stream, not the peer, failed, and the next request
    /// toward it simply opens a fresh one (network-design.md, Transfer
    /// Resumption). Its snub clock re-arms and its solicited flag
    /// clears, so a source that lost its stream before answering is
    /// re-solicited too.
    pub fn on_source_stream_lost(
        &mut self,
        file: Ed2kHash,
        peer: &PeerId,
        now: u64,
    ) -> Vec<DownloadAction> {
        self.requeue_source(file, peer, now);
        self.progress_and_refill(file, now)
    }

    /// The requeue half of [`Self::on_source_stream_lost`], without the
    /// immediate re-plan — the caller's next tick re-plans instead.
    /// Used when the failure is the local link's (a stream *open* the
    /// network actor answered with failure): an immediate re-plan would
    /// re-ask the link in the same breath and spin through the failure
    /// loop; the download tick paces the retry.
    pub fn requeue_source(&mut self, file: Ed2kHash, peer: &PeerId, now: u64) {
        let Some(d) = self.files.get_mut(&file) else {
            return;
        };
        let Some(src) = d.sources.get_mut(peer) else {
            return;
        };
        let chunks = drain_in_flight(src, &mut d.stats);
        if !chunks.is_empty() {
            tracing::debug!(
                %peer,
                requeued = chunks.len(),
                "data stream lost; requeueing its in-flight chunks"
            );
        }
        // The stream died, not the peer: keep the source, but clear its
        // solicited latch (a reply lost with the stream must be
        // re-asked) and re-arm its snub clock like a fresh request.
        src.solicited = false;
        src.last_progress = now;
        // A stream that keeps dying before anything lands backs off
        // (see `Source::retry_at`); the requeued chunks go to other
        // sources meanwhile.
        src.dead_streams = src.dead_streams.saturating_add(1);
        let backoff = stream_backoff(src.dead_streams);
        src.retry_at = now.saturating_add(backoff);
        if backoff > 0 {
            tracing::debug!(
                %peer,
                losses = src.dead_streams,
                backoff_ms = backoff,
                "data streams keep dying before delivering; backing off the source"
            );
        }
    }

    /// Periodic tick: snub silent sources, re-ask for block hashes if
    /// stuck, and refill pipelines. The tick is also the **urgent
    /// sweep**: the one refill that plans deadline-gated work for files
    /// whose sources have no bulk budget left (see [`Self::plan_all`]) —
    /// urgency ages at the `urgent_age` (seconds) scale, so the ≤250ms
    /// tick cadence adds no meaningful latency to it.
    pub fn tick(&mut self, now: u64) -> Vec<DownloadAction> {
        let files = self.priority_ordered_files();
        let mut actions = Vec::new();
        for file in files {
            actions.extend(self.snub(file, now));
            actions.extend(self.progress_and_solicit(file));
        }
        actions.extend(self.plan_all(now, true));
        actions
    }

    fn on_block_hashes(
        &mut self,
        file: Ed2kHash,
        from: PeerId,
        hashes: Vec<Ed2kBlockHash>,
        now: u64,
    ) -> Vec<DownloadAction> {
        let Some(d) = self.files.get_mut(&file) else {
            return vec![];
        };
        if matches!(d.block_hashes, BlockHashes::Have(_)) {
            return vec![]; // already have them
        }
        if !d.store.block_hashes_match(d.root, &hashes) {
            tracing::warn!(%from, "block hashes don't match the file root; dropping source");
            // The source's block hashes disagree with the file root, so it
            // holds a *different* file: it can supply neither valid hashes
            // nor valid chunks (its advertised bitfield is bogus). Drop it
            // exactly like a snubbed source -- avoiding it, discarding its
            // bitfield so it is never picked for chunks, and freeing its
            // slot -- then re-solicit so a *different* source supplies the
            // hashes. (If it is still a synced Ready candidate, `set_sources`
            // re-adds it fresh next round, just as for a snub: an honest peer
            // that transiently erred gets another chance, while a
            // persistently-broken one self-limits to one ask per refresh and
            // never blocks a good source from completing the download.)
            d.sources.remove(&from);
            let mut actions = vec![DownloadAction::CloseStream { to: from, file }];
            actions.extend(self.progress_and_refill(file, now));
            return actions;
        }
        tracing::debug!(blocks = hashes.len(), "block hashes validated");
        d.block_hashes = BlockHashes::Have(hashes);
        if let Some(src) = d.sources.get_mut(&from) {
            src.hashes_replied = true;
        }
        // A resume may already have chunks on disk: verify now.
        self.verify_and_collect(file);
        let mut actions = Vec::new();
        if let Some(d) = self.files.get(&file) {
            // Notify the file actor so any peer waiting on our partial
            // block hashes / bitfield is answered immediately.
            actions.push(DownloadAction::BlocksVerified {
                file,
                bitfield: d.store.available(),
            });
        }
        actions.extend(self.progress_and_refill(file, now));
        actions
    }

    fn on_chunk_data(
        &mut self,
        file: Ed2kHash,
        from: PeerId,
        index: u32,
        data: Vec<u8>,
        now: u64,
    ) -> Vec<DownloadAction> {
        let Some(d) = self.files.get_mut(&file) else {
            return vec![];
        };
        d.stats.bytes_received += data.len() as u64;
        // The source delivered: reset its snub clock and clear the
        // request.
        if let Some(src) = d.sources.get_mut(&from) {
            src.last_progress = now;
            src.in_flight.remove(&index);
            src.dead_streams = 0;
            src.snub_count = 0;
            src.retry_at = 0;
        }
        // Already have it (an endgame duplicate, or a late arrival):
        // discard, and Cancel it at any other source we asked.
        if d.store.is_written(index) {
            d.stats.bytes_duplicate += data.len() as u64;
            return self.cancel_elsewhere(file, index, &from);
        }
        if let Err(e) = d.store.write_chunk(index, &data) {
            tracing::warn!(index, "writing chunk: {e}");
            return vec![];
        }
        let mut actions = self.cancel_elsewhere(file, index, &from);
        if self.verify_and_collect(file) > 0
            && let Some(d) = self.files.get(&file)
        {
            actions.push(DownloadAction::BlocksVerified {
                file,
                bitfield: d.store.available(),
            });
        }
        actions.extend(self.progress_and_refill(file, now));
        actions
    }

    /// In endgame a chunk may be requested from several sources; once it
    /// arrives, Cancel the others.
    fn cancel_elsewhere(
        &mut self,
        file: Ed2kHash,
        index: u32,
        arrived_from: &PeerId,
    ) -> Vec<DownloadAction> {
        let Some(d) = self.files.get_mut(&file) else {
            return vec![];
        };
        let mut actions = Vec::new();
        for (peer, src) in d.sources.iter_mut() {
            if peer != arrived_from && src.in_flight.remove(&index) {
                actions.push(DownloadAction::Send {
                    to: peer.clone(),
                    message: PeerMessage::Cancel {
                        file,
                        chunks: vec![index],
                    },
                });
            }
        }
        actions
    }

    /// Verify any newly-complete blocks; account re-fetched bytes and
    /// refresh the shared partial-serve bitfield. Returns the number of
    /// newly verified blocks.
    fn verify_and_collect(&mut self, file: Ed2kHash) -> u32 {
        let Some(d) = self.files.get_mut(&file) else {
            return 0;
        };
        let BlockHashes::Have(hashes) = &d.block_hashes else {
            return 0;
        };
        match d.store.verify(hashes) {
            Ok(summary) => {
                // A mismatched block's chunks were cleared; count their
                // bytes as wasted (they'll be re-fetched).
                for &block in &summary.mismatched {
                    d.stats.bytes_refetched += d.store.block_size(block);
                }
                if summary.newly_verified > 0 {
                    let available = d.store.available();
                    if let Ok(mut guard) = d.verified_bitfield.write() {
                        *guard = available;
                    }
                }
                summary.newly_verified
            }
            Err(e) => {
                tracing::error!("verify: {e}");
                0
            }
        }
    }

    /// Snub sources silent past the timeout: close their data stream
    /// (sending QUIC `STOP_SENDING` instead of leaving up to 16 MiB
    /// buffered in the uploader's send window behind a no-op `Cancel`),
    /// requeue their in-flight chunks, and back them off in place so
    /// healthy sources take over rather than the next snapshot
    /// immediately re-adding and re-asking them. Also re-solicits
    /// sources silent at the block-hash / availability stage.
    fn snub(&mut self, file: Ed2kHash, now: u64) -> Vec<DownloadAction> {
        let Some(d) = self.files.get_mut(&file) else {
            return vec![];
        };
        let timeout = self.config.snub_timeout_millis;
        let mut actions = Vec::new();
        let snubbed: Vec<PeerId> = d
            .sources
            .iter()
            .filter(|(_, s)| {
                !s.in_flight.is_empty() && now.saturating_sub(s.last_progress) >= timeout
            })
            .map(|(p, _)| p.clone())
            .collect();
        for peer in snubbed {
            if let Some(src) = d.sources.get_mut(&peer) {
                let chunks = drain_in_flight(src, &mut d.stats);
                src.snub_count = src.snub_count.saturating_add(1);
                let backoff = snub_backoff(src.snub_count, timeout);
                src.retry_at = now.saturating_add(backoff);
                src.last_progress = now;
                tracing::debug!(
                    %peer,
                    requeued = chunks.len(),
                    snubs = src.snub_count,
                    backoff_ms = backoff,
                    "snubbing silent source; closing its data stream"
                );
                actions.push(DownloadAction::CloseStream { to: peer, file });
            }
        }
        let need_hashes = matches!(d.block_hashes, BlockHashes::Pending);
        for (peer, src) in d.sources.iter_mut() {
            let still_missing_something =
                !src.bitfield_received || (need_hashes && !src.hashes_replied);
            if !(src.solicited && src.in_flight.is_empty() && still_missing_something) {
                continue;
            }
            let elapsed = now.saturating_sub(src.last_progress);
            if src.solicit_attempts >= MAX_SOLICIT_ATTEMPTS {
                if elapsed < timeout.saturating_mul(GIVE_UP_COOLDOWN_MULTIPLIER as u64) {
                    continue;
                }
                tracing::debug!(%peer, "cooldown elapsed; resuming solicitation of a long-silent source");
                src.solicit_attempts = 0;
            } else if elapsed < timeout {
                continue;
            } else {
                tracing::debug!(%peer, attempt = src.solicit_attempts + 1, "re-soliciting block hashes from a stalled source");
            }
            // Re-arm the clock so the next re-ask is another timeout (or
            // cooldown) away, not every tick.
            src.last_progress = now;
            src.solicit_attempts += 1;
            actions.push(DownloadAction::Send {
                to: peer.clone(),
                message: PeerMessage::BlockHashRequest { file },
            });
        }
        actions
    }

    /// Per-file bookkeeping (completion, solicitation, progress emit)
    /// followed by a **global** refill. The refill must be global:
    /// budget freed by this file's event has to flow to the
    /// highest-priority file that can use it — a per-file refill would
    /// hand every freed slot straight back to whichever file's chunk
    /// just landed, and a demoted file would keep its whole pipeline
    /// forever.
    fn progress_and_refill(&mut self, file: Ed2kHash, now: u64) -> Vec<DownloadAction> {
        let mut actions = self.progress_and_solicit(file);
        actions.extend(self.plan_all(now, false));
        actions
    }

    /// Emit a progress action if the verified fraction changed, handle
    /// completion, and solicit block hashes — everything per-file
    /// *except* planning chunk requests (that's [`Self::plan_all`]).
    fn progress_and_solicit(&mut self, file: Ed2kHash) -> Vec<DownloadAction> {
        let mut actions = Vec::new();
        let Some(d) = self.files.get_mut(&file) else {
            return actions;
        };

        // Complete?
        if d.store.is_complete() {
            let path = d.store.path().to_path_buf();
            let block_hashes = match &d.block_hashes {
                BlockHashes::Have(hashes) => hashes.clone(),
                BlockHashes::Pending => Vec::new(),
            };
            self.files.remove(&file);
            actions.push(DownloadAction::Complete {
                file,
                path,
                block_hashes,
            });
            return actions;
        }

        // Solicit block hashes + availability from *every* source we
        // haven't asked yet. A `BlockHashRequest` is answered (by
        // `file::serve_block_hashes`) with both the per-block hashes AND the
        // source's `FileAvailability` bitfield, so one request doubles as a
        // bitfield solicitation -- no new wire message needed. Asking all
        // sources (not just one) is what makes the transfer multi-source,
        // and re-asking a source that joins after we already `Have` the
        // hashes (empty bitfield, not yet solicited) is what lets a
        // surviving source take over when the one that supplied the hashes
        // departs -- otherwise the download wedges permanently. Sources
        // come from synced Ready peers (complete holders), so an empty
        // bitfield means "hasn't advertised yet", never "has nothing".
        for (peer, src) in d.sources.iter_mut() {
            if !src.solicited && !src.bitfield_received {
                src.solicited = true;
                actions.push(DownloadAction::Send {
                    to: peer.clone(),
                    message: PeerMessage::BlockHashRequest { file },
                });
            }
        }

        // No chunk can verify without validated block hashes.
        if matches!(d.block_hashes, BlockHashes::Pending) {
            return actions;
        }

        // Progress write on change — of the verified fraction *or* of
        // playability (the anchor from `set_sources` moves between
        // verify passes, so either can change alone). The first report
        // after block-hash validation announces `0%` so seeders become
        // discoverable as partial sources right away.
        let bps = d.store.progress_bps();
        let playable = d.store.playable_from(d.play_chunk);
        if d.last_progress_bps != Some(bps) || playable != d.last_playable {
            d.last_progress_bps = Some(bps);
            d.last_playable = playable;
            actions.push(DownloadAction::Progress {
                file,
                progress_bps: bps,
                playable,
            });
        }

        actions
    }

    /// Refill request pipelines across **all** downloads, walking them
    /// in priority order against a shared per-source in-flight budget
    /// (`pipeline_depth` outstanding chunks per source, summed over
    /// files). The front of the order fills first; files behind it get
    /// leftovers — that is the whole cross-file policy.
    ///
    /// `urgent_sweep` (the tick) additionally plans files whose sources
    /// have no bulk budget left but that may hold deadline-gated work
    /// (a stalled playable-window chunk, or endgame — including a
    /// resumed partial that is near-complete from disk): urgent chunks
    /// ignore the budget just as they ignore the source cap. Event-
    /// driven refills skip those files — cheaply, without touching
    /// their chunk stores — because urgency ages in seconds and the
    /// next tick is ≤250ms away, while events arrive per-chunk.
    fn plan_all(&mut self, now: u64, urgent_sweep: bool) -> Vec<DownloadAction> {
        let depth = self.config.pipeline_depth as usize;
        let mut budget: HashMap<PeerId, usize> = HashMap::new();
        for d in self.files.values() {
            for (peer, src) in &d.sources {
                *budget.entry(peer.clone()).or_insert(0) += src.in_flight.len();
            }
        }
        let mut actions = Vec::new();
        for file in self.priority_ordered_files() {
            // Window-age urgency belongs to the one file with a
            // playback deadline (see `Downloads::now_playing`); a
            // skipped-away file's stale anchor and never-cleared
            // stamps must not resurrect its window as "urgent".
            let window_urgent = self.now_playing == Some(file);
            let Some(d) = self.files.get_mut(&file) else {
                continue;
            };
            if d.sources.is_empty() || matches!(d.block_hashes, BlockHashes::Pending) {
                continue;
            }
            let has_budget = d
                .sources
                .keys()
                .any(|p| budget.get(p).copied().unwrap_or(0) < depth);
            let has_demotable_fallback = d.sources.values().any(|s| s.preferred)
                && d.sources
                    .values()
                    .any(|s| !s.preferred && !s.in_flight.is_empty());
            if !has_budget && !has_demotable_fallback {
                if !urgent_sweep {
                    continue;
                }
                // Urgency is possible only if the now-playing file has
                // a chunk aged since its first request, or the
                // remainder is endgame-sized (the needed-count scan is
                // why this branch is tick-only). Otherwise the file is
                // parked: skip.
                let urgency_possible = (window_urgent && !d.first_requested.is_empty())
                    || d.store.needed_chunks().len() <= depth;
                if !urgency_possible {
                    continue;
                }
            }
            actions.extend(plan_requests(
                d,
                &self.config,
                file,
                window_urgent,
                now,
                &mut budget,
            ));
        }
        actions
    }
}

/// Drain a source's in-flight chunks back into the needed pool,
/// counting them as requeued. Shared by the snub and stream-lost paths
/// — the two "this source's outstanding work is not coming" signals.
fn drain_in_flight(src: &mut Source, stats: &mut TransferStats) -> Vec<u32> {
    let chunks: Vec<u32> = src.in_flight.drain().collect();
    stats.chunks_requeued += chunks.len() as u64;
    chunks
}

/// Decide which chunks to request from which sources to fill pipelines.
/// Pulled out as a free function over `&mut Download` so the ordering
/// policy is easy to follow and test.
///
/// A needed chunk is **urgent** when its absence gates a deadline:
///
/// - `window_urgent` (this is the now-playing file — the only file
///   whose playable window has a deadline) and it lies in the playable
///   window and was first committed to a source more than
///   `urgent_age_millis` ago without landing (a stalled or
///   repeatedly-failing source is sitting on it), or
/// - the whole remaining set fits in one pipeline — endgame, the special
///   case where the completion deadline gates everything left, for any
///   file.
///
/// Urgent chunks may be requested from several sources at once (the
/// `assigned` reservation, the `max_sources` cap, and the cross-file
/// `budget` don't apply); whichever delivers first wins and
/// `cancel_elsewhere` retracts the rest. Everything else is bulk mode:
/// single-assignment, window-first, then rarest-first, bounded by the
/// source's remaining budget. Duplication cost is bounded by the urgent
/// set — in bulk that's only window chunks a source has failed to
/// deliver for `urgent_age`, where the alternative is gated playback.
/// (Simultaneous endgames on several files can transiently overshoot a
/// source's pipeline by their urgent sets — bounded and accepted.)
///
/// `budget` is the shared per-source in-flight count across all files
/// (see [`Downloads::plan_all`]); every chunk committed here is added
/// to it, so a lower-priority file planned later in the same pass sees
/// this file's requests.
/// Whether at least one preferred source (e.g. a colocated seeder) is
/// healthy and should be used exclusively, holding fallback sources
/// (interactive peers on slow home uplinks) in reserve.
fn preferred_active(d: &Download, config: &DownloadConfig, now: u64, needed: &[u32]) -> bool {
    d.sources.values().any(|s| {
        if !s.preferred {
            return false;
        }
        // Backed off (snubbed or dying streams) or failed a solicitation
        // timeout (e.g. an older seeder that doesn't serve partials, or
        // a dead transfer link): let fallback take over.
        if now < s.retry_at || s.solicit_attempts > 0 {
            return false;
        }
        if !s.partial {
            return true;
        }
        // A partial preferred source stays active while it either still
        // holds verified chunks we need right now, or has grown/delivered
        // within `preferred_stall_timeout_millis`.
        let has_needed = needed.iter().any(|&c| s.bitfield.get(c));
        let last_activity = s.last_progress.max(s.last_bitfield_growth);
        has_needed || now.saturating_sub(last_activity) < config.preferred_stall_timeout_millis
    })
}

fn plan_requests(
    d: &mut Download,
    config: &DownloadConfig,
    file: Ed2kHash,
    window_urgent: bool,
    now: u64,
    budget: &mut HashMap<PeerId, usize>,
) -> Vec<DownloadAction> {
    let needed = d.store.needed_chunks();
    if needed.is_empty() {
        return vec![];
    }

    let mut actions = Vec::new();
    let prefer_only = preferred_active(d, config, now, &needed);
    if prefer_only {
        // A preferred source (seeder) is active: close any open stream to
        // fallback (interactive) peers and release their in-flight slots
        // so a sole interactive uploader stops transmitting immediately.
        let mut demoted: Vec<PeerId> = d
            .sources
            .iter()
            .filter(|(_, s)| !s.preferred && !s.in_flight.is_empty())
            .map(|(p, _)| p.clone())
            .collect();
        demoted.sort();
        for peer in demoted {
            if let Some(src) = d.sources.get_mut(&peer) {
                let drained = drain_in_flight(src, &mut d.stats);
                if let Some(used) = budget.get_mut(&peer) {
                    *used = used.saturating_sub(drained.len());
                }
                actions.push(DownloadAction::CloseStream { to: peer, file });
            }
        }
    }

    // Endgame once the remaining work fits in one global pipeline:
    // everything left is urgent.
    let endgame = (needed.len() as u32) <= config.pipeline_depth;

    let total_chunks = chunk_count(d.size_bytes);
    let window_end = d
        .play_chunk
        .saturating_add(total_chunks / SEQUENTIAL_WINDOW_FRAC + 1);
    // Playability is *block*-granular ([`ChunkStore::playable_from`]
    // verifies whole ed2k blocks), so the region that actually gates
    // playback is the window rounded out to block boundaries — a chunk
    // just past the window's edge, or behind the anchor but inside the
    // anchor's block, gates playback exactly as hard as one inside it.
    // Both the sequential-first ordering and the urgency check use the
    // aligned region, so what we fetch first, what we rescue, and what
    // unblocks playback cannot drift apart.
    let cpb = dessplay_core::net::CHUNKS_PER_BLOCK as u32;
    let gate_start = (d.play_chunk / cpb) * cpb;
    let gate_end = window_end.div_ceil(cpb).saturating_mul(cpb);
    let in_window = |c: u32| c >= gate_start && c < gate_end;

    let urgent: HashSet<u32> = needed
        .iter()
        .copied()
        .filter(|&c| {
            endgame
                || (window_urgent
                    && in_window(c)
                    && d.first_requested
                        .get(&c)
                        .is_some_and(|&t0| now.saturating_sub(t0) >= config.urgent_age_millis))
        })
        .collect();

    // Rarity: how many eligible sources advertise each needed chunk.
    let mut rarity: HashMap<u32, u32> = HashMap::new();
    for src in d.sources.values() {
        if prefer_only && !src.preferred {
            continue;
        }
        for &c in &needed {
            if src.bitfield.get(c) {
                *rarity.entry(c).or_insert(0) += 1;
            }
        }
    }

    // Chunks already in flight somewhere (bulk mode avoids duplicating).
    // Updated *within* the source loop as each chunk is committed, so two
    // sources planned in the same pass can't both grab the same chunk.
    let mut assigned: HashSet<u32> = d
        .sources
        .values()
        .flat_map(|s| s.in_flight.iter().copied())
        .collect();

    // Deterministic source order: preferred sources first, then peer id,
    // so preferred sources never lose a `max_sources` slot to fallbacks.
    let mut peers: Vec<PeerId> = d.sources.keys().cloned().collect();
    peers.sort_by(|a, b| {
        let ap = d.sources.get(a).is_some_and(|s| s.preferred);
        let bp = d.sources.get(b).is_some_and(|s| s.preferred);
        bp.cmp(&ap).then_with(|| a.cmp(b))
    });

    let active_cap = config.max_sources as usize;
    for (rank, peer) in peers.into_iter().enumerate() {
        // Cap concurrent sources (deterministic by id) for bulk work;
        // sources past the cap still serve urgent chunks — endgame has
        // always drained the tail from everyone, and per-chunk urgency
        // inherits that.
        let urgent_only = rank >= active_cap;
        let Some(src) = d.sources.get(&peer) else {
            continue;
        };
        if prefer_only && !src.preferred {
            continue;
        }
        // Backing off a source whose streams keep dying or that was
        // recently snubbed: nothing for it, not even urgent work.
        if now < src.retry_at {
            continue;
        }
        // Bulk slots come from the *shared* budget (this source's
        // in-flight across every file), so a source saturated by a
        // higher-priority file serves this one urgent chunks only.
        let slots = (config.pipeline_depth as usize)
            .saturating_sub(budget.get(&peer).copied().unwrap_or(0));
        // Candidate chunks this source has, that we still need, and that
        // we aren't already getting from this source. A chunk in flight
        // *elsewhere* is off-limits in bulk mode but fair game when
        // urgent — that duplication is the whole point.
        let mut candidates: Vec<u32> = needed
            .iter()
            .copied()
            .filter(|&c| {
                src.bitfield.get(c)
                    && !src.in_flight.contains(&c)
                    && if urgent.contains(&c) {
                        true
                    } else {
                        !urgent_only && !assigned.contains(&c)
                    }
            })
            .collect();
        // Order: urgent first (by index), then the sequential window (by
        // index), then rarest-first, ties by index.
        candidates.sort_by(|&a, &b| {
            let au = urgent.contains(&a);
            let bu = urgent.contains(&b);
            let aw = in_window(a);
            let bw = in_window(b);
            bu.cmp(&au) // urgent chunks first
                .then(bw.cmp(&aw)) // then window chunks
                .then_with(|| {
                    if (au && bu) || (aw && bw) {
                        a.cmp(&b) // urgent/window: sequential
                    } else {
                        rarity
                            .get(&a)
                            .unwrap_or(&u32::MAX)
                            .cmp(rarity.get(&b).unwrap_or(&u32::MAX))
                            .then_with(|| a.cmp(&b))
                    }
                })
        });
        // All urgent candidates go out (they sort first and ignore the
        // budget); bulk fills whatever budget remains.
        let mut bulk_left = slots;
        let mut take: Vec<u32> = Vec::new();
        for c in candidates {
            if urgent.contains(&c) {
                take.push(c);
            } else if bulk_left > 0 {
                take.push(c);
                bulk_left -= 1;
            } else {
                break; // sorted urgent-first: only bulk remains
            }
        }
        if take.is_empty() {
            continue;
        }
        if let Some(src) = d.sources.get_mut(&peer) {
            // Re-arm the snub clock when transitioning from idle to
            // in-flight (e.g. after snub backoff or while a partial
            // seeder was waiting for its next block to verify). Never
            // touch it while chunks are already in flight, or trickle
            // refills would defeat the snub timeout.
            if src.in_flight.is_empty() {
                src.last_progress = now;
            }
            for &c in &take {
                src.in_flight.insert(c);
            }
        }
        for &c in &take {
            // First commitment only: the urgency age must survive
            // requeue-and-reassign cycles (see `Download::first_requested`).
            d.first_requested.entry(c).or_insert(now);
        }
        // Reserve these so a later source in this same pass won't re-pick
        // them in bulk mode. (Urgent chunks ignore `assigned`, by design.)
        assigned.extend(take.iter().copied());
        // Charge the shared budget, so later sources here and
        // lower-priority files planned after us see these commitments.
        *budget.entry(peer.clone()).or_insert(0) += take.len();
        actions.push(DownloadAction::Send {
            to: peer,
            message: PeerMessage::ChunkRequest { file, chunks: take },
        });
    }
    actions
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use dessplay_core::hash::{ED2K_BLOCK_SIZE, ed2k_hash_bytes};
    use dessplay_core::net::chunk_range;

    use super::*;

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31) % 251) as u8).collect()
    }

    fn peer(name: &str) -> PeerId {
        PeerId::new(name)
    }

    /// Pull every Send-of-ChunkRequest as (peer, chunks).
    fn requests(actions: &[DownloadAction]) -> Vec<(String, Vec<u32>)> {
        actions
            .iter()
            .filter_map(|a| match a {
                DownloadAction::Send {
                    to,
                    message: PeerMessage::ChunkRequest { chunks, .. },
                } => Some((to.to_string(), chunks.clone())),
                _ => None,
            })
            .collect()
    }

    fn block_hash_requests(actions: &[DownloadAction]) -> Vec<String> {
        actions
            .iter()
            .filter_map(|a| match a {
                DownloadAction::Send {
                    to,
                    message: PeerMessage::BlockHashRequest { .. },
                } => Some(to.to_string()),
                _ => None,
            })
            .collect()
    }

    /// A test rig: a download of `n_blocks` blocks, with the true bytes
    /// and hash on hand to simulate sources.
    struct Rig {
        downloads: Downloads,
        file: Ed2kHash,
        bytes: Vec<u8>,
        hash: dessplay_core::hash::Ed2kFileHash,
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    fn rig(n_blocks_plus: usize, config: DownloadConfig) -> Rig {
        let bytes = data(n_blocks_plus);
        let hash = ed2k_hash_bytes(&bytes);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dl.bin");
        Rig {
            downloads: Downloads::new(config),
            file: hash.root,
            bytes,
            hash,
            _dir: dir,
            path,
        }
    }

    impl Rig {
        fn full_bitfield(&self) -> Bitfield {
            let mut bf = Bitfield::new(chunk_count(self.hash.size_bytes));
            for i in 0..bf.len() {
                bf.set(i);
            }
            bf
        }

        fn chunk(&self, index: u32) -> Vec<u8> {
            let r = chunk_range(index, self.hash.size_bytes);
            self.bytes[r.start as usize..r.end as usize].to_vec()
        }

        /// Drive the download to completion against a set of honest,
        /// *present* sources, mirroring what `serve_block_hashes` / the
        /// file actor would do: a present source answers a
        /// `BlockHashRequest` with valid block hashes **and** a full
        /// `FileAvailability` bitfield, and a `ChunkRequest` with the real
        /// bytes. A source not in `present` answers nothing (it has
        /// departed / is unreachable). Returns the completed path, or
        /// `None` if the scheduler wedges (no progress and nothing in
        /// flight).
        fn drive_to_complete(
            &mut self,
            present: &HashSet<String>,
            mut actions: Vec<DownloadAction>,
            start_t: u64,
        ) -> Option<PathBuf> {
            let mut t = start_t;
            for _ in 0..100_000 {
                let mut next = Vec::new();
                let mut completed: Option<PathBuf> = None;
                for action in &actions {
                    match action {
                        DownloadAction::Complete { path, .. } => completed = Some(path.clone()),
                        DownloadAction::Send { to, message }
                            if present.contains(&to.to_string()) =>
                        {
                            let to = to.clone();
                            match message {
                                PeerMessage::BlockHashRequest { file } => {
                                    let file = *file;
                                    let blocks = self.hash.blocks.clone();
                                    let bf = self.full_bitfield();
                                    t += 1;
                                    next.extend(self.downloads.on_peer_message(
                                        to.clone(),
                                        PeerMessage::BlockHashes {
                                            file,
                                            hashes: blocks,
                                        },
                                        t,
                                    ));
                                    t += 1;
                                    next.extend(self.downloads.on_peer_message(
                                        to,
                                        PeerMessage::FileAvailability { file, bitfield: bf },
                                        t,
                                    ));
                                }
                                PeerMessage::ChunkRequest { file, chunks } => {
                                    let file = *file;
                                    for &c in chunks {
                                        let data = self.chunk(c);
                                        t += 1;
                                        next.extend(self.downloads.on_peer_message(
                                            to.clone(),
                                            PeerMessage::ChunkData {
                                                file,
                                                index: c,
                                                data,
                                            },
                                            t,
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
                for a in &next {
                    if let DownloadAction::Complete { path, .. } = a {
                        completed = Some(path.clone());
                    }
                }
                if let Some(p) = completed {
                    return Some(p);
                }
                if next.is_empty() {
                    // Nothing in flight: nudge with a tick (snub + refill).
                    next = self.downloads.tick(t + 1);
                    t += 2;
                    if next.is_empty() {
                        return None; // wedged
                    }
                }
                actions = next;
            }
            None
        }
    }

    /// One file of a multi-file fixture: its own bytes/hash/path, with
    /// helpers to start it and play an honest source, against a shared
    /// `Downloads`. (The single-file [`Rig`] predates cross-file
    /// priority; these tests need two files in one manager.)
    struct FileFixture {
        file: Ed2kHash,
        bytes: Vec<u8>,
        hash: dessplay_core::hash::Ed2kFileHash,
        path: PathBuf,
    }

    fn fixture(dir: &tempfile::TempDir, name: &str, len: usize, tag: u8) -> FileFixture {
        // Tag the bytes so same-length fixtures get distinct identities.
        let mut bytes = data(len);
        for b in &mut bytes {
            *b ^= tag;
        }
        let hash = ed2k_hash_bytes(&bytes);
        FileFixture {
            file: hash.root,
            bytes,
            hash,
            path: dir.path().join(name),
        }
    }

    impl FileFixture {
        fn full_bitfield(&self) -> Bitfield {
            let mut bf = Bitfield::new(chunk_count(self.hash.size_bytes));
            for i in 0..bf.len() {
                bf.set(i);
            }
            bf
        }

        fn chunk(&self, index: u32) -> Vec<u8> {
            let r = chunk_range(index, self.hash.size_bytes);
            self.bytes[r.start as usize..r.end as usize].to_vec()
        }

        fn start(
            &self,
            downloads: &mut Downloads,
            sources: Vec<PeerId>,
            now: u64,
        ) -> Vec<DownloadAction> {
            downloads.start(
                self.file,
                self.hash.size_bytes,
                self.hash.root,
                self.path.clone(),
                sources,
                0,
                now,
            )
        }

        /// The source answers our solicitation: valid block hashes,
        /// then a full availability bitfield.
        fn serve_hashes(
            &self,
            downloads: &mut Downloads,
            from: &PeerId,
            now: u64,
        ) -> Vec<DownloadAction> {
            let mut actions = downloads.on_peer_message(
                from.clone(),
                PeerMessage::BlockHashes {
                    file: self.file,
                    hashes: self.hash.blocks.clone(),
                },
                now,
            );
            actions.extend(downloads.on_peer_message(
                from.clone(),
                PeerMessage::FileAvailability {
                    file: self.file,
                    bitfield: self.full_bitfield(),
                },
                now,
            ));
            actions
        }

        fn deliver(
            &self,
            downloads: &mut Downloads,
            from: &PeerId,
            index: u32,
            now: u64,
        ) -> Vec<DownloadAction> {
            downloads.on_peer_message(
                from.clone(),
                PeerMessage::ChunkData {
                    file: self.file,
                    index,
                    data: self.chunk(index),
                },
                now,
            )
        }
    }

    /// Chunk requests in `actions` for `file` only, as (peer, chunks).
    fn requests_for(actions: &[DownloadAction], file: Ed2kHash) -> Vec<(String, Vec<u32>)> {
        actions
            .iter()
            .filter_map(|a| match a {
                DownloadAction::Send {
                    to,
                    message: PeerMessage::ChunkRequest { file: f, chunks },
                } if *f == file => Some((to.to_string(), chunks.clone())),
                _ => None,
            })
            .collect()
    }

    fn cancels(actions: &[DownloadAction]) -> usize {
        actions
            .iter()
            .filter(|a| {
                matches!(
                    a,
                    DownloadAction::Send {
                        message: PeerMessage::Cancel { .. },
                        ..
                    }
                )
            })
            .count()
    }

    /// Two same-sized files, one source, priority `[a, b]`, with `a`'s
    /// hashes+bitfield already served — the shared window is full of
    /// `a`'s chunks. The starting position for the cross-file tests.
    fn duo_with_a_filled(
        config: DownloadConfig,
    ) -> (
        Downloads,
        FileFixture,
        FileFixture,
        PeerId,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(&dir, "a.bin", 2 * ED2K_BLOCK_SIZE as usize, 0);
        let b = fixture(&dir, "b.bin", 2 * ED2K_BLOCK_SIZE as usize, 1);
        let seed = peer("seed");
        let mut downloads = Downloads::new(config);
        downloads.set_priority(vec![a.file, b.file], Some(a.file));
        a.start(&mut downloads, vec![seed.clone()], 1000);
        b.start(&mut downloads, vec![seed.clone()], 1000);
        let actions = a.serve_hashes(&mut downloads, &seed, 1001);
        let reqs = requests_for(&actions, a.file);
        assert_eq!(reqs.len(), 1, "a fills the window in one request");
        assert_eq!(reqs[0].1.len(), config.pipeline_depth as usize);
        (downloads, a, b, seed, dir)
    }

    /// The shared per-source window goes to the highest-priority file;
    /// a lower-priority file on the same source gets nothing (its
    /// solicitation still goes out — that is not budget-gated).
    #[test]
    fn a_higher_priority_file_takes_the_whole_shared_window() {
        let config = DownloadConfig {
            pipeline_depth: 8,
            ..DownloadConfig::default()
        };
        let (mut downloads, _a, b, seed, _dir) = duo_with_a_filled(config);
        // B's hashes+bitfield arrive: the source's budget is already
        // spent on A, so B gets no chunk requests.
        let actions = b.serve_hashes(&mut downloads, &seed, 1002);
        assert!(requests(&actions).is_empty());
        // And an idle-aged tick doesn't sneak B in either (nothing is
        // urgent: A is young and B is far from endgame).
        let tick = downloads.tick(1003);
        assert!(requests(&tick).is_empty());
    }

    /// Flipping the priority re-targets each freed slot to the new
    /// front — with no cancels; the demoted file's in-flight simply
    /// drains.
    #[test]
    fn a_priority_flip_retargets_freed_budget_without_cancels() {
        let config = DownloadConfig {
            pipeline_depth: 8,
            ..DownloadConfig::default()
        };
        let (mut downloads, a, b, seed, _dir) = duo_with_a_filled(config);
        b.serve_hashes(&mut downloads, &seed, 1002);
        downloads.set_priority(vec![b.file, a.file], Some(b.file));
        // One of A's chunks lands: the freed slot goes to B, nothing is
        // re-requested for A, and nothing is cancelled.
        let actions = a.deliver(&mut downloads, &seed, 0, 1003);
        assert_eq!(cancels(&actions), 0);
        assert!(requests_for(&actions, a.file).is_empty());
        let b_reqs = requests_for(&actions, b.file);
        assert_eq!(b_reqs.len(), 1);
        assert_eq!(b_reqs[0].1.len(), 1, "exactly the one freed slot");
    }

    /// Endgame urgency bypasses the cross-file budget (on the tick's
    /// urgent sweep): a near-complete low-priority file closes out even
    /// while a higher-priority file holds the whole window.
    #[test]
    fn urgent_work_bypasses_a_saturated_budget() {
        let config = DownloadConfig {
            pipeline_depth: 8,
            ..DownloadConfig::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let a = fixture(&dir, "a.bin", 2 * ED2K_BLOCK_SIZE as usize, 0);
        // B is endgame-sized from the start: 4 chunks < one pipeline.
        let b = fixture(&dir, "b.bin", 4 * 256_000, 1);
        let seed = peer("seed");
        let mut downloads = Downloads::new(config);
        downloads.set_priority(vec![a.file, b.file], Some(a.file));
        a.start(&mut downloads, vec![seed.clone()], 1000);
        b.start(&mut downloads, vec![seed.clone()], 1000);
        a.serve_hashes(&mut downloads, &seed, 1001);
        // Event-driven refills leave the budget-less B parked...
        let actions = b.serve_hashes(&mut downloads, &seed, 1002);
        assert!(requests(&actions).is_empty());
        // ...but the tick's urgent sweep sends B's whole (endgame,
        // urgent) remainder regardless of the saturated source.
        let tick = downloads.tick(1003);
        let b_reqs = requests_for(&tick, b.file);
        assert_eq!(b_reqs.len(), 1);
        assert_eq!(b_reqs[0].1, vec![0, 1, 2, 3]);
        assert!(requests_for(&tick, a.file).is_empty());
    }

    /// Budget freed by a lost stream flows to the *top-priority* file,
    /// not back to the file that lost it.
    #[test]
    fn a_lost_stream_frees_budget_to_the_top_priority_file() {
        let config = DownloadConfig {
            pipeline_depth: 8,
            ..DownloadConfig::default()
        };
        let (mut downloads, a, b, seed, _dir) = duo_with_a_filled(config);
        b.serve_hashes(&mut downloads, &seed, 1002);
        downloads.set_priority(vec![b.file, a.file], Some(b.file));
        let actions = downloads.on_source_stream_lost(a.file, &seed, 1003);
        assert!(requests_for(&actions, a.file).is_empty());
        let b_reqs = requests_for(&actions, b.file);
        assert_eq!(b_reqs.len(), 1);
        assert_eq!(b_reqs[0].1.len(), 8, "B takes the whole freed window");
    }

    /// A file the user skipped away from (demoted in priority; nobody
    /// is playing it) must NOT have its requeued window chunks turn
    /// urgent: window-age urgency exists to protect a playback
    /// deadline, and only the now-playing file has one. Pre-fix,
    /// `in_window` used the file's own (frozen) anchor and
    /// `first_requested` stamps are never cleared, so the moment a
    /// demoted file's window chunks requeued (stream reset, snub,
    /// source flap) they were all older than `urgent_age` and the
    /// tick's urgent sweep issued up to a full extra pipeline per
    /// source for an episode nobody was watching — bypassing the
    /// shared budget and halving the throughput of the file actually
    /// gating the group (2026-08-20 review).
    #[test]
    fn a_demoted_files_stale_window_stamps_do_not_go_urgent() {
        let config = DownloadConfig {
            pipeline_depth: 8,
            max_sources: 4,
            // Snub out of the way: this pins the urgency rule alone.
            snub_timeout_millis: 600_000,
            urgent_age_millis: 5_000,
            ..DownloadConfig::default()
        };
        let (mut downloads, a, b, seed, _dir) = duo_with_a_filled(config);
        b.serve_hashes(&mut downloads, &seed, 1002);
        // The user skips to B: the anchored ranking re-fronts, and B is
        // now the file with the playback deadline.
        downloads.set_priority(vec![b.file, a.file], Some(b.file));
        // A's data stream resets: its window chunks requeue with their
        // original (aged-from-first-request) stamps, and the freed
        // budget flows to B, saturating the source.
        let actions = downloads.on_source_stream_lost(a.file, &seed, 1003);
        assert!(requests_for(&actions, a.file).is_empty());
        assert_eq!(requests_for(&actions, b.file).len(), 1);
        // Well past urgent_age the urgent sweep runs. A's requeued
        // window chunks are aged, but A has no playback deadline:
        // nothing may be issued for it.
        let tick = downloads.tick(20_000);
        assert!(
            requests_for(&tick, a.file).is_empty(),
            "a demoted file's stale window stamps must not bypass the shared budget: {tick:?}"
        );
    }

    /// Control for the above: the *now-playing* file's stalled window
    /// chunks keep their urgent bypass even when a higher-ranked file
    /// has the source's whole budget — that is the deadline the urgent
    /// set exists for.
    #[test]
    fn the_now_playing_files_stale_window_stamps_still_go_urgent() {
        let config = DownloadConfig {
            pipeline_depth: 8,
            max_sources: 4,
            snub_timeout_millis: 600_000,
            urgent_age_millis: 5_000,
            ..DownloadConfig::default()
        };
        let (mut downloads, a, b, seed, _dir) = duo_with_a_filled(config);
        b.serve_hashes(&mut downloads, &seed, 1002);
        // A stays now-playing, but B outranks it for the bulk budget.
        downloads.set_priority(vec![b.file, a.file], Some(a.file));
        let actions = downloads.on_source_stream_lost(a.file, &seed, 1003);
        assert!(requests_for(&actions, a.file).is_empty());
        assert_eq!(requests_for(&actions, b.file).len(), 1);
        // The urgent sweep must rescue A's aged window chunks despite
        // the saturated budget.
        let tick = downloads.tick(20_000);
        let a_reqs: HashSet<u32> = requests_for(&tick, a.file)
            .into_iter()
            .flat_map(|(_, c)| c)
            .collect();
        assert_eq!(
            a_reqs,
            HashSet::from([0, 1, 2, 3, 4, 5, 6, 7]),
            "the now-playing file's aged window chunks must go urgent: {tick:?}"
        );
    }

    #[test]
    fn requests_block_hashes_before_any_chunk() {
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        let actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("seed")],
            0,
            1000,
        );
        // Only a block-hash request goes out first — no chunk requests.
        assert_eq!(block_hash_requests(&actions), vec!["seed"]);
        assert!(requests(&actions).is_empty());
    }

    /// A cancelled download (a local copy turned up through another
    /// channel) tells every source to drop the chunks we still had in
    /// flight with it, deactivates, and ignores late chunk data.
    #[test]
    fn cancel_notifies_sources_of_in_flight_chunks_and_deactivates() {
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        let actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("seed")],
            0,
            1000,
        );
        // Answer the solicitation so chunk requests go in flight.
        assert_eq!(block_hash_requests(&actions), vec!["seed"]);
        let mut actions = r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1001,
        );
        actions.extend(r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1002,
        ));
        let in_flight: Vec<u32> = requests(&actions)
            .into_iter()
            .flat_map(|(_, c)| c)
            .collect();
        assert!(!in_flight.is_empty(), "no chunk requests went out");

        let cancels = r.downloads.cancel(&r.file);
        let mut cancelled: Vec<u32> = cancels
            .iter()
            .filter_map(|a| match a {
                DownloadAction::Send {
                    to,
                    message: PeerMessage::Cancel { chunks, .. },
                } if to.to_string() == "seed" => Some(chunks.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        cancelled.sort_unstable();
        let mut expected = in_flight.clone();
        expected.sort_unstable();
        assert_eq!(cancelled, expected, "every in-flight chunk is cancelled");
        assert!(!r.downloads.is_active(&r.file));

        // Late data for the cancelled download is ignored, and ticking
        // never revives it.
        let data = r.chunk(in_flight[0]);
        let late = r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::ChunkData {
                file: r.file,
                index: in_flight[0],
                data,
            },
            1003,
        );
        assert!(late.is_empty());
        assert!(r.downloads.tick(60_000).is_empty());
    }

    /// Regression: a lone source solicited for block hashes that stays
    /// silent (its request or reply was lost, or it briefly dropped and
    /// returned) must be re-solicited after the snub timeout, not leave the
    /// download wedged at the Pending stage forever. The stall was invisible
    /// to the chunk-stage snub (no in-flight chunks) and the `solicited` flag
    /// latched, so it was never re-asked.
    #[test]
    fn stalled_block_hash_source_is_re_solicited() {
        let config = DownloadConfig::default();
        let timeout = config.snub_timeout_millis;
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("seed")],
            0,
            1000,
        );
        // The initial solicitation goes out; the source then stays silent.
        assert_eq!(block_hash_requests(&actions), vec!["seed"]);

        // Before the timeout, no re-ask.
        let early = r.downloads.tick(1000 + timeout - 1);
        assert!(
            block_hash_requests(&early).is_empty(),
            "re-asked before the snub timeout"
        );

        // After the timeout, the stalled Pending source is re-solicited.
        let late = r.downloads.tick(1000 + timeout + 1);
        assert_eq!(
            block_hash_requests(&late),
            vec!["seed"],
            "a stalled block-hash source was never re-solicited"
        );

        // Answering the re-solicitation drives the download to completion.
        let present = HashSet::from(["seed".to_string()]);
        let path = r.drive_to_complete(&present, late, 1000 + timeout + 2);
        assert_eq!(path.as_deref(), Some(r.path.as_path()));
    }

    #[test]
    fn invalid_block_hashes_are_rejected_and_re_asked() {
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("liar"), peer("seed")],
            0,
            1000,
        );
        // A bogus hash list is rejected; no chunks flow.
        let actions = r.downloads.on_peer_message(
            peer("liar"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: vec![Ed2kBlockHash([0; 16]); r.hash.blocks.len()],
            },
            1100,
        );
        assert!(requests(&actions).is_empty());
        // The real hashes are accepted, and chunk requests begin.
        let actions = r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1200,
        );
        // No source bitfield yet → still nothing to request.
        assert!(requests(&actions).is_empty());
    }

    #[test]
    fn pipeline_depth_and_source_cap_bound_outstanding_requests() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 2,
            ..DownloadConfig::default()
        };
        // 3 blocks ≈ 114 chunks, plenty.
        let mut r = rig(3 * ED2K_BLOCK_SIZE as usize, config);
        let sources = vec![peer("a"), peer("b"), peer("c")];
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            sources.clone(),
            0,
            1000,
        );
        r.downloads.on_peer_message(
            peer("a"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1100,
        );
        // All three advertise the full file.
        let mut actions = Vec::new();
        for name in ["a", "b", "c"] {
            actions = r.downloads.on_peer_message(
                peer(name),
                PeerMessage::FileAvailability {
                    file: r.file,
                    bitfield: r.full_bitfield(),
                },
                1200,
            );
        }
        let reqs = requests(&actions);
        // At most 2 sources active (the cap), each asked ≤ 4 chunks.
        assert!(reqs.len() <= 2, "source cap: {reqs:?}");
        for (_, chunks) in &reqs {
            assert!(chunks.len() <= 4, "pipeline depth: {chunks:?}");
        }
        // No chunk is double-assigned in bulk mode.
        let mut all = HashSet::new();
        for (_, chunks) in &reqs {
            for c in chunks {
                assert!(all.insert(*c), "chunk {c} double-assigned");
            }
        }
    }

    #[test]
    fn sequential_window_is_requested_first() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 1,
            ..DownloadConfig::default()
        };
        // 5 blocks so 20% window is a meaningful slice; play at chunk 50.
        let mut r = rig(5 * ED2K_BLOCK_SIZE as usize, config);
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("seed")],
            50,
            1000,
        );
        r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1100,
        );
        let actions = r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1200,
        );
        let reqs = requests(&actions);
        // The first batch is the *gating region* — the playable window
        // rounded out to block boundaries — in order. Playability is
        // block-granular, so with the anchor at chunk 50 (inside block
        // 1, chunks 38..76) the chunks from the block's start gate
        // playback exactly as hard as the anchor itself; the plan
        // front-loads them rather than leaving them to bulk order.
        assert_eq!(reqs[0].1, vec![38, 39, 40, 41]);
    }

    /// The playable verdict rides `Progress`: it flips on once the 20%
    /// window ahead of the anchor is verified, and an anchor move alone
    /// (playback advancing / a seek, via `set_sources`) re-reports it —
    /// in both directions — with no new data.
    #[test]
    fn playable_flips_are_reported_with_progress() {
        let cpb = dessplay_core::net::CHUNKS_PER_BLOCK as u32;
        let config = DownloadConfig {
            pipeline_depth: 64,
            max_sources: 1,
            ..DownloadConfig::default()
        };
        // 7 blocks: the 20% window (chunks/5 + 1 ≈ 1.4 blocks) needs
        // blocks 0 *and* 1 verified before chunk 0 is playable.
        let mut r = rig(6 * ED2K_BLOCK_SIZE as usize + 5000, config);
        let seed = peer("seed");
        let mut actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![seed.clone()],
            0,
            1000,
        );
        // Serve block hashes + bitfield, then only blocks 0–1's chunks.
        let mut progress: Vec<(u16, bool)> = Vec::new();
        let mut t = 1000;
        for _ in 0..10_000 {
            let mut next = Vec::new();
            for action in &actions {
                match action {
                    DownloadAction::Progress {
                        progress_bps,
                        playable,
                        ..
                    } => progress.push((*progress_bps, *playable)),
                    DownloadAction::Send { to, message } => match message {
                        PeerMessage::BlockHashRequest { file } => {
                            let file = *file;
                            t += 1;
                            next.extend(r.downloads.on_peer_message(
                                to.clone(),
                                PeerMessage::BlockHashes {
                                    file,
                                    hashes: r.hash.blocks.clone(),
                                },
                                t,
                            ));
                            let bf = r.full_bitfield();
                            t += 1;
                            next.extend(r.downloads.on_peer_message(
                                to.clone(),
                                PeerMessage::FileAvailability { file, bitfield: bf },
                                t,
                            ));
                        }
                        PeerMessage::ChunkRequest { file, chunks } => {
                            let file = *file;
                            for &c in chunks.iter().filter(|&&c| c < 2 * cpb) {
                                let data = r.chunk(c);
                                t += 1;
                                next.extend(r.downloads.on_peer_message(
                                    to.clone(),
                                    PeerMessage::ChunkData {
                                        file,
                                        index: c,
                                        data,
                                    },
                                    t,
                                ));
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            if next.is_empty() {
                break;
            }
            actions = next;
        }
        // Initial 0% announcement on block-hash validation, then one
        // report per verified block: block 0 alone is not playable (the
        // window reaches into block 1), blocks 0+1 are.
        assert_eq!(
            progress.iter().map(|p| p.1).collect::<Vec<_>>(),
            vec![false, false, true],
            "progress reports: {progress:?}"
        );

        // The anchor moving into the unverified region flips playable
        // off — same data, new position.
        let acts = r
            .downloads
            .set_sources(r.file, vec![seed.clone()], 5 * cpb, t);
        assert!(
            acts.iter().any(|a| matches!(
                a,
                DownloadAction::Progress {
                    playable: false,
                    ..
                }
            )),
            "anchor into the gap must report unplayable: {acts:?}"
        );
        // And back to the verified prefix: playable again.
        let acts = r.downloads.set_sources(r.file, vec![seed], 0, t + 1);
        assert!(
            acts.iter()
                .any(|a| matches!(a, DownloadAction::Progress { playable: true, .. })),
            "anchor back must report playable: {acts:?}"
        );
    }

    #[test]
    fn a_snubbed_source_closes_its_stream_backs_off_and_requeues_chunks() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            // Urgency off: this test pins the snub path in isolation.
            urgent_age_millis: u64::MAX,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("slow"), peer("fast")],
            0,
            1000,
        );
        r.downloads.on_peer_message(
            peer("slow"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1100,
        );
        for name in ["slow", "fast"] {
            r.downloads.on_peer_message(
                peer(name),
                PeerMessage::FileAvailability {
                    file: r.file,
                    bitfield: r.full_bitfield(),
                },
                1200,
            );
        }
        // 'fast' delivers a chunk at t=2000; 'slow' stays silent.
        r.downloads.on_peer_message(
            peer("fast"),
            PeerMessage::ChunkData {
                file: r.file,
                index: 0,
                data: r.chunk(0),
            },
            2000,
        );
        // Tick well past the snub timeout: 'slow' has its stream closed
        // (STOP_SENDING cancels QUIC-buffered bytes, unlike a Cancel on
        // the open stream), backs off so it does not immediately re-grab
        // chunks on the same tick or the next set_sources refresh, and
        // its chunks are requeued.
        let actions = r.downloads.tick(40_000);
        assert!(
            actions.iter().any(|a| matches!(
                a,
                DownloadAction::CloseStream { to, file }
                    if to.to_string() == "slow" && *file == r.file
            )),
            "snubbed source must close its data stream: {actions:?}"
        );
        assert!(
            !requests(&actions).iter().any(|(p, _)| p == "slow"),
            "snubbed source must back off rather than immediately re-request: {actions:?}"
        );
        // A session snapshot refresh right after snub must NOT wipe the
        // backoff and re-ask 'slow' immediately.
        let refresh = r
            .downloads
            .set_sources(r.file, vec![peer("slow"), peer("fast")], 0, 40_100);
        assert!(
            !requests(&refresh).iter().any(|(p, _)| p == "slow"),
            "set_sources must preserve snub backoff: {refresh:?}"
        );
        let stats = r.downloads.stats(&r.file).unwrap();
        assert!(stats.chunks_requeued > 0);
    }

    /// Proposal §3: "a closed/reset stream is the same signal" as a
    /// snub. A lost data stream must requeue that source's in-flight
    /// chunks and re-plan **immediately** — pre-fix the `DownloadClosed`
    /// arm only removed the stream entry and `Downloads` had no API to
    /// be told, so a full request window sat in `in_flight`,
    /// `plan_requests` computed zero free slots, and the transfer went
    /// dead for the whole 30s snub timeout on every stream reset.
    #[test]
    fn a_lost_stream_requeues_in_flight_chunks_immediately() {
        let config = DownloadConfig {
            pipeline_depth: 64,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            // Urgency off: this test pins the requeue path in isolation.
            urgent_age_millis: u64::MAX,
            ..DownloadConfig::default()
        };
        // 2 blocks ≈ 77 chunks: more than one 64-chunk window, so the
        // plan is bulk mode with a genuinely full window on one source.
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("a"), peer("b")],
            0,
            1000,
        );
        r.downloads.on_peer_message(
            peer("a"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1100,
        );
        let mut actions = Vec::new();
        for name in ["a", "b"] {
            actions.extend(r.downloads.on_peer_message(
                peer(name),
                PeerMessage::FileAvailability {
                    file: r.file,
                    bitfield: r.full_bitfield(),
                },
                1200,
            ));
        }
        // 'a' (first by peer-id order) holds a full 64-chunk window.
        let to_a: HashSet<u32> = requests(&actions)
            .into_iter()
            .filter(|(p, _)| p == "a")
            .flat_map(|(_, c)| c)
            .collect();
        assert_eq!(to_a.len(), 64, "the window should be full: {to_a:?}");

        // The data stream to 'a' dies at t=2000 — far inside the snub
        // timeout. Its chunks must be re-planned in the *returned*
        // actions, with no clock advance.
        let actions = r.downloads.on_source_stream_lost(r.file, &peer("a"), 2000);
        let replanned: HashSet<u32> = requests(&actions)
            .into_iter()
            .flat_map(|(_, c)| c)
            .collect();
        assert_eq!(
            replanned, to_a,
            "every chunk in flight on the lost stream must be re-planned immediately"
        );
        let stats = r.downloads.stats(&r.file).unwrap();
        assert_eq!(stats.chunks_requeued, 64, "the requeue must be counted");
    }

    /// A playable-window chunk stalled in flight on one source past
    /// `urgent_age_millis` turns urgent and is duplicated to another
    /// source — per-chunk endgame semantics, instead of the whole-file
    /// endgame being the only rescue. Regression (2026-08-14): a source
    /// that accepted its requests but never delivered pinned the first
    /// window chunks for the entire transfer; bulk mode never duplicates
    /// an assigned chunk, so playback stayed gated until endgame — the
    /// player started at ~100% instead of 20%.
    #[test]
    fn a_stalled_window_chunk_is_duplicated_past_urgent_age() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            // Snub out of the way: 'a' is stalled, not silent-forever,
            // and urgency must rescue the window on its own.
            snub_timeout_millis: 600_000,
            urgent_age_millis: 5_000,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let mut t: u64 = 1_000;
        // The file is being played: its window has the deadline that
        // makes age-based urgency apply.
        r.downloads.set_priority(vec![r.file], Some(r.file));
        let _ = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("a"), peer("b")],
            0,
            t,
        );
        t += 1;
        let mut actions = r.downloads.on_peer_message(
            peer("a"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            t,
        );
        for name in ["a", "b"] {
            t += 1;
            actions.extend(r.downloads.on_peer_message(
                peer(name),
                PeerMessage::FileAvailability {
                    file: r.file,
                    bitfield: r.full_bitfield(),
                },
                t,
            ));
        }
        // 'a' (first by peer-id order) got the head of the window.
        let to_a: HashSet<u32> = requests(&actions)
            .into_iter()
            .filter(|(p, _)| p == "a")
            .flat_map(|(_, c)| c)
            .collect();
        assert_eq!(to_a, HashSet::from([0, 1, 2, 3]));

        // 'b' delivers everything it is asked for a while; 'a' delivers
        // nothing. No chunk pinned on 'a' may be re-asked from 'b' —
        // bulk mode, nothing urgent yet (under 5s since first request).
        let mut queue: Vec<u32> = requests(&actions)
            .into_iter()
            .filter(|(p, _)| p == "b")
            .flat_map(|(_, c)| c)
            .collect();
        for _ in 0..20 {
            let c = queue.remove(0);
            t += 1;
            let acts = r.downloads.on_peer_message(
                peer("b"),
                PeerMessage::ChunkData {
                    file: r.file,
                    index: c,
                    data: r.chunk(c),
                },
                t,
            );
            for (p, chunks) in requests(&acts) {
                assert_eq!(p, "b", "a stalled source must not be refilled");
                assert!(
                    chunks.iter().all(|c| !to_a.contains(c)),
                    "no duplication before the urgent age: {chunks:?}"
                );
                queue.extend(chunks);
            }
        }

        // Past the urgent age, the next refill of 'b' must duplicate
        // the stalled window chunks rather than march on.
        t += 6_000;
        let c = queue.remove(0);
        let acts = r.downloads.on_peer_message(
            peer("b"),
            PeerMessage::ChunkData {
                file: r.file,
                index: c,
                data: r.chunk(c),
            },
            t,
        );
        let refill: Vec<u32> = requests(&acts)
            .into_iter()
            .filter(|(p, _)| p == "b")
            .flat_map(|(_, c)| c)
            .collect();
        assert!(
            refill.iter().any(|c| to_a.contains(c)),
            "a window chunk stalled past urgent_age must be duplicated to 'b'; got {refill:?}"
        );
    }

    /// The 2026-08-14 field regression end-to-end: one source's data
    /// stream dies on every cycle (each loss requeues its chunks and
    /// re-arms its snub clock, so it is never snubbed), and each re-plan
    /// hands it the head of the playable window again. The other source
    /// delivers honestly. Playability must still flip while the rest of
    /// the file is outstanding — pre-fix the window stayed pinned until
    /// whole-file endgame, so the download went straight to `Complete`
    /// without ever reporting `playable: true`, and the player started
    /// only once the file finished.
    #[test]
    fn a_repeatedly_failing_source_cannot_pin_the_playable_window() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            urgent_age_millis: 5_000,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let mut t: u64 = 1_000;
        // The file is being played: window-age urgency applies to it.
        r.downloads.set_priority(vec![r.file], Some(r.file));
        let mut actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("a"), peer("b")],
            0,
            t,
        );
        t += 1;
        actions.extend(r.downloads.on_peer_message(
            peer("a"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            t,
        ));
        for name in ["a", "b"] {
            t += 1;
            actions.extend(r.downloads.on_peer_message(
                peer(name),
                PeerMessage::FileAvailability {
                    file: r.file,
                    bitfield: r.full_bitfield(),
                },
                t,
            ));
        }

        let mut saw_playable = false;
        let mut completed = false;
        let mut queue: Vec<u32> = Vec::new(); // chunks 'b' owes
        let mut a_engaged = false; // 'a' has requests whose stream will die
        'outer: for _round in 0..200 {
            for a in &actions {
                match a {
                    DownloadAction::Progress { playable: true, .. } => saw_playable = true,
                    DownloadAction::Complete { .. } => {
                        completed = true;
                        break 'outer;
                    }
                    DownloadAction::Send {
                        to,
                        message: PeerMessage::ChunkRequest { chunks, .. },
                    } => {
                        if to.to_string() == "b" {
                            queue.extend(chunks.iter().copied());
                        } else {
                            a_engaged = true;
                        }
                    }
                    _ => {}
                }
            }
            // Each cycle: 'b' delivers a couple of chunks, then 'a''s
            // data stream dies (requeue + re-arm + immediate re-plan).
            let mut next = Vec::new();
            for _ in 0..2 {
                if queue.is_empty() {
                    break;
                }
                let c = queue.remove(0);
                t += 1;
                next.extend(r.downloads.on_peer_message(
                    peer("b"),
                    PeerMessage::ChunkData {
                        file: r.file,
                        index: c,
                        data: r.chunk(c),
                    },
                    t,
                ));
            }
            t += 2_000;
            if a_engaged {
                a_engaged = false;
                next.extend(r.downloads.on_source_stream_lost(r.file, &peer("a"), t));
            } else {
                next.extend(r.downloads.tick(t));
            }
            actions = next;
        }
        assert!(
            saw_playable,
            "playability must flip before completion despite the failing source \
             (completed = {completed})"
        );
    }

    #[test]
    fn full_transfer_from_one_seed_completes_with_perfect_goodput() {
        // Drive a whole download from a single seed, answering each
        // ChunkRequest with the true bytes, until Complete.
        let mut r = rig(
            2 * ED2K_BLOCK_SIZE as usize + 5000,
            DownloadConfig::default(),
        );
        let _ = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("seed")],
            0,
            0,
        );
        // Answer block hashes.
        let _ = r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1,
        );
        // Advertise full availability — this kicks off chunk requests.
        let mut actions = r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            2,
        );

        let mut t = 10u64;
        let mut completed = None;
        // Serve requested chunks back until Complete, like a seed would.
        for _ in 0..10_000 {
            let mut next = Vec::new();
            for action in &actions {
                match action {
                    DownloadAction::Send {
                        message: PeerMessage::ChunkRequest { chunks, .. },
                        ..
                    } => {
                        for &c in chunks {
                            t += 1;
                            let reply = r.downloads.on_peer_message(
                                peer("seed"),
                                PeerMessage::ChunkData {
                                    file: r.file,
                                    index: c,
                                    data: r.chunk(c),
                                },
                                t,
                            );
                            next.extend(reply);
                        }
                    }
                    DownloadAction::Complete { path, .. } => {
                        completed = Some(path.clone());
                    }
                    _ => {}
                }
            }
            for action in &next {
                if let DownloadAction::Complete { path, .. } = action {
                    completed = Some(path.clone());
                }
            }
            if completed.is_some() {
                break;
            }
            if next.is_empty() {
                // Nothing in flight: nudge with a tick (refill).
                next = r.downloads.tick(t + 1);
                if next.is_empty() {
                    break;
                }
            }
            actions = next;
        }
        let path = completed.expect("download should complete");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            r.bytes,
            "assembled file matches"
        );
        // The download was removed on completion; recompute stats from a
        // fresh read isn't possible, so assert via the file contents
        // above. (Per-file stats are asserted in the sim test.)
    }

    // --- Regression tests for the multi-source-solicitation / stall and
    // duplicate-assignment defects (2026-06-26 codebase review). ---

    /// Every source must be solicited for block hashes / availability, not
    /// just `sources.keys().next()`. A `BlockHashRequest` is answered with
    /// both the per-block hashes and the source's bitfield, so soliciting
    /// all sources is what makes the transfer multi-source. Pre-fix only
    /// one source was ever asked, so secondary sources kept empty bitfields
    /// and were never used.
    #[test]
    fn every_source_is_solicited_for_block_hashes() {
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        let actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("a"), peer("b"), peer("c")],
            0,
            1000,
        );
        let asked: HashSet<String> = block_hash_requests(&actions).into_iter().collect();
        let want: HashSet<String> = ["a", "b", "c"].into_iter().map(String::from).collect();
        assert_eq!(
            asked, want,
            "every source must be solicited, not just one: {actions:?}"
        );
    }

    /// A source that joins *after* block hashes are already validated (so
    /// the download is past the `Pending` phase) must still be solicited
    /// for its bitfield -- otherwise it stays an empty, unusable candidate.
    /// This is the "re-solicit when `block_hashes` is `Have` but a source
    /// has an empty bitfield" case; pre-fix the only solicitation site sat
    /// inside the `Pending` branch and was unreachable here.
    #[test]
    fn a_source_added_after_block_hashes_is_solicited() {
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("a")],
            0,
            1000,
        );
        // 'a' supplies valid block hashes -> state leaves Pending.
        r.downloads.on_peer_message(
            peer("a"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1100,
        );
        // A new Ready source 'b' joins. It must be solicited.
        let actions = r
            .downloads
            .set_sources(r.file, vec![peer("a"), peer("b")], 0, 1200);
        assert!(
            block_hash_requests(&actions).contains(&"b".to_string()),
            "a source joining after block hashes are validated must be solicited: {actions:?}"
        );
    }

    /// A source that answers `CannotServe` (a manual mapping to a
    /// different encode -- it advertises Ready but *knows* it can never
    /// serve under this identity) is dropped and, unlike a snubbed or
    /// invalid-hashes source, never re-added by a later `set_sources`
    /// refresh (2026-07-05 review: the session re-offers every
    /// synced-Ready holder on each snapshot, so a mere drop meant
    /// re-solicitation forever, just paced by the cooldown).
    #[test]
    fn a_cannot_serve_source_is_denied_and_never_re_added() {
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        let actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("mapper")],
            0,
            1000,
        );
        assert_eq!(block_hash_requests(&actions), vec!["mapper".to_string()]);

        r.downloads.on_peer_message(
            peer("mapper"),
            PeerMessage::CannotServe { file: r.file },
            1100,
        );

        // The session re-offers the still-synced-Ready mapper alongside a
        // genuine source: only the genuine one is (re)solicited.
        let actions = r
            .downloads
            .set_sources(r.file, vec![peer("mapper"), peer("seed")], 0, 1200);
        assert_eq!(
            block_hash_requests(&actions),
            vec!["seed".to_string()],
            "a denied source must not be re-added or re-solicited: {actions:?}"
        );

        // And it stays denied across arbitrarily many later refreshes and
        // ticks (no cooldown-style resumption).
        for t in [5_000, 60_000, 3_600_000] {
            let mut actions = r.downloads.set_sources(r.file, vec![peer("mapper")], 0, t);
            actions.extend(r.downloads.tick(t));
            assert!(
                block_hash_requests(&actions).is_empty(),
                "denied source resurfaced at t={t}: {actions:?}"
            );
        }
    }

    /// Regression (2026-08-20 review): the denial a `CannotServe` earns
    /// lives exactly as long as the advert that earned it. A denied
    /// source that drops out of the offered set (the session offers
    /// Present + Ready holders, so a missing peer's Ready was retracted,
    /// or it left) is forgiven — and a later re-offer is a *fresh* Ready,
    /// a fresh claim (the peer re-resolved a genuine copy): it must be
    /// re-added and re-solicited. Without the escape hatch a single
    /// CannotServe — including one sent for a merely-not-yet-registered
    /// file — barred the peer for the download's lifetime, gating the
    /// group when it was the only holder.
    #[test]
    fn a_denied_source_re_offered_after_a_gap_is_solicitable_again() {
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        let actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("holder")],
            0,
            1000,
        );
        assert_eq!(block_hash_requests(&actions), vec!["holder".to_string()]);

        r.downloads.on_peer_message(
            peer("holder"),
            PeerMessage::CannotServe { file: r.file },
            1100,
        );

        // The holder retracts its Ready: the session stops offering it.
        let actions = r
            .downloads
            .set_sources(r.file, Vec::<PeerId>::new(), 0, 1200);
        assert!(block_hash_requests(&actions).is_empty());

        // It re-resolves a genuine copy and advertises Ready afresh.
        let actions = r
            .downloads
            .set_sources(r.file, vec![peer("holder")], 0, 1300);
        assert_eq!(
            block_hash_requests(&actions),
            vec!["holder".to_string()],
            "a fresh Ready after a retraction must be solicitable again: {actions:?}"
        );
    }

    /// A source solicited *after* block hashes are already `Have` (an empty
    /// bitfield, per `a_source_added_after_block_hashes_is_solicited`) must
    /// be re-solicited if its reply never arrives -- not left with
    /// `solicited=true` and an empty bitfield forever. Pre-fix the re-ask
    /// loop in `snub` only ran while `block_hashes` was still `Pending`
    /// (`need_hashes`), so a solicited-but-silent post-`Have` source was
    /// never re-asked (no in-flight chunks to trip the chunk-stage snub
    /// either) -- a permanent wedge if it's the only surviving source.
    #[test]
    fn post_have_stalled_source_is_re_solicited() {
        let config = DownloadConfig::default();
        let timeout = config.snub_timeout_millis;
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("a")],
            0,
            1000,
        );
        // 'a' supplies valid block hashes -> state leaves Pending.
        r.downloads.on_peer_message(
            peer("a"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1100,
        );
        // 'b' joins post-Have and is solicited once...
        let actions = r
            .downloads
            .set_sources(r.file, vec![peer("a"), peer("b")], 0, 1200);
        assert!(block_hash_requests(&actions).contains(&"b".to_string()));
        // 'a' then departs, leaving 'b' as the only source -- still with an
        // empty bitfield, since its reply never arrived.
        r.downloads.set_sources(r.file, vec![peer("b")], 0, 1200);

        // Before the timeout, no re-ask.
        let early = r.downloads.tick(1200 + timeout - 1);
        assert!(
            block_hash_requests(&early).is_empty(),
            "re-asked before the snub timeout"
        );

        // After the timeout, the stalled post-Have source is re-solicited.
        let late = r.downloads.tick(1200 + timeout + 1);
        assert_eq!(
            block_hash_requests(&late),
            vec!["b"],
            "a solicited post-Have source with an empty bitfield was never re-solicited"
        );
    }

    /// A source that never answers *at all* (e.g. a manual mapping to a
    /// different encode, which `serve_block_hashes` silently refuses to
    /// serve under this file's identity) must back off after
    /// `MAX_SOLICIT_ATTEMPTS`, not be re-solicited every timeout forever --
    /// but it must **not** be dropped permanently either: nothing external
    /// is guaranteed to ever re-add a source to a lone-seeder-style
    /// download nobody is actively watching (see `Source::solicit_attempts`),
    /// so `Downloads` must recover on its own once the cooldown elapses.
    /// Regression for both halves: an earlier version bounded the
    /// re-solicitation (good) by dropping the source outright (a silent
    /// wedge if nothing ever calls `set_sources` again).
    #[test]
    fn a_perpetually_silent_source_backs_off_then_resumes_on_its_own() {
        let config = DownloadConfig::default();
        let timeout = config.snub_timeout_millis;
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("silent")],
            0,
            1000,
        );

        // Re-solicit up to MAX_SOLICIT_ATTEMPTS times, one per timeout,
        // with the source staying silent throughout.
        let mut now = 1000;
        for attempt in 1..=3 {
            now += timeout + 1;
            let actions = r.downloads.tick(now);
            assert_eq!(
                block_hash_requests(&actions),
                vec!["silent"],
                "attempt {attempt} should still re-solicit"
            );
        }

        // One more timeout past the cap: back off, not re-asked yet.
        now += timeout + 1;
        let actions = r.downloads.tick(now);
        assert!(
            block_hash_requests(&actions).is_empty(),
            "a perpetually silent source was re-solicited past the attempt cap: {actions:?}"
        );

        // Still silent, well within the cooldown: still no re-ask.
        now += timeout + 1;
        let actions = r.downloads.tick(now);
        assert!(block_hash_requests(&actions).is_empty());

        // Once the full cooldown elapses, solicitation resumes on its
        // own -- no external `set_sources`/`start` call involved. This
        // is the whole point: a lone silent source is never lost forever.
        now += timeout * u64::from(GIVE_UP_COOLDOWN_MULTIPLIER);
        let actions = r.downloads.tick(now);
        assert_eq!(
            block_hash_requests(&actions),
            vec!["silent"],
            "a long-silent source must resume being solicited after the cooldown, with no external call: {actions:?}"
        );
    }

    /// A download must not wedge when the source that supplied block hashes
    /// departs before serving any chunks: a surviving Ready source has to
    /// be solicited and carry the transfer to completion. Pre-fix, once
    /// `block_hashes` became `Have` no further `BlockHashRequest` was ever
    /// issued, so the replacement source kept an empty bitfield forever and
    /// the download stalled permanently.
    #[test]
    fn download_completes_after_the_driving_source_departs() {
        let mut r = rig(ED2K_BLOCK_SIZE as usize + 5000, DownloadConfig::default());
        // 'a' is the initial source and supplies valid block hashes...
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("a")],
            0,
            1000,
        );
        r.downloads.on_peer_message(
            peer("a"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1100,
        );
        // ...but departs before advertising any chunks; 'b' replaces it.
        let actions = r.downloads.set_sources(r.file, vec![peer("b")], 0, 1200);
        let present: HashSet<String> = ["b"].into_iter().map(String::from).collect();
        let path = r
            .drive_to_complete(&present, actions, 1300)
            .expect("download must complete from the surviving source, not stall");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            r.bytes,
            "assembled file matches"
        );
    }

    /// Two sources advertising overlapping bitfields and planned in the
    /// *same* `plan_requests` pass (both with empty in-flight) must not be
    /// handed the same chunk. They accumulate while block hashes are still
    /// Pending (refill is suppressed), then the first plan after validation
    /// schedules both at once. Pre-fix the `assigned` set was a stale
    /// pre-loop snapshot, so both sources grabbed the identical
    /// window/rarest chunks -> duplicate fetch.
    #[test]
    fn two_sources_in_one_pass_are_not_assigned_the_same_chunk() {
        let config = DownloadConfig {
            pipeline_depth: 16,
            max_sources: 4,
            ..DownloadConfig::default()
        };
        // 2 blocks ~ 77 chunks: bulk (non-endgame) mode.
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("a"), peer("b")],
            0,
            1000,
        );
        // Both advertise full bitfields *before* block hashes arrive, so
        // neither has anything in flight when the first plan runs.
        for name in ["a", "b"] {
            r.downloads.on_peer_message(
                peer(name),
                PeerMessage::FileAvailability {
                    file: r.file,
                    bitfield: r.full_bitfield(),
                },
                1100,
            );
        }
        // Block hashes validate -> the first refill plans both at once.
        let actions = r.downloads.on_peer_message(
            peer("a"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1200,
        );
        let reqs = requests(&actions);
        assert!(
            reqs.len() >= 2,
            "both sources should be planned in this pass: {reqs:?}"
        );
        let mut seen = HashSet::new();
        for (_, chunks) in &reqs {
            for c in chunks {
                assert!(
                    seen.insert(*c),
                    "chunk {c} assigned to two sources in one pass: {reqs:?}"
                );
            }
        }
    }

    /// A source whose block hashes don't validate against the file root
    /// holds a *different* file: it can serve neither valid hashes nor
    /// valid chunks, so it must be dropped and never asked for chunks --
    /// even if it advertised a full bitfield. Pre-fix the bad source was
    /// left in the source set, so once a *good* source validated the block
    /// hashes the scheduler happily requested chunks from the liar's bogus
    /// bitfield (looping on the bad peer and wasting the relay uplink).
    #[test]
    fn an_invalid_block_hash_source_is_dropped_and_not_asked_for_chunks() {
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("liar"), peer("seed")],
            0,
            1000,
        );
        // 'liar' advertises it has the whole file...
        r.downloads.on_peer_message(
            peer("liar"),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1100,
        );
        // ...but serves block hashes that don't match the file root.
        r.downloads.on_peer_message(
            peer("liar"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: vec![Ed2kBlockHash([0; 16]); r.hash.blocks.len()],
            },
            1100,
        );
        // A good source then supplies valid block hashes -> validated, so
        // chunk requests begin.
        let actions = r.downloads.on_peer_message(
            peer("seed"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1200,
        );
        // The liar must never be asked for a chunk: its bogus bitfield is
        // gone with it.
        let to_liar: Vec<_> = requests(&actions)
            .into_iter()
            .filter(|(p, _)| p == "liar")
            .collect();
        assert!(
            to_liar.is_empty(),
            "a bad-block-hash source must be dropped, not asked for chunks: {actions:?}"
        );
    }

    /// End-to-end: when the *only* solicited source returns invalid block
    /// hashes, a later-arriving good source must still carry the download
    /// to completion (the bad source is dropped and re-solicitation pursues
    /// the survivor). Pre-fix the bad source lingered with `solicited`
    /// latched true, so it was never re-asked and -- with no good source
    /// yet -- the download could wedge; this guards the re-solicit path.
    #[test]
    fn download_completes_after_a_source_serves_invalid_block_hashes() {
        let mut r = rig(ED2K_BLOCK_SIZE as usize + 5000, DownloadConfig::default());
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![peer("liar")],
            0,
            1000,
        );
        // 'liar' serves bogus block hashes and is dropped.
        r.downloads.on_peer_message(
            peer("liar"),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: vec![Ed2kBlockHash([0; 16]); r.hash.blocks.len()],
            },
            1100,
        );
        // A good source 'seed' joins and must complete the transfer.
        let actions = r.downloads.set_sources(r.file, vec![peer("seed")], 0, 1200);
        let present: HashSet<String> = ["seed"].into_iter().map(String::from).collect();
        let path = r
            .drive_to_complete(&present, actions, 1300)
            .expect("a good source must complete the download after a bad-hash source");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            r.bytes,
            "assembled file matches"
        );
    }

    /// One step of [`a_dying_stream_is_not_retried_in_a_hot_loop`]: the
    /// source's data stream dies (the server dropped it at once — the
    /// uploader has no transfer connection), or the actor ticks.
    #[derive(Clone, Debug)]
    enum StreamStep {
        Lost,
        Tick,
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(
            dessplay_core::test_support::proptest_cases(64)
        ))]

        /// A source whose data stream dies before delivering anything
        /// must not be re-asked in the same breath forever. The
        /// 2026-10-14 incident: tsugumi's seeder asked a departed peer
        /// for chunks, the server closed each stream at once ("transfer
        /// target has no transfer connection"), and the immediate
        /// re-plan on the close re-opened it — ~10k round trips a
        /// second, for an hour. Over any interleaving of losses and
        /// ticks, the requests toward a never-delivering source are
        /// bounded by a constant plus one per second elapsed.
        #[test]
        fn a_dying_stream_is_not_retried_in_a_hot_loop(
            steps in proptest::collection::vec(
                (proptest::prop_oneof![
                    3 => proptest::strategy::Just(StreamStep::Lost),
                    1 => proptest::strategy::Just(StreamStep::Tick),
                ], 0u64..400),
                1..200,
            )
        ) {
            let config = DownloadConfig {
                // Keep the snub out of the way: the stream dies, the
                // peer is (as far as the scheduler knows) still there.
                snub_timeout_millis: 600_000,
                ..DownloadConfig::default()
            };
            let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
            let a = peer("a");
            let mut t = 1000;
            let _ = r.downloads.start(
                r.file, r.hash.size_bytes, r.hash.root, r.path.clone(),
                vec![a.clone()], 0, t,
            );
            let _ = r.downloads.on_peer_message(
                a.clone(),
                PeerMessage::BlockHashes { file: r.file, hashes: r.hash.blocks.clone() },
                t,
            );
            let first = r.downloads.on_peer_message(
                a.clone(),
                PeerMessage::FileAvailability { file: r.file, bitfield: r.full_bitfield() },
                t,
            );
            proptest::prop_assert!(!requests(&first).is_empty(), "the source is asked at all");
            let start = t;
            let mut asked = 0u64;
            for (step, dt) in steps {
                t += dt;
                let actions = match step {
                    StreamStep::Lost => r.downloads.on_source_stream_lost(r.file, &a, t),
                    StreamStep::Tick => r.downloads.tick(t),
                };
                if !requests(&actions).is_empty() {
                    asked += 1;
                }
            }
            let bound = 2 + (t - start) / 1000;
            proptest::prop_assert!(
                asked <= bound,
                "{asked} request rounds toward a source whose stream keeps dying, \
                 over {}ms (bound {bound})",
                t - start
            );
        }
    }

    #[test]
    fn preferred_ready_seeder_is_used_exclusively_over_fallback_peer() {
        let config = DownloadConfig {
            pipeline_depth: 8,
            max_sources: 4,
            urgent_age_millis: 5_000,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let tsugumi = peer("tsugumi");
        let dagger = peer("dagger");
        let sources = vec![
            DownloadSource::preferred_ready(tsugumi.clone()),
            DownloadSource::ready(dagger.clone()),
        ];
        r.downloads.set_priority(vec![r.file], Some(r.file));
        let mut actions = r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            sources,
            0,
            1_000,
        );
        let mut t = 1_000u64;
        let mut completed = None;
        for _ in 0..10_000 {
            let mut next = Vec::new();
            for action in &actions {
                match action {
                    DownloadAction::Complete { path, .. } => completed = Some(path.clone()),
                    DownloadAction::Send { to, message } => match message {
                        PeerMessage::BlockHashRequest { file } => {
                            let file = *file;
                            t += 1;
                            next.extend(r.downloads.on_peer_message(
                                to.clone(),
                                PeerMessage::BlockHashes {
                                    file,
                                    hashes: r.hash.blocks.clone(),
                                },
                                t,
                            ));
                            let bf = r.full_bitfield();
                            t += 1;
                            next.extend(r.downloads.on_peer_message(
                                to.clone(),
                                PeerMessage::FileAvailability { file, bitfield: bf },
                                t,
                            ));
                        }
                        PeerMessage::ChunkRequest { file, chunks } => {
                            assert_eq!(
                                to.to_string(),
                                "tsugumi",
                                "healthy preferred seeder must absorb all requests, not fallback {to}"
                            );
                            let file = *file;
                            for &c in chunks {
                                let data = r.chunk(c);
                                t += 1;
                                next.extend(r.downloads.on_peer_message(
                                    to.clone(),
                                    PeerMessage::ChunkData {
                                        file,
                                        index: c,
                                        data,
                                    },
                                    t,
                                ));
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            if completed.is_some() || next.is_empty() {
                break;
            }
            actions = next;
        }
        let path = completed.expect("download completes solely via preferred seeder");
        assert_eq!(std::fs::read(path).unwrap(), r.bytes);
    }

    #[test]
    fn preferred_partial_seeder_holds_floor_with_empty_bitfield_and_streams_blocks() {
        let cpb = dessplay_core::net::CHUNKS_PER_BLOCK as u32;
        let config = DownloadConfig {
            pipeline_depth: 8,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            preferred_stall_timeout_millis: 180_000,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let tsugumi = peer("tsugumi");
        let dagger = peer("dagger");
        let sources = vec![
            DownloadSource::preferred_partial(tsugumi.clone()),
            DownloadSource::ready(dagger.clone()),
        ];
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            sources,
            0,
            1_000,
        );
        // Both answer solicitation; dagger has the full file, tsugumi
        // currently has 0 verified blocks (empty bitfield).
        r.downloads.on_peer_message(
            dagger.clone(),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1_100,
        );
        let acts = r.downloads.on_peer_message(
            dagger.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1_100,
        );
        assert!(
            requests(&acts).is_empty(),
            "fallback dagger must wait while preferred partial tsugumi is being solicited: {acts:?}"
        );
        r.downloads.on_peer_message(
            tsugumi.clone(),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1_200,
        );
        let empty_bf = Bitfield::new(chunk_count(r.hash.size_bytes));
        let acts = r.downloads.on_peer_message(
            tsugumi.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: empty_bf,
            },
            1_200,
        );
        assert!(
            requests(&acts).is_empty(),
            "neither peer should be asked while preferred partial has 0 verified blocks yet: {acts:?}"
        );

        // 50s pass (well past 30s snub_timeout, below 180s stall timeout):
        // tsugumi must NOT be re-solicited (it already answered with an
        // empty bitfield) and dagger must stay idle.
        let tick_acts = r.downloads.tick(51_200);
        assert!(
            requests(&tick_acts).is_empty(),
            "dagger must stay idle while tsugumi is within stall timeout: {tick_acts:?}"
        );
        assert!(
            !tick_acts.iter().any(|a| matches!(
                a,
                DownloadAction::Send {
                    to,
                    message: PeerMessage::BlockHashRequest { .. }
                } if to == &tsugumi
            )),
            "partial seeder that sent an empty bitfield must not be re-solicited as silent: {tick_acts:?}"
        );

        // At t=52_000, tsugumi verifies block 0 and pushes its updated bitfield.
        let mut block0_bf = Bitfield::new(chunk_count(r.hash.size_bytes));
        for c in 0..cpb {
            block0_bf.set(c);
        }
        let acts = r.downloads.on_peer_message(
            tsugumi.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: block0_bf,
            },
            52_000,
        );
        let reqs = requests(&acts);
        assert!(
            !reqs.is_empty() && reqs.iter().all(|(p, _)| p == "tsugumi"),
            "tsugumi must immediately receive block 0 requests: {acts:?}"
        );

        // 1s later: tsugumi's snub clock must have been re-armed at t=52_000
        // when in_flight went from empty -> non-empty (not stuck at t=1_200).
        let after = r.downloads.tick(53_000);
        assert!(
            !after
                .iter()
                .any(|a| matches!(a, DownloadAction::CloseStream { to, .. } if to == &tsugumi)),
            "tsugumi must not be falsely snubbed 1s after resuming from idle: {after:?}"
        );
    }

    #[test]
    fn preferred_seeder_arrival_demotes_in_flight_fallback_and_closes_its_stream() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let dagger = peer("dagger");
        let tsugumi = peer("tsugumi");

        // Startup race: initially only dagger is known; chunks go in flight.
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![DownloadSource::ready(dagger.clone())],
            0,
            1_000,
        );
        r.downloads.on_peer_message(
            dagger.clone(),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1_100,
        );
        let init_acts = r.downloads.on_peer_message(
            dagger.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1_100,
        );
        assert!(
            requests(&init_acts).iter().any(|(p, _)| p == "dagger"),
            "dagger should start serving before tsugumi arrives"
        );

        // Tsugumi announces Downloading (0%) and enters the source list.
        let demote_acts = r.downloads.set_sources(
            r.file,
            vec![
                DownloadSource::preferred_partial(tsugumi.clone()),
                DownloadSource::ready(dagger.clone()),
            ],
            0,
            1_500,
        );
        assert!(
            demote_acts.iter().any(|a| matches!(
                a,
                DownloadAction::CloseStream { to, file } if to == &dagger && *file == r.file
            )),
            "preferred seeder arrival must demote and close in-flight fallback stream: {demote_acts:?}"
        );
        assert!(
            !requests(&demote_acts).iter().any(|(p, _)| p == "dagger"),
            "demoted fallback must not be re-requested: {demote_acts:?}"
        );
    }

    #[test]
    fn fallback_unlocks_when_preferred_departs() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let tsugumi = peer("tsugumi");
        let dagger = peer("dagger");
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![
                DownloadSource::preferred_partial(tsugumi.clone()),
                DownloadSource::ready(dagger.clone()),
            ],
            0,
            1_000,
        );
        for p in [&dagger, &tsugumi] {
            r.downloads.on_peer_message(
                p.clone(),
                PeerMessage::BlockHashes {
                    file: r.file,
                    hashes: r.hash.blocks.clone(),
                },
                1_100,
            );
        }
        r.downloads.on_peer_message(
            dagger.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1_100,
        );
        r.downloads.on_peer_message(
            tsugumi.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: Bitfield::new(chunk_count(r.hash.size_bytes)),
            },
            1_100,
        );

        // Tsugumi disconnects / leaves the source set.
        let acts = r.downloads.set_sources(
            r.file,
            vec![DownloadSource::ready(dagger.clone())],
            0,
            2_000,
        );
        assert!(
            acts.iter().any(|a| matches!(
                a,
                DownloadAction::CloseStream { to, file } if to == &tsugumi && *file == r.file
            )),
            "removed preferred source must close its stream: {acts:?}"
        );
        assert!(
            requests(&acts).iter().any(|(p, _)| p == "dagger"),
            "fallback dagger must unlock immediately when preferred departs: {acts:?}"
        );
    }

    #[test]
    fn fallback_unlocks_when_preferred_is_snubbed() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            urgent_age_millis: u64::MAX,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let tsugumi = peer("tsugumi");
        let dagger = peer("dagger");
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![
                DownloadSource::preferred_ready(tsugumi.clone()),
                DownloadSource::ready(dagger.clone()),
            ],
            0,
            1_000,
        );
        for p in [&dagger, &tsugumi] {
            r.downloads.on_peer_message(
                p.clone(),
                PeerMessage::BlockHashes {
                    file: r.file,
                    hashes: r.hash.blocks.clone(),
                },
                1_100,
            );
            r.downloads.on_peer_message(
                p.clone(),
                PeerMessage::FileAvailability {
                    file: r.file,
                    bitfield: r.full_bitfield(),
                },
                1_100,
            );
        }
        // Tsugumi goes silent past snub_timeout: closes stream, enters
        // backoff, and unlocks dagger immediately.
        let acts = r.downloads.tick(40_000);
        assert!(
            acts.iter()
                .any(|a| matches!(a, DownloadAction::CloseStream { to, .. } if to == &tsugumi)),
            "snubbed preferred must close its stream: {acts:?}"
        );
        assert!(
            requests(&acts).iter().any(|(p, _)| p == "dagger"),
            "fallback dagger must unlock when preferred is snubbed: {acts:?}"
        );
    }

    #[test]
    fn fallback_unlocks_when_preferred_fails_solicitation() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            preferred_stall_timeout_millis: 180_000,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let tsugumi = peer("tsugumi");
        let dagger = peer("dagger");
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![
                DownloadSource::preferred_partial(tsugumi.clone()),
                DownloadSource::ready(dagger.clone()),
            ],
            0,
            1_000,
        );
        // Dagger answers normally; tsugumi (e.g. an older binary that
        // doesn't serve partials) ignores BlockHashRequest completely.
        r.downloads.on_peer_message(
            dagger.clone(),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1_100,
        );
        r.downloads.on_peer_message(
            dagger.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1_100,
        );

        // After 1 snub_timeout (30s, far shorter than the 180s stall
        // timeout), tsugumi fails solicitation and dagger unlocks.
        let acts = r.downloads.tick(32_000);
        assert!(
            requests(&acts).iter().any(|(p, _)| p == "dagger"),
            "fallback dagger must unlock after one solicitation timeout on a silent seeder: {acts:?}"
        );
    }

    #[test]
    fn fallback_unlocks_when_preferred_stalls_past_stall_timeout() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            preferred_stall_timeout_millis: 180_000,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let tsugumi = peer("tsugumi");
        let dagger = peer("dagger");
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![
                DownloadSource::preferred_partial(tsugumi.clone()),
                DownloadSource::ready(dagger.clone()),
            ],
            0,
            1_000,
        );
        for p in [&dagger, &tsugumi] {
            r.downloads.on_peer_message(
                p.clone(),
                PeerMessage::BlockHashes {
                    file: r.file,
                    hashes: r.hash.blocks.clone(),
                },
                1_100,
            );
        }
        r.downloads.on_peer_message(
            dagger.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1_100,
        );
        r.downloads.on_peer_message(
            tsugumi.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: Bitfield::new(chunk_count(r.hash.size_bytes)),
            },
            1_100,
        );

        // Still within stall timeout at +170s: dagger stays idle.
        assert!(requests(&r.downloads.tick(171_000)).is_empty());

        // Past stall timeout (+180s): tsugumi never grew its bitfield, so
        // dagger unlocks.
        let acts = r.downloads.tick(182_000);
        assert!(
            requests(&acts).iter().any(|(p, _)| p == "dagger"),
            "fallback dagger must unlock once preferred partial stalls past stall timeout: {acts:?}"
        );
    }

    #[test]
    fn preferred_partial_to_ready_transition_resolicits_complete_bitfield() {
        let cpb = dessplay_core::net::CHUNKS_PER_BLOCK as u32;
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, DownloadConfig::default());
        let tsugumi = peer("tsugumi");
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![DownloadSource::preferred_partial(tsugumi.clone())],
            0,
            1_000,
        );
        r.downloads.on_peer_message(
            tsugumi.clone(),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1_100,
        );
        let mut partial_bf = Bitfield::new(chunk_count(r.hash.size_bytes));
        for c in 0..cpb {
            partial_bf.set(c);
        }
        r.downloads.on_peer_message(
            tsugumi.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: partial_bf,
            },
            1_100,
        );

        // Tsugumi finishes downloading and transitions partial -> ready
        // while our known bitfield for it is still incomplete.
        let acts = r.downloads.set_sources(
            r.file,
            vec![DownloadSource::preferred_ready(tsugumi.clone())],
            0,
            2_000,
        );
        assert!(
            acts.iter().any(|a| matches!(
                a,
                DownloadAction::Send {
                    to,
                    message: PeerMessage::BlockHashRequest { file }
                } if to == &tsugumi && *file == r.file
            )),
            "partial -> ready with incomplete bitfield must re-solicit: {acts:?}"
        );
    }

    #[test]
    fn snubbed_lone_source_rearms_clock_after_backoff_expires() {
        let config = DownloadConfig {
            pipeline_depth: 4,
            max_sources: 4,
            snub_timeout_millis: 30_000,
            urgent_age_millis: u64::MAX,
            ..DownloadConfig::default()
        };
        let mut r = rig(2 * ED2K_BLOCK_SIZE as usize, config);
        let seed = peer("seed");
        r.downloads.start(
            r.file,
            r.hash.size_bytes,
            r.hash.root,
            r.path.clone(),
            vec![seed.clone()],
            0,
            1_000,
        );
        r.downloads.on_peer_message(
            seed.clone(),
            PeerMessage::BlockHashes {
                file: r.file,
                hashes: r.hash.blocks.clone(),
            },
            1_100,
        );
        r.downloads.on_peer_message(
            seed.clone(),
            PeerMessage::FileAvailability {
                file: r.file,
                bitfield: r.full_bitfield(),
            },
            1_100,
        );

        // Snubbed at t=32_000 (snub_count = 1, backoff = timeout/30 = 1s -> until 33_000).
        let snub_acts = r.downloads.tick(32_000);
        assert!(
            snub_acts
                .iter()
                .any(|a| matches!(a, DownloadAction::CloseStream { to, .. } if to == &seed))
        );
        assert!(requests(&snub_acts).is_empty());

        // Still backed off at t=32_500.
        assert!(requests(&r.downloads.tick(32_500)).is_empty());

        // Backoff expires at t=33_000: seed is re-asked.
        let retry_acts = r.downloads.tick(33_000);
        assert!(
            requests(&retry_acts).iter().any(|(p, _)| p == "seed"),
            "seed must be re-asked once snub backoff expires: {retry_acts:?}"
        );

        // 500ms later, seed must NOT be immediately re-snubbed (its
        // last_progress clock was re-armed to 33_000 on re-entry).
        let next_tick = r.downloads.tick(33_500);
        assert!(
            !next_tick
                .iter()
                .any(|a| matches!(a, DownloadAction::CloseStream { .. })),
            "re-asked source must get a fresh snub_timeout window: {next_tick:?}"
        );
    }
}
