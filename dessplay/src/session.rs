//! Session policy: the synchronous decision core between the synced
//! state and the player actor.
//!
//! `run_interactive` (and the multi-client harness) feed it three kinds
//! of input — fresh state views, player actor outputs, and finished
//! file resolutions — and it answers with [`Directive`]s: player
//! commands, state mutations, EOF reports. Like [`crate::ui::app::Ui`],
//! it is deliberately synchronous and channel-free so whole-session
//! tests can drive it without threads or timing.
//!
//! The rules implemented here are design.md's Playback Rules:
//!
//! - The player runs iff the *derived* playback state says so; the
//!   wiring re-asserts [`PlayerCommand::SetPlaying`] on every state
//!   change and the actor dedups (observe-and-correct — a blocked
//!   user's unpause attempt is reverted by this round trip).
//! - A user pause writes both the manual override (so others see who)
//!   and the intent latch; an unpause attempt clears the override and
//!   sets intent Playing ("you tried!").
//! - A user seek takes seek authority and publishes the position;
//!   remote authority samples become [`PlayerCommand::SyncTo`].
//! - Files are verified (ed2k) before they can play: now-playing is
//!   only loaded once the matcher returns [`Resolution::Verified`].

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use dessplay_core::derive;
use dessplay_core::net::PeerInfo;
use dessplay_core::series_order::{self, CatalogEpisodeIndexCache, ResolvedPlaylistFile};
use dessplay_core::spoiler;
use dessplay_core::state::StateView;
use dessplay_core::types::{
    Ed2kHash, FileAvailability, ListEntryId, ManualState, PlaybackIntent, PlaylistEntryId,
    SeekAuthority, SeriesWatchState, UserId, UserSeek, decode_action,
};

use crate::actors::file::{
    DownloadFetch, FileCommand, FileConfig, FileOutput, HashEvent, HashedAdd, IndexedFile,
    Resolution, WantedDownload,
};
use crate::actors::player::{DRIFT_HARD_SEEK_MILLIS, PlayerCommand, PlayerOutput};
use crate::actors::sync::{GraceRefusal, Mutation};
use crate::player::SpeakerName;

/// A subtitle line bound for the UI. `video_millis` is the in-video
/// position (the displayed MM:SS timestamp); `arrival_millis` is the
/// shell's wall-clock stamp, used to interleave with chat. Strictly
/// local — never synced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubtitleLine {
    /// Subtitle text.
    pub text: String,
    /// The ASS speaker/actor, if the cue carried one (used for optional name
    /// display and to color the line in separate-pane mode).
    pub speaker: Option<SpeakerName>,
    /// In-video position when the cue appeared (milliseconds).
    pub video_millis: u64,
    /// Wall-clock arrival on the shared clock (milliseconds).
    pub arrival_millis: u64,
}

/// A local-only system chat line bound for the UI (the narrator's
/// output: "Baughn paused", "Nero joined", …). Derived per-client from
/// the synced state, never written to the GList. `timestamp` is the
/// shell's wall-clock stamp, interleaving it with chat by arrival.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemNotice {
    /// Shared-clock arrival (milliseconds); the chat interleave key.
    pub timestamp: u64,
    /// The line body (rendered dim, no sender).
    pub text: String,
}

/// UI-bound effects from executing a batch of directives: local subtitle
/// lines and local system chat lines. Both are interleaved into the chat
/// by arrival time and are strictly local (never synced).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiLines {
    /// Subtitle lines for the subtitle log.
    pub subtitles: Vec<SubtitleLine>,
    /// System chat lines from the narrator.
    pub system: Vec<SystemNotice>,
    /// Local-copy offer requests (auto-download off, now-playing missing):
    /// the run loop joins each with the library index and opens the offer
    /// modal when candidates exist. Only `on_state` batches produce these.
    pub copy_offers: Vec<CopyOfferRequest>,
}

/// One pending "offer local copies" request leaving the session toward
/// the run loop (which holds the storage the candidate ranking needs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyOfferRequest {
    /// The missing now-playing file.
    pub file: Ed2kHash,
    /// Its playlist filename.
    pub filename: String,
}

/// One instruction to the async shell around the wiring.
#[derive(Debug)]
pub enum Directive {
    /// Send to the player actor. The shell spawns the player lazily on
    /// the first `Load`; other player directives before that are
    /// dropped (there is nothing to control yet).
    Player(PlayerCommand),
    /// Apply a state mutation.
    Mutate(Mutation),
    /// Report end-of-file to the server (it owns the transition).
    ReportEof(Ed2kHash),
    /// A local-only system chat line for the UI (the narrator's output).
    /// The shell stamps wall-clock arrival; never synced to the GList.
    SystemLine {
        /// The line body (rendered dim, no sender).
        text: String,
    },
    /// The player undid a pause or seek because an outage grace window
    /// is open: tell the user why (chat and OSD). The shell words it with
    /// the time left, which needs its clock.
    GraceRefused {
        /// What was refused.
        refusal: GraceRefusal,
        /// The window in force.
        grace: derive::OutageGrace,
    },
    /// Resolve a playlist entry against the media roots (blocking IO —
    /// the shell runs the matcher and calls
    /// [`PlayerWiring::on_resolved`] with the outcome).
    Resolve {
        /// Playlist key to verify against.
        file: Ed2kHash,
        /// Filename to search for.
        filename: String,
    },
    /// A subtitle line for the UI. Carries the in-video position (the
    /// displayed timestamp); the shell stamps wall-clock arrival.
    Subtitle {
        /// Subtitle text.
        text: String,
        /// The ASS speaker/actor, if any (used for optional name display and
        /// to color the line).
        speaker: Option<SpeakerName>,
        /// In-video position when the cue appeared (milliseconds).
        video_millis: u64,
    },
    /// Record a personally-watched file (the 85% rule crossed). The
    /// shell stamps `watched_at` with its clock and forwards it to the
    /// file actor; this feeds known-series detection and Recent Series
    /// sorting (design.md, Watch Tracking).
    RecordWatched {
        /// The watched file.
        file: Ed2kHash,
        /// Series id, if metadata has one.
        series_id: Option<dessplay_core::types::AniDbSeriesId>,
        /// Series name (always present once metadata arrives).
        series_name: Option<String>,
        /// Filename, for display in history.
        filename: String,
    },
    /// Ask the file actor whether the now-playing missing file's series
    /// is personally known (watch history). The answer drives the
    /// missing-file branch (design.md, File State).
    CheckSeriesKnown {
        /// The missing now-playing file.
        file: Ed2kHash,
        /// Series id, if metadata has one.
        series_id: Option<dessplay_core::types::AniDbSeriesId>,
        /// Series name, for the history-by-name lookup.
        series_name: String,
    },
    /// Offer local copies for a missing now-playing file (proposal
    /// 2026-08-31-local-copy-offer): with auto-download off, the shell
    /// answers by ranking the library's plausible same-episode /
    /// near-name files and opening the offer modal when any exist.
    /// Emitted once per file per session (re-armed if the file later
    /// resolves Verified).
    OfferLocalCopies {
        /// The missing now-playing file.
        file: Ed2kHash,
        /// Its playlist filename (the modal title and the match target).
        filename: String,
    },
    /// Render the not-watching placeholder PNG for `file`.
    RenderPlaceholder {
        /// The file the placeholder stands in for.
        file: Ed2kHash,
        /// Lines to draw (filename, explanation, session status).
        lines: Vec<String>,
    },
    /// The whole download want-set ([`FileCommand::SetDownloads`]):
    /// the anchored playlist ranking (`derive::anchored_download_order`
    /// filtered to the want-set), highest priority first, each missing
    /// file carrying its fetch (sources, anchor). Emitted on every
    /// plan; a file absent from it is not downloaded — an active
    /// download of it is cancelled.
    SetDownloads {
        /// Wanted files, highest priority first.
        wanted: Vec<WantedDownload>,
        /// The now-playing file the ranking is anchored at — the one
        /// file with a playback deadline, so the only one the
        /// scheduler grants window-age urgency (`None` while nothing
        /// is playing).
        now_playing: Option<Ed2kHash>,
    },
    /// Run a cache-eviction pass (design.md, Download Cache: passes run at
    /// startup and on EOF-advance). `protected` = now-playing + unwatched
    /// playlist entries, never evicted regardless of retention;
    /// `group_watched` = group watched flags (a file behind the group's
    /// progress is evictable even if not personally watched).
    RunEviction {
        /// Hashes the pass must never evict.
        protected: HashSet<Ed2kHash>,
        /// Hashes the group has watched.
        group_watched: HashSet<Ed2kHash>,
        /// Every current playlist entry's hash; a cached file not in this
        /// set is unreferenced and evictable regardless of watched.
        playlist: HashSet<Ed2kHash>,
    },
    /// Tell the file actor a local copy vanished under us (a player load
    /// failure): drop it from the servable set, prune its cache/hash
    /// bookkeeping, and flip availability to Missing so it re-resolves —
    /// the file-actor half of the load-failure runtime guard, mirroring
    /// the serve-time guard (design.md, Download Cache: two runtime guards
    /// both "drop the local copy, prune its bookkeeping, and flip ... to
    /// Missing so it re-resolves").
    ForgetLocalFile {
        /// The file whose local copy is gone.
        file: Ed2kHash,
    },
    /// Adopt a file the user loaded directly into the player (drag-and-drop)
    /// whose name matches the now-playing entry: register it as a manual
    /// mapping so it resolves Ready and clears a Missing now-playing file
    /// (design.md, File Matching). Filename-trusted, no hash — the same
    /// "user explicitly chose this file" exemption as the M-key map.
    AdoptDraggedFile {
        /// The now-playing file this stands in for.
        file: Ed2kHash,
        /// The path the user loaded.
        path: PathBuf,
        /// Series key, so the per-series mapping directory is remembered
        /// (mirrors the M-key map).
        series: Option<crate::storage::SeriesKey>,
    },
}

/// What we've told the player to load: the file, the exact path we
/// commanded, and whether it is a still-downloading partial. The path is
/// part of the identity — an adopted local copy arrives as a `Verified`
/// resolution at a *different* path after the partial was deleted, and a
/// hash-only guard kept the player on the deleted partial's orphaned
/// inode while advertising Ready (2026-08-12 review). `partial` gates
/// the EOF report: a sparse partial reads zeros past the fetched region,
/// so mpv can reach `eof-reached` mid-episode.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LoadedFile {
    file: Ed2kHash,
    path: PathBuf,
    partial: bool,
}

/// The session's player-side policy state.
pub struct PlayerWiring {
    me: UserId,
    /// The outage grace window in force as of the last snapshot, for
    /// wording a refused pause or seek the player reports.
    grace: Option<derive::OutageGrace>,
    resolved: HashMap<Ed2kHash, Resolution>,
    /// Resolves requested but not yet answered, with the number of
    /// snapshots each has waited. An entry that outlives
    /// [`RESOLVE_RETRY_SNAPSHOTS`] is re-requested: a lost answer must
    /// never wedge an entry for the process lifetime (2026-08-20 review).
    pending_resolve: HashMap<Ed2kHash, u32>,
    /// What we've told the player to load.
    loaded: Option<LoadedFile>,
    /// Last authority sample forwarded as SyncTo (dedup).
    last_synced: Option<(UserId, dessplay_core::types::PlaybackPosition)>,
    /// Chat messages already shown as OSD.
    chat_seen: Option<usize>,
    /// The blocker-summary overlay as last sent: `(loaded file, text)`.
    /// The loaded file is part of the key so a fresh player (spawned by
    /// a Load in the same directive batch) gets the overlay re-sent —
    /// commands before the first load land on no player. `None` means
    /// "whatever the key, re-send": the outer `Option` keeps the resend
    /// sentinel distinct from every real key — `(None, None)` is the
    /// legal no-blocker, nothing-loaded state, and using it as the
    /// sentinel meant a dropped overlay *clear* was never resent
    /// (2026-08-20 review; `forget_last_synced` has the same shape).
    blocker_overlay_sent: Option<(Option<Ed2kHash>, Option<String>)>,
    /// AniDB lookups already requested this session (the request is a
    /// GSet insert; this just avoids re-sending every snapshot).
    lookups_requested: HashSet<Ed2kHash>,
    /// Series preferences already written from List watchers sets.
    watcher_prefs_written: HashSet<dessplay_core::types::ListEntryId>,
    /// Files already recorded as personally watched this session (the
    /// 85% rule fires once per file).
    watched_recorded: HashSet<Ed2kHash>,
    /// Missing now-playing files we've already asked known-series about
    /// (the round trip fires once per file).
    series_known_checked: HashSet<Ed2kHash>,
    /// Missing now-playing files a local-copy offer was already emitted
    /// for (auto-download off; proposal 2026-08-31-local-copy-offer).
    /// Once per file per session — but re-armed when the file resolves
    /// Verified, so a copy that later *vanishes* (a pruned mapping, a
    /// deleted file) may offer again: that is a fresh incident, not a
    /// dismissal re-raise.
    copy_offer_checked: HashSet<Ed2kHash>,
    /// Files whose offer modal is on screen right now (set when the run
    /// loop found candidates and opened it, cleared when it closes or
    /// the file resolves Verified). While pending, the unknown-series
    /// auto-NotWatching decision is deferred — the user must not be
    /// marked NotWatching under a dialog asking whether they want to
    /// watch their own copy.
    copy_offer_pending: HashSet<Ed2kHash>,
    /// The known-series answers deferred by a pending offer: replayed
    /// through [`Self::on_series_known`] when the offer closes without a
    /// mapping, dropped when the file resolves Verified.
    deferred_series_known: HashMap<Ed2kHash, (Option<dessplay_core::types::AniDbSeriesId>, bool)>,
    /// Whether the startup eviction pass has run.
    eviction_started: bool,
    /// The now-playing file at the last eviction pass; a change is the
    /// EOF-advance (or manual-jump) signal to run another.
    last_now_playing: Option<Ed2kHash>,
    /// Wanted missing files we've logged a prefetch download start for.
    /// `plan_download` re-emits the want-set every snapshot (idempotent
    /// in the file actor), so this collapses the log to one line per
    /// download rather than one per second. Pruned to the current
    /// want-set.
    prefetching: HashSet<Ed2kHash>,
    /// Wanted missing files with no available source yet, tracked so the
    /// "why isn't this downloading?" diagnostics are emitted on change,
    /// not every snapshot. Pruned to the current want-set.
    awaiting_source: HashSet<Ed2kHash>,
    /// The chat narrator's previous snapshot slice. `None` until the
    /// first state arrives (the initial view is a baseline, not news).
    narrator: Option<NarratorState>,
    /// Whether automatic downloading is enabled (the `auto_download`
    /// setting, default true). When false the client never fetches file
    /// contents from peers — neither the prefetch window nor the missing
    /// now-playing file — so an unknown-series missing file is treated as
    /// unobtainable and resolves to NotWatching rather than waiting on a
    /// download that will never arrive (design.md, Pre-fetching).
    auto_download: bool,
    /// Consecutive snapshots in which the same-file position spread has
    /// exceeded the hard-seek band. Drift correction should close a gap
    /// within a snapshot or two, so a spread that survives many snapshots
    /// is anomalous — `report_drift` warns once when this crosses
    /// [`DRIFT_PERSIST_SNAPSHOTS`]. Reset on convergence or unload.
    drift_high_snapshots: u32,
    /// Partials the player failed to open (`LoadFailed` while `loaded`
    /// was a partial), with our advertised download progress (basis
    /// points) at the failure. The canonical case is an `.mp4` whose
    /// `moov` atom sits in the unfetched tail: re-loading the same bytes
    /// fails the same way, so `on_download_playable` refuses to re-offer
    /// the partial until meaningfully more data has landed
    /// ([`PARTIAL_RETRY_PROGRESS_BPS`]). Cleared when the file resolves
    /// Verified (the download completed, or a real copy appeared).
    partial_load_failed: HashMap<Ed2kHash, u16>,
    /// Our player's last file-attributed position sample, feeding the
    /// download scheduler's playback anchor (`StartDownload.play_chunk`)
    /// so the sequential window — and the playable check — track where
    /// we actually are in the file. Tagged with the file so a stale
    /// sample from a previous load anchors a different file at 0 rather
    /// than somewhere bogus.
    last_position: Option<(Ed2kHash, u64)>,
    /// The last position tick observed for the loaded *partial* while
    /// our own advert in the view said `DownloadingPlayable` — a
    /// position backed by verified data by construction (everything
    /// behind the sequential window is ed2k-verified). The only honest
    /// seek-back target for false-EOF recovery: `last_position` is the
    /// very position that produced the phantom EOF (after a user seek
    /// it IS the seek target), so seeking there spins EOF↔seek
    /// (2026-08-21 review). File-tagged like `last_position`.
    verified_position: Option<(Ed2kHash, u64)>,
    /// An outstanding false-EOF recovery: the file whose EOF was
    /// rejected, and the last seek target issued for it (`None` = only
    /// re-armed so far — no verified position existed). Gates
    /// re-issue: the same target is never seeked twice without
    /// progress in between (a tick past the target clears this), so
    /// the recovery can defer but never spin. The playable re-offer
    /// (window refilled) and the in-place completion are the retry
    /// paths. Cleared by any `Load` — a fresh load re-arms the actor's
    /// latch itself and restarts the cycle honestly.
    eof_recovery: Option<(Ed2kHash, Option<u64>)>,
    /// Whether a synced state has been loaded from disk or adopted from
    /// the server this session (see [`Self::note_state_adopted`]).
    /// Until then the view is transiently empty — a fresh install, or
    /// the window between `/resync`/`--reset-sync` and the connect
    /// handshake — and must not drive eviction.
    state_adopted: bool,
    /// Memoized season/episode catalog index so 10Hz ticks project series
    /// entries in O(active_series × N) without rescanning `file_catalog`.
    index_cache: CatalogEpisodeIndexCache,
}

/// Snapshots (~1/s) an entry may sit in `pending_resolve` unanswered
/// before its resolve is re-requested. Belt-and-braces against a lost
/// `Resolved` answer wedging the entry for the process lifetime
/// (2026-08-20 review: a swallowed answer meant never-Missing,
/// never-downloaded, forever). Generous, because a legitimate resolve
/// can ed2k-hash a multi-gigabyte file before answering — a premature
/// re-request just duplicates that work.
const RESOLVE_RETRY_SNAPSHOTS: u32 = 600;

/// How close (millis) a partial's last known position must be to the
/// entry's duration for its EOF report to be believed. A sparse partial
/// reads zeros past the fetched region, so mpv can hit `eof-reached`
/// mid-episode (a stalled download, or a seek past the window); only an
/// EOF at the real end may advance the group. Positions tick about once
/// a second and the probed duration can differ slightly from mpv's, so
/// the epsilon is a few seconds.
const PARTIAL_EOF_EPSILON_MILLIS: u64 = 5_000;

/// How much more of the file (basis points) must have downloaded before a
/// partial the player failed to open is offered for loading again. 10% is
/// "meaningful new data": enough that the failure mode (headers still in
/// an unfetched region) has plausibly changed, while never re-trying more
/// than a handful of times over a whole download.
const PARTIAL_RETRY_PROGRESS_BPS: u16 = 1_000;

/// How many consecutive snapshots a same-file position spread past the
/// player's hard-seek band must persist before `report_drift` warns.
/// Positions broadcast about once a second and drift correction closes a
/// gap within a snapshot or two, so a spread still open after this many is
/// genuinely stuck (≈ this many seconds).
const DRIFT_PERSIST_SNAPSHOTS: u32 = 8;

/// The playlist filename to show as the player's media title. Cache files
/// are hash-named on disk, so without this mpv would display the ed2k hash.
fn playlist_title(view: &StateView, file: Ed2kHash) -> Option<String> {
    view.filename_of(file).map(str::to_owned)
}

/// Text for the not-watching placeholder image (design.md, Placeholder
/// Image): the filename, the explanation, and the current session status
/// (who *is* watching, and who *isn't*). "Watching" is only the actively-
/// watching peers (Ready / a present Maybe); paused, away, and
/// not-watching peers are listed separately so the status isn't
/// misstated. Seeders are excluded, as everywhere else.
fn placeholder_lines(view: &StateView, peers: &[PeerInfo], file: Ed2kHash) -> Vec<String> {
    use derive::DerivedUserState;
    let filename = view
        .filename_of(file)
        .map(str::to_owned)
        .unwrap_or_else(|| file.to_string());
    let mut watching: Vec<String> = Vec::new();
    let mut not_watching: Vec<String> = Vec::new();
    for p in peers
        .iter()
        .filter(|p| p.role == dessplay_core::net::Role::Interactive)
    {
        match derive::user_state(view, &p.username) {
            DerivedUserState::Ready | DerivedUserState::Maybe => {
                watching.push(p.username.to_string())
            }
            DerivedUserState::Paused
            | DerivedUserState::Away { .. }
            | DerivedUserState::NotWatching => not_watching.push(p.username.to_string()),
        }
    }
    let watching_line = if watching.is_empty() {
        "Nobody is watching this".to_string()
    } else {
        format!("Watching: {}", watching.join(", "))
    };
    let mut lines = vec![
        filename,
        "You don't have this file".to_string(),
        String::new(),
        watching_line,
    ];
    if !not_watching.is_empty() {
        lines.push(format!("Not watching: {}", not_watching.join(", ")));
    }
    lines
}

/// More than this many narration lines in a single diff is read as a
/// wholesale snapshot replacement (reconnect / daily compaction), not a
/// run of real events — suppress them rather than spam the chat. Normal
/// play produces one or two lines per tick.
const NARRATOR_BURST_CAP: usize = 5;
/// A position jump beyond this (relative to expected playback progress)
/// is narrated as a seek (design.md, System Messages).
const SEEK_NARRATE_MILLIS: u64 = 5_000;

/// The slice of state the chat narrator diffs between snapshots. Kept
/// deliberately small — it is captured every UI tick, so cloning the
/// whole `StateView` (chat, playlist, metadata maps) would be wasteful
/// (see the perf notes on the ~100ms tick).
struct NarratorState {
    now_playing: Option<Ed2kHash>,
    /// Whether `now_playing`'s watched flag was set at capture time — the
    /// EOF-advance signature (watched flips true as now-playing moves on).
    now_playing_watched: bool,
    /// The explicit user seek which granted the current authority. Continuous
    /// position reports never enter the narrator's event model.
    user_seek: Option<UserSeek>,
    /// Per-user manual override (Paused / Away).
    manual_override: BTreeMap<UserId, Option<ManualState>>,
    /// Per-(user, List entry) watch preference (small; one or two per user).
    series_preference: BTreeMap<(UserId, ListEntryId), dessplay_core::types::SeriesPreference>,
    /// Per-user presence (interactive users only; seeders never narrated).
    peers: BTreeMap<UserId, dessplay_core::net::Presence>,
    /// Absent users inside an outage grace window.
    graced: std::collections::BTreeSet<UserId>,
    /// Whom the group anchored on when it unpaused after an outage pause.
    anchor: Option<UserId>,
    /// Per-file acknowledgements of committed-absent users.
    acknowledged_absent: std::collections::BTreeSet<(dessplay_core::types::Ed2kHash, UserId)>,
    /// Whether the video was actually playing (derived state) at capture
    /// time. Drives the paused-vs-unready wording: "paused"/"unpaused"
    /// are reserved for transitions that stop/start real playback.
    active: bool,
}

impl NarratorState {
    /// Capture the diffable slice of the current view + peers.
    fn capture(view: &StateView, peers: &[PeerInfo]) -> Self {
        let now_playing_watched = view
            .now_playing
            .is_some_and(|f| view.watched.get(&f) == Some(&true));
        let user_seek = match &view.seek_authority {
            Some(SeekAuthority::User(seek)) if Some(seek.file) == view.now_playing => {
                Some(seek.clone())
            }
            _ => None,
        };
        NarratorState {
            now_playing: view.now_playing,
            now_playing_watched,
            user_seek,
            manual_override: view.manual_override.clone(),
            series_preference: view.series_preference.clone(),
            peers: current_interactive(peers),
            graced: peers
                .iter()
                .filter(|p| p.grace_until.is_some())
                .map(|p| p.username.clone())
                .collect(),
            anchor: match &view.seek_authority {
                Some(SeekAuthority::Anchor { user, file }) if Some(*file) == view.now_playing => {
                    Some(user.clone())
                }
                _ => None,
            },
            acknowledged_absent: view.acknowledged_absent.clone(),
            active: derive::playback_active(view, peers),
        }
    }
}

/// Present/Lost/Departed presence of interactive peers (seeders excluded).
fn current_interactive(peers: &[PeerInfo]) -> BTreeMap<UserId, dessplay_core::net::Presence> {
    peers
        .iter()
        .filter(|p| p.role == dessplay_core::net::Role::Interactive)
        .map(|p| (p.username.clone(), p.presence))
        .collect()
}

/// Emit the durable diagnostic counterpart to watch-preference narration.
/// Unlike chat narration this covers every List entry, not only now-playing,
/// and is never burst-suppressed. That makes an INFO log sufficient to audit
/// a preference arriving through a remote op, merge, or reconnect snapshot.
fn log_series_preference_changes(
    previous: Option<&BTreeMap<(UserId, ListEntryId), dessplay_core::types::SeriesPreference>>,
    view: &StateView,
) {
    let empty = BTreeMap::new();
    let previous = previous.unwrap_or(&empty);
    for (key @ (user, entry), now) in &view.series_preference {
        let was = previous.get(key);
        if was == Some(now) {
            continue;
        }
        let prior = was.map_or(SeriesWatchState::Maybe, |pref| pref.state);
        let name = view
            .list_entries
            .get(entry)
            .map_or("<missing List entry>", |list| list.name.as_str());
        let set_by = now.set_by.as_ref().unwrap_or(user);
        let implied = list_implied_pref(view, *entry, user);
        let cause = if now.set_by.is_some() {
            "explicit change by another user"
        } else if was.is_none() && implied == Some(now.state) {
            "initial List watchers assignment"
        } else {
            "self action or local automation"
        };
        let watchers = view.list_entries.get(entry).map(|list| &list.watchers);
        tracing::info!(
            %user,
            entry = entry.0,
            %name,
            previous = ?prior,
            current = ?now.state,
            %set_by,
            %cause,
            list_implied = ?implied,
            list_watchers = ?watchers,
            "series preference changed"
        );
    }
}

/// Peers with the now-playing file loaded, with their position samples
/// ([`derive::loaded_positions`], the one eligibility rule): the only set
/// drift correction keys on.
fn same_file_positions(
    view: &StateView,
    peers: &[PeerInfo],
) -> Vec<(UserId, dessplay_core::types::PlaybackPosition)> {
    match view.now_playing {
        Some(file) => derive::loaded_positions(view, peers, file),
        None => Vec::new(),
    }
}

/// Where a `Load` of now-playing should resume: the file's group saved
/// position, or `None` to start at zero (design.md, Playback Rules: Saved
/// position). The server writes it whenever the group stops watching a
/// file, so this covers both an abandoned file and a session that ended
/// mid-episode. Raw position samples are deliberately not consulted: each
/// user's register holds only their latest file, so an absent user's
/// sample for this one is arbitrarily stale.
fn resume_point(view: &StateView) -> Option<u64> {
    let now_playing = view.now_playing?;
    view.saved_position
        .get(&now_playing)
        .copied()
        .filter(|&millis| millis > 0)
}

/// Format an in-video position as `MM:SS` (or `H:MM:SS` past an hour),
/// for the "skipped to" line. Local to the session layer (the UI's
/// `props::mmss` is the same idea but lives behind the UI boundary).
fn fmt_mmss(millis: u64) -> String {
    let total = millis / 1000;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Display name for a now-playing file: the playlist filename, else the
/// file-catalog filename, else the hash.
fn now_playing_name(view: &StateView, file: Ed2kHash) -> String {
    view.filename_of(file)
        .map(str::to_owned)
        .unwrap_or_else(|| file.to_string())
}

/// The "Waiting for …" OSD line: every current blocker with a short
/// reason, in peer-list (username) order. `None` when nobody blocks.
fn blocker_summary(view: &StateView, peers: &[PeerInfo]) -> Option<String> {
    let blockers = derive::playback_blockers(view, peers);
    if blockers.is_empty() {
        return None;
    }
    let parts: Vec<String> = blockers
        .iter()
        .map(|b| {
            let reason = match b.reason {
                derive::BlockReason::Paused => "paused".to_string(),
                derive::BlockReason::FileMissing => "missing file".to_string(),
                derive::BlockReason::Downloading => {
                    let progress = view.now_playing.and_then(|file| {
                        view.file_availability.get(&(b.user.clone(), file)).copied()
                    });
                    match progress {
                        Some(FileAvailability::Downloading { progress_bps }) => {
                            format!("downloading {}%", progress_bps / 100)
                        }
                        _ => "downloading".to_string(),
                    }
                }
                derive::BlockReason::CommittedAbsent => "committed, away".to_string(),
            };
            format!("{} ({reason})", b.user)
        })
        .collect();
    Some(format!("Waiting for {}", parts.join(", ")))
}

/// The outage grace as the narrator words it ("3 minutes").
fn grace_span() -> String {
    let minutes = derive::OUTAGE_GRACE_MILLIS / 60_000;
    if minutes == 1 {
        "a minute".to_string()
    } else {
        format!("{minutes} minutes")
    }
}

/// One user's presence as the narrator diffs it: their stage, and whether
/// they are absent inside an outage grace window.
type NarratedPresence = (dessplay_core::net::Presence, bool);

/// The narration line for a single presence transition, if any. `me`
/// gets second-person lines: our own entry changes only when our link
/// drops (the client lists itself Lost while offline) and comes back.
fn presence_line(
    user: &UserId,
    me: &UserId,
    was: Option<NarratedPresence>,
    now: Option<NarratedPresence>,
) -> Option<String> {
    use dessplay_core::net::Presence::{Departed, Lost, Present};
    let mine = user == me;
    match (was, now) {
        // Appears (new, or returning from Departed) as a live peer.
        (None | Some((Departed, _)), Some((Present, _))) => Some(format!("{user} joined")),
        // Recovered from a glitch (inside the window, nobody ever paused).
        (Some((Lost, _)), Some((Present, _))) if mine => Some("Reconnected".to_string()),
        (Some((Lost, _)), Some((Present, _))) => Some(format!("{user} is back")),
        // Dropped mid-play: the group dead-reckons through the outage.
        (Some((Present, _)), Some((Lost, true))) if mine => Some(format!(
            "Your connection dropped — playing on for {}",
            grace_span()
        )),
        (Some((Present, _)), Some((Lost, true))) => Some(format!(
            "{user}'s connection dropped — playing on for {}; pause and seek are locked",
            grace_span()
        )),
        // Dropped while already paused.
        (Some((Present, _)), Some((Lost, false))) if mine => {
            Some("Your connection dropped".to_string())
        }
        (Some((Present, _)), Some((Lost, false))) => {
            Some(format!("{user}'s connection dropped — everyone paused"))
        }
        // The window closed with them still away: it ran out (everyone
        // paused), or playback stopped anyway (EOF), which reads the same.
        (Some((p0, true)), Some((p1, false))) if p0 != Present && p1 != Present => Some(if mine {
            "Still no connection — paused".to_string()
        } else {
            format!("{user} is still away — playback paused")
        }),
        // Gone: departed (60s) or removed from the list (graceful quit).
        (Some((Present | Lost, _)), Some((Departed, _)) | None) => Some(format!("{user} left")),
        _ => None,
    }
}

/// The overlay line while an outage grace window is open and nobody
/// blocks: why the video is playing on and the controls are locked.
fn grace_summary(peers: &[PeerInfo], me: &UserId) -> Option<String> {
    let grace = derive::outage_grace(peers)?;
    Some(if grace.user == *me {
        "Connection lost — playing on".to_string()
    } else {
        format!(
            "{}'s connection dropped — playing on; pause and seek are locked",
            grace.user
        )
    })
}

/// The line for a refused pause, seek or file change: what was refused,
/// who we are waiting on, and for how long. `now` is shared-clock millis
/// (the window's own domain).
pub fn grace_refused_line(
    refusal: GraceRefusal,
    grace: &derive::OutageGrace,
    me: &UserId,
    now: u64,
) -> String {
    let what = match refusal {
        GraceRefusal::Pause => "pause",
        GraceRefusal::Seek => "seek",
        GraceRefusal::FileChange => "change the file",
    };
    let secs = grace.until.saturating_sub(now).div_ceil(1000);
    let left = format!("{}:{:02}", secs / 60, secs % 60);
    if grace.user == *me {
        format!("Can't {what} while reconnecting ({left} left)")
    } else {
        format!(
            "Can't {what} for {left} — {}'s connection dropped; playing on so they can catch up",
            grace.user
        )
    }
}

impl PlayerWiring {
    /// A fresh wiring for `me`.
    pub fn new(me: UserId) -> Self {
        PlayerWiring {
            me,
            resolved: HashMap::new(),
            pending_resolve: HashMap::new(),
            loaded: None,
            last_synced: None,
            chat_seen: None,
            // A player that has never been sent an overlay shows none,
            // so the no-blocker, nothing-loaded key starts as delivered.
            blocker_overlay_sent: Some((None, None)),
            grace: None,
            lookups_requested: HashSet::new(),
            watcher_prefs_written: HashSet::new(),
            watched_recorded: HashSet::new(),
            series_known_checked: HashSet::new(),
            copy_offer_checked: HashSet::new(),
            copy_offer_pending: HashSet::new(),
            deferred_series_known: HashMap::new(),
            eviction_started: false,
            last_now_playing: None,
            prefetching: HashSet::new(),
            awaiting_source: HashSet::new(),
            narrator: None,
            auto_download: true,
            drift_high_snapshots: 0,
            partial_load_failed: HashMap::new(),
            last_position: None,
            verified_position: None,
            eof_recovery: None,
            state_adopted: false,
            index_cache: CatalogEpisodeIndexCache::new(),
        }
    }

    /// A synced state has been loaded from disk or adopted from the
    /// server this session: the view is now the group's truth, not the
    /// transient emptiness of a fresh (or just-reset) replica. Gates
    /// eviction — a pass planned from a pre-adoption view protects
    /// nothing and would delete cached media the real playlist still
    /// references (2026-08-21 review). Monotonic: adoption is never
    /// un-learned within a session.
    pub fn note_state_adopted(&mut self) {
        self.state_adopted = true;
    }

    /// Set whether automatic downloading is enabled (the `auto_download`
    /// setting). Builder form for the production wiring; tests set the
    /// field directly.
    pub fn with_auto_download(mut self, enabled: bool) -> Self {
        self.auto_download = enabled;
        self
    }

    /// A re-derived `SyncTo` was dropped on a full player channel:
    /// forget the dedup sample so the next snapshot re-sends it even if
    /// the authority's sample hasn't changed (it may not, while paused).
    fn forget_last_synced(&mut self) {
        self.last_synced = None;
    }

    /// A `SetBlockerOverlay` was dropped on a full player channel:
    /// forget the dedup key so the next snapshot re-sends the overlay
    /// (blocker changes are sparse, so a silent drop could otherwise
    /// leave a stale "Waiting for …" line up indefinitely).
    fn forget_blocker_overlay(&mut self) {
        self.blocker_overlay_sent = None;
    }

    /// Derive the chat log's [system messages](design.md, System
    /// Messages) by diffing this snapshot against the previous one:
    /// joins/leaves, pause/resume/away, not-watching/watching of the
    /// now-playing series, seeks over 5s, and new-file selections. All
    /// are local-only [`Directive::SystemLine`]s — never synced (every
    /// client derives the same lines from the same synced inputs).
    ///
    /// The first snapshot is a baseline (no narration); a diff producing
    /// more than [`NARRATOR_BURST_CAP`] lines is read as a wholesale
    /// replacement (reconnect / compaction) and suppressed.
    fn narrate(&mut self, view: &StateView, peers: &[PeerInfo]) -> Vec<Directive> {
        let prev = self.narrator.take();
        let current = self.narrator.insert(NarratorState::capture(view, peers));
        let Some(prev) = prev else {
            // First snapshot: baseline only for chat, but record existing
            // preferences so a restart tells us the state was restored
            // rather than changed during this process lifetime.
            log_series_preference_changes(None, view);
            return vec![];
        };
        log_series_preference_changes(Some(&prev.series_preference), view);
        let mut lines: Vec<String> = Vec::new();

        // New now-playing file. The EOF-advance signature (the prior
        // file's watched flag flipping true) distinguishes an automatic
        // advance from a manual selection.
        if prev.now_playing != view.now_playing
            && let Some(file) = view.now_playing
        {
            let name = now_playing_name(view, file);
            let eof = prev.now_playing.is_some_and(|prev_file| {
                !prev.now_playing_watched && view.watched.get(&prev_file) == Some(&true)
            });
            lines.push(if eof {
                format!("Up next: {name}")
            } else {
                format!("Now playing: {name}")
            });
        }

        // An explicit user seek on the unchanged file. `event_at` makes
        // repeated identical seeks distinct; ordinary position reports and
        // automatic load/drift seeks cannot enter this branch.
        if prev.now_playing == view.now_playing
            && let Some(seek) = &current.user_seek
            && prev.user_seek.as_ref().map(|old| old.event_at) != Some(seek.event_at)
            && seek.from_millis.abs_diff(seek.to_millis) > SEEK_NARRATE_MILLIS
        {
            lines.push(format!(
                "{} skipped {} → {}",
                seek.user,
                fmt_mmss(seek.from_millis),
                fmt_mmss(seek.to_millis)
            ));
        }

        // Manual override changes (pause / resume / away / back), keyed by
        // the affected user; Away carries who set it. "Paused"/"unpaused"
        // are reserved for transitions that actually stop/start the video
        // (#17): a pause while nothing was playing is "not ready", and a
        // play press that doesn't start playback (others still block) is
        // "ready" — the intent latch means playback then starts without a
        // further override change, narrated by whoever clears last.
        let active_now = current.active;
        let users = prev
            .manual_override
            .keys()
            .chain(view.manual_override.keys())
            .collect::<std::collections::BTreeSet<_>>();
        for user in users {
            let was = prev.manual_override.get(user).and_then(Option::as_ref);
            let now = view.manual_override.get(user).and_then(Option::as_ref);
            if was == now {
                continue;
            }
            match now {
                Some(ManualState::Paused) => lines.push(if prev.active {
                    format!("{user} paused")
                } else {
                    format!("{user} is not ready")
                }),
                Some(ManualState::Away { set_by })
                    if !matches!(was, Some(ManualState::Away { .. })) =>
                {
                    lines.push(if set_by == user {
                        format!("{user} is away")
                    } else {
                        format!("{set_by} marked {user} away")
                    });
                }
                None => lines.push(match was {
                    Some(ManualState::Paused) if active_now => format!("{user} unpaused"),
                    Some(ManualState::Paused) => format!("{user} is ready"),
                    _ => format!("{user} is back"),
                }),
                _ => {}
            }
        }

        // Watch-preference change for the *now-playing* series (the /skip,
        // /ready, Ctrl-R surface). Scoping to now-playing keeps the List's
        // bulk auto-writes for other series out of the chat. Initial
        // List-derived preferences are suppressed below for every client.
        if let Some(file) = view.now_playing
            && let Some(entry) =
                dessplay_core::series_identity::resolve_series_entry_for_file(view, file)
        {
            for (key @ (user, _), now) in view
                .series_preference
                .iter()
                .filter(|((_, e), _)| *e == entry)
            {
                let was = prev.series_preference.get(key);
                if was == Some(now) {
                    continue;
                }
                // Skip a List-derived auto-write — but *only* the initial
                // `None -> value` transition it produces, not every later
                // change. The auto-write fires once per (user, linked
                // series) and writes the value the synced List entry implies
                // for that user (Watching for a watcher, NotWatching
                // otherwise). `was.is_none()` is its signature; a subsequent
                // manual /watch / /maybe / /skip is a value->value diff and
                // still narrates. Deriving the implied value from the synced
                // `list_entries` (rather than the per-client
                // `watcher_prefs_written`) is what keeps narration a pure
                // function of synced state: every client suppresses the same
                // lines (design.md, System Messages — "every client diffs
                // the same synced inputs ... narrates the same lines").
                if was.is_none() && Some(now.state) == list_implied_pref(view, entry, user) {
                    continue;
                }
                // Coalesce the become_ready (Ctrl-R / /ready) action: it
                // clears the manual override AND flips NotWatching -> Maybe
                // in one action. The override-clear already narrates ("X
                // unpaused" / "X is back"), so suppress the redundant "set to
                // maybe" when this same user's override was cleared in this
                // same diff (design.md, System Messages: one line per action).
                // Derived from synced state (prev/view), so consistent across
                // clients.
                let override_cleared = prev
                    .manual_override
                    .get(user)
                    .and_then(Option::as_ref)
                    .is_some()
                    && view
                        .manual_override
                        .get(user)
                        .and_then(Option::as_ref)
                        .is_none();
                let Some(name) = view.list_entries.get(&entry).map(|e| &e.name) else {
                    continue;
                };
                // Attribution: the real setter when recorded (design.md
                // #7/#13 — `n` on the Users pane, `/skip <name>`), else the
                // subject themself (every self-directed write and system
                // auto-write, unchanged from before this feature existed).
                let by = now.set_by.as_ref().unwrap_or(user);
                match now.state {
                    SeriesWatchState::NotWatching => {
                        lines.push(format!("{user} set to not-watching {name} (by {by})"))
                    }
                    SeriesWatchState::Watching => {
                        lines.push(format!("{user} is committed to {name} (by {by})"))
                    }
                    SeriesWatchState::Maybe if !override_cleared => {
                        lines.push(format!("{user} set {name} to maybe (by {by})"))
                    }
                    SeriesWatchState::Maybe => {}
                }
            }
        }

        // Acknowledged a committed-absent blocker of the now-playing file:
        // a new `(now_playing, user)` pair (the per-file "play anyway").
        if let Some(file) = view.now_playing {
            for ack @ (acked_file, user) in &view.acknowledged_absent {
                if *acked_file == file && !prev.acknowledged_absent.contains(ack) {
                    lines.push(format!("Playing past {user} (committed, away)"));
                }
            }
        }

        // The unpause after an outage pause lined everyone up behind the
        // furthest-behind viewer: say why the ahead players jumped back.
        if let Some(user) = &current.anchor
            && prev.anchor.as_ref() != Some(user)
        {
            lines.push(if *user == self.me {
                "Picking up from your position so nobody misses anything".to_string()
            } else {
                format!("Picking up from {user}'s position so nobody misses anything")
            });
        }

        // Presence changes (join / leave / lost / back), seeders excluded.
        let peer_users = prev
            .peers
            .keys()
            .chain(current.peers.keys())
            .collect::<std::collections::BTreeSet<_>>();
        for user in peer_users {
            let narrated = |state: &NarratorState| {
                state
                    .peers
                    .get(user)
                    .map(|presence| (*presence, state.graced.contains(user)))
            };
            if let Some(line) = presence_line(user, &self.me, narrated(&prev), narrated(current)) {
                lines.push(line);
            }
        }

        // A wholesale replacement (reconnect / compaction) trips the cap.
        if lines.len() > NARRATOR_BURST_CAP {
            return vec![];
        }
        lines
            .into_iter()
            .map(|text| Directive::SystemLine { text })
            .collect()
    }

    /// If the now-playing file is missing and has metadata, ask the file
    /// actor whether its series is personally known (once per file).
    /// The answer drives the missing-file branch in [`Self::on_series_known`].
    fn maybe_check_series_known(&mut self, view: &StateView) -> Vec<Directive> {
        let Some(file) = view.now_playing else {
            return vec![];
        };
        let missing = matches!(
            self.resolved.get(&file),
            Some(Resolution::NotFound) | Some(Resolution::HashMismatch(_))
        );
        if !missing || self.series_known_checked.contains(&file) {
            return vec![];
        }
        // Need metadata to identify the series; before it arrives we
        // simply block (a Missing file gates), and re-check when it does.
        let Some(Some(metadata)) = view.anidb_metadata.get(&file) else {
            return vec![];
        };
        self.series_known_checked.insert(file);
        vec![Directive::CheckSeriesKnown {
            file,
            series_id: metadata.series_id,
            series_name: metadata.series_name.clone(),
        }]
    }

    /// With auto-download off, a missing now-playing file has no automatic
    /// path to Ready — offer the user their own plausible local copies
    /// (proposal 2026-08-31-local-copy-offer). Derived from state rather
    /// than hooked on the advance event, so every arrival channel — EOF
    /// advance, manual select, startup with the file already missing, a
    /// mapping pruned mid-session — lands here. Gated like
    /// [`Self::maybe_check_series_known`] on metadata having arrived (the
    /// same-episode branch needs the target's identity; the register
    /// always becomes `Some` once the server answers, real hit or
    /// filename fallback), and skipped for a series the user opted out
    /// of — a NotWatching user isn't blocking and doesn't want a dialog.
    fn maybe_offer_local_copies(&mut self, view: &StateView) -> Vec<Directive> {
        if self.auto_download {
            return vec![];
        }
        let Some(file) = view.now_playing else {
            return vec![];
        };
        let missing = matches!(
            self.resolved.get(&file),
            Some(Resolution::NotFound) | Some(Resolution::HashMismatch(_))
        );
        if !missing || self.copy_offer_checked.contains(&file) {
            return vec![];
        }
        if !matches!(view.anidb_metadata.get(&file), Some(Some(_))) {
            return vec![];
        }
        if derive::series_watch_for_file(view, &self.me, file)
            == dessplay_core::types::SeriesWatchState::NotWatching
        {
            return vec![];
        }
        let Some(filename) = view.filename_of(file).map(str::to_owned) else {
            return vec![];
        };
        self.copy_offer_checked.insert(file);
        tracing::info!(%file, "missing now-playing with auto-download off; looking for local copies to offer");
        vec![Directive::OfferLocalCopies { file, filename }]
    }

    /// The run loop found candidates and opened the offer modal: while it
    /// is on screen, the unknown-series auto-NotWatching decision defers
    /// (see [`Self::on_series_known`]).
    pub fn note_copy_offer_shown(&mut self, file: Ed2kHash) {
        self.copy_offer_pending.insert(file);
    }

    /// The offer ended without a mapping — dismissed by the user, or
    /// never shown because no candidate qualified. Replays any deferred
    /// known-series answer, restoring today's behavior (a known series
    /// stays Missing; an unknown one auto-marks NotWatching with the
    /// placeholder). A mapping instead resolves the file Verified, which
    /// drops the deferral in [`Self::on_resolved`].
    pub fn on_copy_offer_closed(
        &mut self,
        file: Ed2kHash,
        view: &StateView,
        peers: &[PeerInfo],
    ) -> Vec<Directive> {
        self.copy_offer_pending.remove(&file);
        match self.deferred_series_known.remove(&file) {
            Some((series, known)) => self.on_series_known(file, series, known, view, peers),
            None => vec![],
        }
    }

    /// Start/refresh downloads for missing files we want: the now-playing
    /// file plus a small **prefetch** window of queued entries ahead of
    /// it (design.md, Pre-fetching), so next episodes arrive before they
    /// are needed. Each download is idempotent in the file actor; sources
    /// are present peers (interactive or seeder) advertising the file
    /// Ready. Watched/already-local entries are skipped.
    /// Present peers (not us) advertising `file` Ready — the sources a
    /// download can pull from. Used both to start downloads and to
    /// decide a missing file is obtainable (so it downloads rather than
    /// flipping us to NotWatching).
    /// Present peers (not us) we may pull `file` from, with preference
    /// tiers for seeder-relayed fanout:
    /// - A present `Role::Seeder` advertising `Ready` → preferred complete.
    /// - A present `Role::Seeder` advertising `Downloading` /
    ///   `DownloadingPlayable` → preferred partial (serves verified blocks
    ///   as they arrive from the uploader, keeping a slow interactive
    ///   uploader at ~1× total upload).
    /// - A present `Role::Interactive` advertising `Ready` → fallback.
    ///
    /// A utility seeder-role node such as `oracle` writes no
    /// `FileAvailability` entry at all (`None`), so it is excluded.
    fn download_sources(
        &self,
        view: &StateView,
        peers: &[PeerInfo],
        file: Ed2kHash,
    ) -> Vec<crate::download::DownloadSource> {
        use crate::download::DownloadSource;
        use dessplay_core::net::Role;
        peers
            .iter()
            .filter(|p| {
                p.username != self.me && p.presence == dessplay_core::net::Presence::Present
            })
            .filter_map(|p| {
                let avail = view.file_availability.get(&(p.username.clone(), file))?;
                match (p.role, avail) {
                    (Role::Seeder, FileAvailability::Ready) => {
                        Some(DownloadSource::preferred_ready(p.username.clone()))
                    }
                    (
                        Role::Seeder,
                        FileAvailability::Downloading { .. }
                        | FileAvailability::DownloadingPlayable { .. },
                    ) => Some(DownloadSource::preferred_partial(p.username.clone())),
                    (Role::Interactive, FileAvailability::Ready) => {
                        Some(DownloadSource::ready(p.username.clone()))
                    }
                    _ => None,
                }
            })
            .collect()
    }

    /// Project the playlist into tonight's concrete files, ensuring an
    /// actively playing file stays present even if its series was lowered
    /// to `N == 0` or its entry was removed mid-episode (so active partial
    /// downloads, resolution, and eviction protection are never killed
    /// mid-watch).
    fn resolved_with_now_playing(&mut self, view: &StateView) -> Vec<ResolvedPlaylistFile> {
        let index = self.index_cache.get(view);
        let mut resolved = series_order::resolve_playlist_files(view, index);
        if let Some(np) = view.now_playing
            && !resolved.iter().any(|r| r.hash == np)
            && let Some(info) = view.file_info(np)
        {
            resolved.insert(
                0,
                ResolvedPlaylistFile {
                    entry_id: view.now_playing_entry.unwrap_or(PlaylistEntryId::File(np)),
                    hash: np,
                    filename: info.filename,
                    size_bytes: info.size_bytes,
                    duration_millis: info.duration_millis,
                    slot_index: 0,
                },
            );
        }
        resolved
    }

    /// Projected playlist files we want local, in download-priority order:
    /// every unwatched entry, plus now-playing itself regardless of the
    /// watched flag (a rewatch is a watch), minus entries whose series
    /// we've marked NotWatching — no point fetching a show we've opted
    /// out of. Ranked around now-playing by
    /// [`derive::anchored_download_order_for_entry`]: nearest-after first,
    /// the entries behind the cursor last (design.md, Pre-fetching).
    fn wanted_entries<'a>(
        &self,
        view: &StateView,
        resolved: &'a [ResolvedPlaylistFile],
    ) -> Vec<&'a ResolvedPlaylistFile> {
        derive::anchored_download_order_for_entry(
            resolved,
            view.now_playing_entry,
            view.now_playing,
        )
        .into_iter()
        .filter(|e| {
            (Some(e.hash) == view.now_playing || view.watched.get(&e.hash) != Some(&true))
                && derive::series_watch_for_file(view, &self.me, e.hash)
                    != dessplay_core::types::SeriesWatchState::NotWatching
        })
        .collect()
    }

    fn plan_download(
        &mut self,
        view: &StateView,
        resolved: &[ResolvedPlaylistFile],
        peers: &[PeerInfo],
    ) -> Vec<Directive> {
        // Auto-download disabled (the `auto_download` setting): never fetch
        // file contents from peers — neither the prefetch window nor the
        // missing now-playing file. The client relies on its own library;
        // a missing unknown-series file resolves to NotWatching in
        // `on_series_known` rather than waiting on a download.
        // The empty want-set still goes out: it is what cancels any
        // download in flight when the setting is switched off.
        if !self.auto_download {
            self.prefetching.clear();
            self.awaiting_source.clear();
            return vec![Directive::SetDownloads {
                wanted: vec![],
                now_playing: view.now_playing,
            }];
        }
        // Collect the want-set up front so the `view` borrow is released
        // before we touch the per-file log-tracking sets (`&mut self`).
        // Watching / Maybe / no-metadata entries download; NotWatching
        // series are filtered by `wanted_entries`. (A NotWatching file
        // already local still loads.)
        let wanted: Vec<(Ed2kHash, u64)> = self
            .wanted_entries(view, resolved)
            .iter()
            .map(|e| (e.hash, e.size_bytes))
            .collect();
        let wanted_set: HashSet<Ed2kHash> = wanted.iter().map(|(h, _)| *h).collect();
        // Forget files that have fallen out of the want-set, so a later
        // re-entry logs its decision afresh.
        self.prefetching.retain(|f| wanted_set.contains(f));
        self.awaiting_source.retain(|f| wanted_set.contains(f));

        // The whole ranking goes out, including entries that are local
        // or still resolving (`fetch: None`): they are ranked and, while
        // wanted, never cancelled — a pending resolution must not kill
        // a download in flight.
        let mut out = Vec::with_capacity(wanted.len());
        let awaiting_before = self.awaiting_source.len();
        for (file, size_bytes) in wanted {
            // Have it, or not resolved yet: no fetch. The watched flag
            // does *not* gate this — a wanted entry is one we intend to
            // watch, redownload included (design.md, Pre-fetching).
            if matches!(
                self.resolved.get(&file),
                Some(Resolution::Verified(_)) | None
            ) {
                self.prefetching.remove(&file);
                self.awaiting_source.remove(&file);
                out.push(WantedDownload { file, fetch: None });
                continue;
            }
            let sources = self.download_sources(view, peers, file);
            if sources.is_empty() {
                // A wanted file no present peer can serve — still
                // emitted (the peer path treats an empty source set as
                // the ordinary awaiting-source state and picks up a
                // source from a later refresh), but tracked as the
                // diagnostic signal for "why isn't this prefetching?".
                // Per-file at debug (a whole-playlist want-set can stall
                // many files at once); the aggregate info line below
                // fires when the count moves.
                self.prefetching.remove(&file);
                if self.awaiting_source.insert(file) {
                    tracing::debug!(
                        %file,
                        "prefetch: no present peer has this file Ready; awaiting a source"
                    );
                }
            } else {
                self.awaiting_source.remove(&file);
                // `StartDownload` is re-emitted every snapshot to refresh
                // the source set (idempotent in the file actor); log only
                // the transition into downloading.
                if self.prefetching.insert(file) {
                    tracing::info!(%file, sources = sources.len(), "prefetch: starting download");
                }
            }
            out.push(WantedDownload {
                file,
                fetch: Some(DownloadFetch {
                    size_bytes,
                    sources,
                    play_chunk: self.play_anchor_chunk(view, file, size_bytes),
                }),
            });
        }
        if self.awaiting_source.len() != awaiting_before && !self.awaiting_source.is_empty() {
            tracing::info!(
                count = self.awaiting_source.len(),
                "prefetch: wanted files awaiting a source"
            );
        }
        vec![Directive::SetDownloads {
            wanted: out,
            now_playing: view.now_playing,
        }]
    }

    /// The chunk our playback is at within `file`, anchoring the download
    /// scheduler's sequential window and the playable check. Only our own
    /// player's file-attributed position counts; a file we aren't playing
    /// (a prefetch, or now-playing before the partial load) anchors at 0.
    /// Time maps to bytes proportionally — deliberately approximate, the
    /// 20% window exists to absorb variable bitrate (design.md, File
    /// State).
    fn play_anchor_chunk(&self, view: &StateView, file: Ed2kHash, size_bytes: u64) -> u32 {
        let Some((position_file, position_millis)) = self.last_position else {
            return 0;
        };
        if position_file != file || size_bytes == 0 {
            return 0;
        }
        let Some(duration) = view.duration_of(file) else {
            return 0;
        };
        let frac = (position_millis as f64 / duration.get() as f64).clamp(0.0, 1.0);
        let byte = (frac * size_bytes as f64) as u64;
        (byte / dessplay_core::net::CHUNK_SIZE) as u32
    }

    /// Build a cache-eviction pass from the synced view. Protected =
    /// every unwatched playlist entry plus now-playing (the latter
    /// unconditionally, covering a group-watched now-playing rewatch).
    /// The `evictable` rule already shields unwatched files, so protecting
    /// them here is explicit belt-and-suspenders; the load-bearing case is
    /// now-playing. A watched playlist entry behind the group's progress is
    /// deliberately left evictable.
    fn plan_eviction(&self, view: &StateView, resolved: &[ResolvedPlaylistFile]) -> Directive {
        let playlist: HashSet<Ed2kHash> = resolved.iter().map(|e| e.hash).collect();
        let mut protected: HashSet<Ed2kHash> = resolved
            .iter()
            .filter(|e| view.watched.get(&e.hash) != Some(&true))
            .map(|e| e.hash)
            .collect();
        if let Some(now) = view.now_playing {
            protected.insert(now);
        }
        let group_watched: HashSet<Ed2kHash> = view
            .watched
            .iter()
            .filter(|(_, watched)| **watched)
            .map(|(hash, _)| *hash)
            .collect();
        Directive::RunEviction {
            protected,
            group_watched,
            playlist,
        }
    }

    /// React to the file actor's known-series answer (design.md, File
    /// State, missing-file branch). Known series stay Missing (you
    /// should have the file). For an *unknown* series we auto-mark
    /// NotWatching — but only when there is an AniDB series id at all
    /// (this is "is the series known", a different question from Series
    /// Identity's file->entry resolution); a no-id file keeps blocking,
    /// with the manual not-watching action as the escape hatch. A
    /// pre-existing preference (a manual choice) is never overridden.
    pub fn on_series_known(
        &mut self,
        file: Ed2kHash,
        series: Option<dessplay_core::types::AniDbSeriesId>,
        known: bool,
        view: &StateView,
        peers: &[PeerInfo],
    ) -> Vec<Directive> {
        // A local-copy offer is on screen for this file: defer the whole
        // decision (the NotWatching write *and* its placeholder) until
        // the offer closes — the user must not be auto-marked NotWatching
        // under a dialog asking whether they want to watch their own copy
        // (proposal 2026-08-31-local-copy-offer). Replayed by
        // [`Self::on_copy_offer_closed`]; dropped if a chosen mapping
        // resolves the file Verified first.
        if self.copy_offer_pending.contains(&file) {
            tracing::debug!(%file, "known-series answer deferred behind the local-copy offer");
            self.deferred_series_known.insert(file, (series, known));
            return vec![];
        }
        if known {
            return vec![];
        }
        if series.is_none() {
            // No series id: stays Missing/blocking (option B). The
            // placeholder would contradict the blocking state, so none.
            return vec![];
        };
        // A pre-existing preference is a manual choice and wins: if the
        // user chose to watch this series, they block legitimately on
        // the missing file (no auto-NotWatching, no placeholder). No
        // entry yet trivially means no preference yet either -- read-only,
        // no auto-create here (that's only worth doing once we actually
        // decide to write NotWatching below).
        if let Some(entry) =
            dessplay_core::series_identity::resolve_series_entry_for_file(view, file)
            && view
                .series_preference
                .contains_key(&(self.me.clone(), entry))
        {
            return vec![];
        }
        // Obtainable from a peer (e.g. the seeder)? Then it will
        // download — don't write a sticky NotWatching; just show the
        // placeholder while it arrives. (Residual race: if the source's
        // Ready hasn't synced when this fires we may still write
        // NotWatching once; the Users-pane downloading display masks it
        // and Ctrl-r clears it.) With auto_download off the file will
        // never download, so it counts as unobtainable and flips to
        // NotWatching below.
        if self.auto_download && !self.download_sources(view, peers, file).is_empty() {
            tracing::debug!("missing file is downloadable; not marking NotWatching");
            let mut out = vec![];
            if view.now_playing == Some(file) {
                out.push(Directive::RenderPlaceholder {
                    file,
                    lines: placeholder_lines(view, peers, file),
                });
            }
            return out;
        }
        let Some((entry, create)) = resolve_or_create_series_entry(view, file) else {
            return vec![];
        };
        let name = view
            .list_entries
            .get(&entry)
            .map_or("<new List entry>", |list| list.name.as_str());
        tracing::info!(
            user = %self.me,
            %file,
            series = series.map(|id| id.0),
            entry = entry.0,
            %name,
            auto_download = self.auto_download,
            reason = "unknown series and no usable source",
            "automatically marking series NotWatching"
        );
        let mut out: Vec<Directive> = create.into_iter().map(Directive::Mutate).collect();
        out.push(Directive::Mutate(Mutation::SetSeriesPreference {
            user: self.me.clone(),
            entry,
            pref: dessplay_core::types::SeriesWatchState::NotWatching,
            set_by: None,
        }));
        // Show the placeholder instead of a stale frame / blank window.
        if view.now_playing == Some(file) {
            out.push(Directive::RenderPlaceholder {
                file,
                lines: placeholder_lines(view, peers, file),
            });
        }
        out
    }

    /// If the now-playing file has crossed the 85% watched threshold and
    /// hasn't been recorded yet, emit a [`Directive::RecordWatched`].
    /// Driven by position ticks; idempotent per file per session.
    fn maybe_record_watched(&mut self, view: &StateView, position_millis: u64) -> Vec<Directive> {
        let Some(file) = view.now_playing else {
            return vec![];
        };
        if self.watched_recorded.contains(&file) {
            return vec![];
        }
        let Some(duration) = view.duration_of(file) else {
            return vec![]; // can't judge the threshold without a duration
        };
        if (position_millis as f64) < derive::WATCHED_FRACTION * duration.get() as f64 {
            return vec![];
        }
        let filename = view
            .filename_of(file)
            .map(str::to_owned)
            .unwrap_or_else(|| file.to_string());
        self.watched_recorded.insert(file);
        let metadata = view.anidb_metadata.get(&file).and_then(|m| m.as_ref());
        vec![Directive::RecordWatched {
            file,
            series_id: metadata.and_then(|m| m.series_id),
            series_name: metadata.map(|m| m.series_name.clone()),
            filename,
        }]
    }

    /// A verified local copy of `file` exists at `path` (we hashed it
    /// ourselves, or a download completed): skip the matcher.
    /// `assembled_in_place` says whether the bytes at `path` are the
    /// very inode a loaded partial's player has open (the download's
    /// own completion) — anything else (browse import, hash-add) placed
    /// a fresh inode, and a loaded partial at the same path is a
    /// deleted, truncated orphan that must be reloaded: path equality
    /// never implies content identity (2026-08-20 review; the orphan's
    /// EOF advanced the whole group mid-episode).
    pub fn note_local_file(
        &mut self,
        file: Ed2kHash,
        path: PathBuf,
        assembled_in_place: bool,
    ) -> Vec<Directive> {
        self.pending_resolve.remove(&file);
        if let Some(l) = self.loaded.as_mut()
            && l.file == file
            && l.path == path
            && l.partial
        {
            if assembled_in_place {
                if self.eof_recovery.take_if(|(f, _)| *f == file).is_some() {
                    // The completion landed while a rejected phantom
                    // EOF was outstanding: mpv is (or may be) parked at
                    // the phantom end, and with `--keep-open` and no
                    // reload it will never produce another EOF — the
                    // exact 2026-08-20 wedge (2026-08-21 review). Drop
                    // `loaded` so the next snapshot's resolve branch
                    // re-issues a proper `Load` of the now-complete
                    // file; drift correction then walks it back to the
                    // group position.
                    self.loaded = None;
                } else {
                    // The download we were playing completed in place:
                    // the loaded copy is the verified one now — no
                    // reload, but the partial gating (EOF epsilon) no
                    // longer applies.
                    l.partial = false;
                }
            } else {
                // Same path, different inode: we no longer hold the
                // video. Dropping `loaded` closes the group-speaking
                // gates at once (the orphan's EOF cannot advance the
                // group) and the next snapshot's resolve branch
                // re-issues the Load for the fresh copy.
                self.loaded = None;
            }
        }
        self.partial_load_failed.remove(&file);
        self.resolved.insert(file, Resolution::Verified(path));
        vec![Directive::Mutate(Mutation::SetFileAvailability {
            file,
            availability: FileAvailability::Ready,
        })]
    }

    /// Request an AniDB lookup for `info.hash` if it still lacks metadata
    /// and we haven't requested it this session. The server records the
    /// file's identity (filename + size) in the broadcast file catalog
    /// when it drains the request, so the file becomes addable group-wide.
    fn maybe_request_lookup(
        &mut self,
        info: dessplay_core::types::FileHashInfo,
        view: &StateView,
        out: &mut Vec<Directive>,
    ) {
        let missing = view
            .anidb_metadata
            .get(&info.hash)
            .is_none_or(|meta| meta.is_none());
        if missing && self.lookups_requested.insert(info.hash) {
            out.push(Directive::Mutate(Mutation::RequestLookup { info }));
        }
    }

    /// The media-library scan reported indexed files: request AniDB
    /// lookups for any still lacking metadata. The scan re-reports
    /// cache-hit files every pass, so this naturally re-arms; the
    /// `lookups_requested` set keeps it from re-sending within a session.
    pub fn on_library_indexed(
        &mut self,
        files: Vec<IndexedFile>,
        view: &StateView,
    ) -> Vec<Directive> {
        let mut out = Vec::new();
        for f in files {
            self.maybe_request_lookup(
                dessplay_core::types::FileHashInfo {
                    hash: f.hash,
                    size: f.size,
                    filename: f.filename,
                    mtime: Some(f.mtime),
                    series_hint: f.series_hint,
                },
                view,
                &mut out,
            );
        }
        out
    }

    /// True iff we hold the *real* now-playing video (not a placeholder,
    /// not a stale frame). `loaded` only ever names the real video for
    /// the file it carries — a verified local copy, or a playing partial
    /// whose fetched window is ed2k-verified — and the placeholder Load
    /// deliberately leaves it untouched (see
    /// `FileOutput::PlaceholderReady`), so this is the single gate on
    /// "our player may speak for the group": publishing our position,
    /// taking seek authority, following a reference, and unpausing.
    fn holds_now_playing(&self, view: &StateView) -> bool {
        self.loaded
            .as_ref()
            .is_some_and(|l| view.now_playing == Some(l.file))
    }

    /// True iff this client may *speak for the group* about `file`: it is the
    /// current now-playing file **and** we hold the real verified video for it
    /// (not a placeholder / stale frame). The two file-tagged group-speaking
    /// player outputs — publishing a position sample (`PositionTick`) and
    /// reporting end-of-file (`Eof`) — share this gate, so a placeholder that
    /// reuses the now-playing hash never advances now-playing or marks a file
    /// watched. (`UserSeeked` carries no file, so it gates on the bare
    /// `holds_now_playing`.) See `holds_now_playing`.
    fn speaks_for_now_playing(&self, view: &StateView, file: Ed2kHash) -> bool {
        view.now_playing == Some(file) && self.holds_now_playing(view)
    }

    /// Whether the player may be asked for a frame of `file` (AI
    /// commentary's, and the houseguest's TV's, phase 5c D7): it's the
    /// now-playing file, this client holds it whole (`Ready`,
    /// [`derive::held_now_playing`]), and the player was told to load
    /// its *real* video ([`Self::holds_now_playing`]: not the "you don't
    /// have this file" placeholder, which reuses the hash, and not the
    /// episode before while a prefetched next one is `Ready`). The
    /// player actor checks the rest: that it shows that video now.
    pub fn may_screenshot(&self, view: &StateView, file: Ed2kHash) -> bool {
        dessplay_core::derive::held_now_playing(view, &self.me) == Some(file)
            && self.speaks_for_now_playing(view, file)
    }

    /// The file actor's availability advert, corrected for what the
    /// player actually managed: while `file` sits in
    /// `partial_load_failed` (the player couldn't open the partial and
    /// the retry is deferred) we hold no video, so a
    /// `DownloadingPlayable` advert — which permits playback — would
    /// let the group play on without this user. Downgrade it to plain
    /// `Downloading` (which blocks) until the deferral clears; every
    /// other advert passes through untouched (2026-08-20 review).
    pub fn correct_availability(
        &self,
        file: Ed2kHash,
        availability: FileAvailability,
    ) -> FileAvailability {
        match availability {
            FileAvailability::DownloadingPlayable { progress_bps }
                if self.partial_load_failed.contains_key(&file) =>
            {
                FileAvailability::Downloading { progress_bps }
            }
            other => other,
        }
    }

    /// Our own advertised download progress for `file` in basis points
    /// (0 when we advertise nothing, or something other than a download).
    fn own_progress_bps(&self, view: &StateView, file: Ed2kHash) -> u16 {
        match view.file_availability.get(&(self.me.clone(), file)) {
            Some(
                FileAvailability::Downloading { progress_bps }
                | FileAvailability::DownloadingPlayable { progress_bps },
            ) => *progress_bps,
            _ => 0,
        }
    }

    /// Whether our last known position for `file` is within
    /// [`PARTIAL_EOF_EPSILON_MILLIS`] of the playlist entry's duration —
    /// the "this EOF is the real end" test for a loaded partial. `false`
    /// when no position was seen or the duration is unknown (the player
    /// backfills the duration right after the partial loads, so it is
    /// effectively always known by the time an EOF can fire).
    fn position_near_end(&self, view: &StateView, file: Ed2kHash) -> bool {
        let Some((position_file, position_millis)) = self.last_position else {
            return false;
        };
        if position_file != file {
            return false;
        }
        let Some(duration) = view.duration_of(file) else {
            return false;
        };
        position_millis.saturating_add(PARTIAL_EOF_EPSILON_MILLIS) >= duration.get()
    }

    /// The position reference this client slaves to for drift correction,
    /// or `None` when *we* are the reference (or there is no one to follow).
    ///
    /// A user seek authority is the reference directly: they last seeked, so
    /// they are on the now-playing file. Otherwise the Server holds
    /// authority — which has no position — so we fall back to the
    /// furthest-ahead present peer that has the now-playing file *loaded*
    /// (the "leader", per [`same_file_positions`]). Following the leader
    /// makes laggards catch up *forward* (no group rewind); the leader, and
    /// anyone tied with or ahead of it, follows no one. Restricting the
    /// election to same-file peers is what keeps a stale or other-file
    /// position from electing a bogus leader.
    fn position_reference(
        &self,
        view: &StateView,
        peers: &[PeerInfo],
    ) -> Option<(UserId, dessplay_core::types::PlaybackPosition)> {
        // After an outage pause, follow the furthest-behind loaded peer
        // instead of the front (design.md, Presence: outage grace), until
        // the unpause pins one as the Anchor.
        if let Some(SeekAuthority::Laggard(file)) = &view.seek_authority
            && view.now_playing == Some(*file)
            && let Some(laggard) = derive::rejoin_laggard(view, peers)
        {
            return (laggard.0 != self.me).then_some(laggard);
        }
        let authority = match &view.seek_authority {
            Some(SeekAuthority::User(seek)) => Some(&seek.user),
            Some(SeekAuthority::Anchor { user, file }) if view.now_playing == Some(*file) => {
                Some(user)
            }
            _ => None,
        };
        if let Some(authority) = authority {
            if *authority == self.me {
                return None;
            }
            // Follow a user authority only when it is a valid same-file
            // source (Present + advertises the now-playing file Ready). A
            // not-watching / placeholder / absent / other-file authority must
            // not drag the group to a bogus or frozen position — fall through
            // to leader election instead. `same_file_positions` both
            // validates the authority and yields its sample.
            if let Some(sample) = same_file_positions(view, peers)
                .into_iter()
                .find(|(u, _)| u == authority)
            {
                return Some(sample);
            }
        }
        // Server (or unset) authority — or a user authority that is not a
        // valid source: elect the furthest-ahead same-file peer and follow
        // them only if they are strictly ahead of us.
        let leader = same_file_positions(view, peers)
            .into_iter()
            .max_by_key(|(_, p)| p.position_millis)?;
        // Our own threshold counts only a position tagged for the
        // now-playing file. A stale sample from a previous file would make
        // us *under*-follow (think we are further ahead than we are) right
        // after a transition; treat it as 0 (we just loaded the new file).
        let mine = view
            .playback_position
            .get(&self.me)
            .filter(|p| view.now_playing == Some(p.file))
            .map_or(0, |p| p.position_millis);
        if leader.0 == self.me || leader.1.position_millis <= mine {
            None
        } else {
            Some(leader)
        }
    }

    /// Log the playback-position spread across same-file peers so drift is
    /// visible, and warn if a large spread *persists* (correction should
    /// close it within a snapshot or two — a spread still open after
    /// [`DRIFT_PERSIST_SNAPSHOTS`] means correction isn't working). Raw
    /// position samples, no per-peer extrapolation: every client reports
    /// about once a second, close enough in wall-clock for a diagnostic.
    /// Only same-file peers count (see [`same_file_positions`]), so stale
    /// or other-file positions never inflate the measured spread.
    /// `following` is whether we are slaved to a reference this snapshot.
    fn report_drift(
        &mut self,
        view: &StateView,
        peers: &[PeerInfo],
        active: bool,
        following: bool,
    ) {
        let samples = same_file_positions(view, peers);
        let (Some(lagging), Some(leading)) = (
            samples.iter().min_by_key(|(_, p)| p.position_millis),
            samples.iter().max_by_key(|(_, p)| p.position_millis),
        ) else {
            // No same-file peers to compare against.
            self.drift_high_snapshots = 0;
            return;
        };
        let spread = leading.1.position_millis - lagging.1.position_millis;
        tracing::trace!(
            spread_ms = spread,
            leader = %leading.0,
            lagger = %lagging.0,
            following,
            active,
            "drift: position spread across same-file peers"
        );

        if active && spread > DRIFT_HARD_SEEK_MILLIS {
            self.drift_high_snapshots = self.drift_high_snapshots.saturating_add(1);
            if self.drift_high_snapshots == DRIFT_PERSIST_SNAPSHOTS {
                tracing::warn!(
                    spread_ms = spread,
                    leader = %leading.0,
                    lagger = %lagging.0,
                    authority = ?view.seek_authority,
                    "drift: position spread past the hard-seek band has not \
                     converged across {DRIFT_PERSIST_SNAPSHOTS} snapshots — \
                     drift correction may not be working"
                );
            }
        } else {
            if self.drift_high_snapshots >= DRIFT_PERSIST_SNAPSHOTS {
                tracing::info!(spread_ms = spread, "drift: position spread converged");
            }
            self.drift_high_snapshots = 0;
        }
    }

    /// React to a fresh state view + peer list.
    pub fn on_state(&mut self, view: &StateView, peers: &[PeerInfo]) -> Vec<Directive> {
        let mut out = Vec::new();

        let resolved = self.resolved_with_now_playing(view);

        // Cache-eviction pass at startup and on every now-playing change
        // (EOF-advance, or a manual jump). It is cheap (lists cache rows,
        // checks timestamps); gating on the now-playing transition keeps it
        // off every snapshot. Relies only on the synced view + the file
        // actor's own cache_entries, so it is safe before resolution runs.
        // The adoption gate is load-bearing: until a state has been loaded
        // from disk or adopted from the server this session, the view is
        // the transient emptiness of a fresh replica (a first run, or the
        // window after `--reset-sync` before the connect handshake), and a
        // pass planned from it would protect nothing — deleting cached
        // media the real playlist still references (2026-08-21 review).
        if self.state_adopted
            && (!self.eviction_started || self.last_now_playing != view.now_playing)
        {
            self.eviction_started = true;
            self.last_now_playing = view.now_playing;
            out.push(self.plan_eviction(view, &resolved));
        }

        // Kick the matcher for projected entries we haven't looked for yet.
        // Watched history is skipped (no point hashing gigabytes of
        // already-seen files) unless it is now-playing itself — a
        // rewatch in progress must resolve so it can download. Every
        // unwatched projected entry resolves: the want-set is the whole
        // tonight-queued unwatched playlist (design.md, Pre-fetching).
        for entry in &resolved {
            let watched = view.watched.get(&entry.hash) == Some(&true)
                && Some(entry.hash) != view.now_playing;
            if watched || self.resolved.contains_key(&entry.hash) {
                continue;
            }
            match self.pending_resolve.entry(entry.hash) {
                std::collections::hash_map::Entry::Occupied(mut pending) => {
                    // Requested, unanswered. Count the wait; past the
                    // retry window, ask again — a lost answer must not
                    // wedge the entry forever (belt-and-braces; the file
                    // actor is not supposed to lose answers).
                    let age = pending.get_mut();
                    *age += 1;
                    if *age < RESOLVE_RETRY_SNAPSHOTS {
                        continue;
                    }
                    tracing::warn!(
                        file = %entry.hash,
                        "resolve unanswered for {RESOLVE_RETRY_SNAPSHOTS} snapshots; re-requesting"
                    );
                    *age = 0;
                }
                std::collections::hash_map::Entry::Vacant(pending) => {
                    pending.insert(0);
                }
            }
            out.push(Directive::Resolve {
                file: entry.hash,
                filename: entry.filename.clone(),
            });
        }

        // Ask the server to look up projected entries with no AniDB metadata
        // yet. Hash, size, and filename all live in the entry, so any client
        // can request; the server dedups, and the GSet dedups the
        // replicated insert. Covers the adder going offline and the
        // request set being cleared at compaction.
        for entry in &resolved {
            self.maybe_request_lookup(
                dessplay_core::types::FileHashInfo {
                    hash: entry.hash,
                    size: entry.size_bytes,
                    filename: entry.filename.clone(),
                    // Playlist entries carry no mtime (a client may not even
                    // hold the file); the server then anchors on first-seen.
                    // No local path here either, so no directory to derive a
                    // series hint from — the library scan supplies that.
                    mtime: None,
                    series_hint: None,
                },
                view,
                &mut out,
            );
        }

        // The List's watchers set is the declarative commitment route
        // (docs/design.md, The List): a member commits (Watching — the
        // group waits for them even when absent), a non-member skips it
        // (NotWatching) -- linked or not, since commitment keys on the
        // entry's own id, never its AniDB link. A series with no List
        // opinion stays at the Maybe default. Written once per entry per
        // session, and only when no preference exists — a manual choice
        // always wins.
        for (id, entry) in view.list_entries.iter() {
            // An empty watchers set means "unrecorded", not "nobody".
            if entry.watchers.is_empty() {
                continue;
            }
            let has_pref = view.series_preference.contains_key(&(self.me.clone(), *id));
            if has_pref || !self.watcher_prefs_written.insert(*id) {
                continue;
            }
            let pref = if entry.watchers.contains(&self.me) {
                dessplay_core::types::SeriesWatchState::Watching
            } else {
                dessplay_core::types::SeriesWatchState::NotWatching
            };
            tracing::info!(
                user = %self.me,
                entry = id.0,
                name = %entry.name,
                ?pref,
                watchers = ?entry.watchers,
                reason = "initial List watchers assignment",
                "automatically writing series preference"
            );
            out.push(Directive::Mutate(Mutation::SetSeriesPreference {
                user: self.me.clone(),
                entry: *id,
                pref,
                set_by: None,
            }));
        }

        // A missing now-playing file with metadata: ask whether its
        // series is personally known (drives the missing-file branch).
        out.extend(self.maybe_check_series_known(view));

        // With auto-download off, additionally offer plausible local
        // copies (same episode, or a near-identical name) for mapping.
        out.extend(self.maybe_offer_local_copies(view));

        // Retrieve a missing now-playing file from peers (design.md:
        // downloading is the default). The file actor's download start
        // is idempotent, so re-emitting on each snapshot just refreshes
        // the source set as peers/availability change.
        out.extend(self.plan_download(view, &resolved, peers));

        // Load now-playing once it has a verified local copy — and
        // *re*-load when the verified copy lives at a different path than
        // what the player has (an adopted local copy: the "local copy
        // trumps the download" path deleted the partial we were playing,
        // so staying on it would play a deleted orphan while advertising
        // Ready; mpv restores the position on load, as the crash-relaunch
        // path already relies on).
        if let Some(file) = view.now_playing
            && let Some(Resolution::Verified(path)) = self.resolved.get(&file)
        {
            if self
                .loaded
                .as_ref()
                .is_some_and(|l| l.file == file && l.path == *path && !l.partial)
            {
                // The loaded verified copy — nothing to do. A loaded
                // *partial* at the verified path never lands here: only
                // the download's own in-place completion may flip
                // `partial` without a reload (`note_local_file`), and it
                // does so before this runs. Any other route to Verified
                // may have replaced the inode behind the path, so it
                // falls through to the reload below — path equality
                // never implies content identity (2026-08-20 review).
            } else {
                // A fresh Load re-arms the actor's EOF latch; any
                // outstanding false-EOF recovery is moot.
                self.eof_recovery = None;
                self.loaded = Some(LoadedFile {
                    file,
                    path: path.clone(),
                    partial: false,
                });
                out.push(Directive::Player(PlayerCommand::Load {
                    file,
                    path: path.clone(),
                    title: playlist_title(view, file),
                    resume_millis: resume_point(view),
                }));
            }
        }

        // Re-assert the derived playback state; the actor dedups.
        // `self.loaded` only ever names the real now-playing video (a
        // verified copy, or a playing partial whose window is verified)
        // — a placeholder is never "now-playing" by this measure,
        // which is exactly why it must not be told to play. When the
        // loaded file is *not* the now-playing one (now-playing switched
        // to something we don't hold, so a stale frame or placeholder is
        // on screen), force pause: never resume the wrong file.
        let active = derive::playback_active(view, peers);
        let showing_now_playing = self.holds_now_playing(view);
        self.grace = derive::outage_grace(peers);
        if self.loaded.is_some() {
            out.push(Directive::Player(PlayerCommand::SetPlaying(
                showing_now_playing && active,
            )));
            // While an outage grace window is open the player itself undoes
            // the user's pauses and seeks at once (design.md, Presence);
            // re-derived every snapshot like SetPlaying.
            out.push(Directive::Player(PlayerCommand::SetGraceLock(
                self.grace.is_some(),
            )));
        }

        // Follow the position reference (docs/design.md, Playback Rules:
        // drift correction). A user seek authority is followed directly;
        // when the Server holds authority — the default after an EOF-advance
        // or a manual now-playing change, until someone seeks, and it has no
        // position of its own — we follow the furthest-ahead present peer
        // that has the now-playing file loaded (the "leader"), so the group
        // still converges. Only when the real now-playing video is loaded.
        let following = if showing_now_playing {
            self.position_reference(view, peers)
        } else {
            None
        };
        if let Some((reference, position)) = &following {
            let sample = (reference.clone(), *position);
            if self.last_synced.as_ref() != Some(&sample) {
                self.last_synced = Some(sample);
                out.push(Directive::Player(PlayerCommand::SyncTo {
                    position_millis: position.position_millis,
                    timestamp: position.timestamp,
                    playing: active,
                }));
            }
        } else if self.last_synced.take().is_some() {
            // We were following a position reference and just lost it (the
            // peer we chased departed and we became the leader, or we took
            // seek authority). Drift correction is reactive — with no
            // SyncTo, nothing else releases an in-progress slew, so the
            // group would keep chasing our ~2%-fast reported position.
            // Release it explicitly; a returning reference re-syncs (we
            // cleared `last_synced`, so the next sample is not deduped away).
            out.push(Directive::Player(PlayerCommand::ReleaseSlew));
        }

        // Drift visibility: log the spread across same-file peers, and warn
        // if a large spread persists (correction should close it quickly).
        if showing_now_playing {
            self.report_drift(view, peers, active, following.is_some());
        } else {
            self.drift_high_snapshots = 0;
        }

        // The persistent "Waiting for …" blocker summary (#14): shown to
        // everyone — including the blockers — whenever someone gates the
        // now-playing file, cleared the moment nobody does. Deduped, but
        // keyed on the loaded file too: a Load in this same batch spawns
        // the player, and commands sent before it landed on nothing.
        let summary = view
            .now_playing
            .and_then(|_| blocker_summary(view, peers).or_else(|| grace_summary(peers, &self.me)));
        let key = (self.loaded.as_ref().map(|l| l.file), summary);
        if self.blocker_overlay_sent.as_ref() != Some(&key) {
            out.push(Directive::Player(PlayerCommand::SetBlockerOverlay(
                key.1.clone(),
            )));
            self.blocker_overlay_sent = Some(key);
        }

        // New chat messages go to the OSD. The first view's backlog is
        // history, not news.
        match self.chat_seen {
            None => self.chat_seen = Some(view.chat.len()),
            Some(seen) => {
                for msg in view.chat.iter().skip(seen) {
                    // Your own words don't need echoing back at you (#30).
                    if msg.sender == self.me {
                        continue;
                    }
                    // `||spoiler||` runs are masked with their static
                    // scramble: the OSD has no reveal affordance. The
                    // seed matches the chat pane's (same millis, sender,
                    // index), so both surfaces show the same letters.
                    let sender = msg.sender.to_string();
                    let mask = |body: &str| spoiler::mask_message(body, msg.timestamp.0, &sender);
                    let osd = match decode_action(&msg.text) {
                        Some(phrase) => format!("* {} {}", msg.sender, mask(phrase)),
                        None => format!("{}: {}", msg.sender, mask(&msg.text)),
                    };
                    out.push(Directive::Player(PlayerCommand::ShowOsd(osd)));
                }
                self.chat_seen = Some(view.chat.len());
            }
        }

        // Narrate the diff against the previous snapshot (local system
        // chat lines). Last, so it sees the same view the rest reacted to.
        out.extend(self.narrate(view, peers));

        out
    }

    /// Forget cache copies the eviction pass deleted: drop their local
    /// resolution and retract our advertised availability so peers stop
    /// treating us as a source. (Mirrors the serve-time-absence guard.)
    pub fn note_evicted(&mut self, files: &[Ed2kHash]) -> Vec<Directive> {
        let mut out = Vec::new();
        for &file in files {
            // Only retract if we were advertising it; an evicted file we
            // never resolved as local needs no mutation.
            if self.resolved.remove(&file).is_some() {
                out.push(Directive::Mutate(Mutation::SetFileAvailability {
                    file,
                    availability: FileAvailability::Missing,
                }));
            }
        }
        out
    }

    /// React to a finished file resolution.
    pub fn on_resolved(
        &mut self,
        file: Ed2kHash,
        resolution: Resolution,
        view: &StateView,
        peers: &[PeerInfo],
    ) -> Vec<Directive> {
        let was_pending = self.pending_resolve.remove(&file).is_some();
        // A downgrade with no outstanding request is stale when we already
        // verified a copy ourselves: `note_local_file` cleared the pending
        // flag when the user's own add (or a completed download) verified
        // the file while the resolve walk was still running, so a late
        // NotFound/mismatch must not clobber the verified entry, retract
        // our Ready advert, or trigger a pointless download (Phase 31).
        if !was_pending
            && matches!(
                resolution,
                Resolution::NotFound | Resolution::HashMismatch(_)
            )
            && matches!(self.resolved.get(&file), Some(Resolution::Verified(_)))
        {
            tracing::debug!(%file, "stale resolve after a verified local add; ignoring");
            return vec![];
        }
        let availability = match &resolution {
            Resolution::Verified(_) => {
                self.partial_load_failed.remove(&file);
                // A verified copy settles any local-copy offer: drop the
                // deferred known-series decision (the user has the file;
                // auto-NotWatching would be wrong now) and re-arm the
                // once-per-file latch — if this copy later vanishes,
                // that's a fresh incident worth a fresh offer.
                self.copy_offer_checked.remove(&file);
                self.copy_offer_pending.remove(&file);
                self.deferred_series_known.remove(&file);
                FileAvailability::Ready
            }
            Resolution::HashMismatch(path) => {
                tracing::info!(%file, path = %path.display(), "local copy has different contents; treating as missing");
                FileAvailability::Missing
            }
            Resolution::NotFound => {
                tracing::info!(%file, "no local copy found; will prefetch if windowed and a source is present");
                FileAvailability::Missing
            }
        };
        self.resolved.insert(file, resolution);
        let mut out = vec![Directive::Mutate(Mutation::SetFileAvailability {
            file,
            availability,
        })];
        // If this was what the session is waiting on, load it now — or
        // *re*-load it when the verified copy lives at a different path
        // than what the player has (an adopted local copy; see the
        // matching block in `on_state`).
        if view.now_playing == Some(file)
            && let Some(Resolution::Verified(path)) = self.resolved.get(&file)
        {
            if self
                .loaded
                .as_ref()
                .is_some_and(|l| l.file == file && l.path == *path && !l.partial)
            {
                // The loaded verified copy — nothing to do. A loaded
                // *partial* falls through to the reload: a resolve can
                // only have Verified the path if something replaced the
                // moving sparse file behind it (see the matching branch
                // in `on_state`).
            } else {
                self.loaded = Some(LoadedFile {
                    file,
                    path: path.clone(),
                    partial: false,
                });
                out.push(Directive::Player(PlayerCommand::Load {
                    file,
                    path: path.clone(),
                    title: playlist_title(view, file),
                    resume_millis: resume_point(view),
                }));
                out.push(Directive::Player(PlayerCommand::SetPlaying(
                    derive::playback_active(view, peers),
                )));
            }
        }
        out
    }

    /// `file` was archived: the verified copy now lives at `path`. Re-key
    /// the resolution — and the loaded record, if the player has this
    /// file open — *without* a reload: the player's open handle follows
    /// the moved file, and auto-archive fires at 85% of playback, where
    /// a reload would be a visible hiccup. Without the loaded re-key the
    /// next snapshot's path comparison (`on_state`) would reload; without
    /// the resolution re-key a rewatch would load the vanished cache path.
    pub fn on_archived(&mut self, file: Ed2kHash, path: PathBuf) {
        self.resolved
            .insert(file, Resolution::Verified(path.clone()));
        if let Some(loaded) = self.loaded.as_mut()
            && loaded.file == file
        {
            loaded.path = path;
        }
    }

    /// An in-flight peer download of `file` became playable (the 20%
    /// window ahead of our playback anchor is verified): load the partial
    /// file into the player if it is the now-playing file and nothing is
    /// loaded for it yet. This is what actually starts playback for a
    /// downloading user when the group unpauses at 20% — without it the
    /// gate opened while this player still showed the placeholder,
    /// leaving them behind. The partial assembles in place at its final
    /// cache path, so the later completion needs no reload; `loaded` is
    /// set, so positions publish and EOF reports exactly as for a
    /// verified copy (every byte behind the window is ed2k-verified).
    /// Idempotent: re-emitted playable edges for a loaded file are no-ops.
    pub fn on_download_playable(
        &mut self,
        file: Ed2kHash,
        path: PathBuf,
        view: &StateView,
        peers: &[PeerInfo],
    ) -> Vec<Directive> {
        if view.now_playing != Some(file) {
            return vec![];
        }
        if self.loaded.as_ref().is_some_and(|l| l.file == file) {
            // Already playing this partial — a re-offered edge is a
            // no-op, unless a rejected-EOF recovery is outstanding: the
            // playable flip means the window refilled, and mpv may be
            // parked at the phantom end (a rejection re-arms but does
            // not always seek). Retry the seek into verified data.
            // Bounded: re-offers arrive ~1/s, and each retry either
            // progresses (a tick past the target clears the latch) or
            // the next phantom EOF re-arms without seeking.
            if self.eof_recovery.is_some_and(|(f, _)| f == file) {
                if let Some((_, target)) = self.verified_position.filter(|(f, _)| *f == file) {
                    self.eof_recovery = Some((file, Some(target)));
                    tracing::info!(
                        %file,
                        target,
                        "window refilled; retrying false-EOF recovery seek"
                    );
                    return vec![Directive::Player(PlayerCommand::RecoverFalseEof {
                        position_millis: Some(target),
                    })];
                }
                // No verified position was ever observed (the phantom
                // EOF landed right after the load): there is nothing to
                // seek to, so reload the partial through the normal
                // load path below — a fresh Load re-arms the actor and
                // restarts playback honestly.
                tracing::info!(
                    %file,
                    "window refilled with no verified position; reloading the partial"
                );
                self.eof_recovery = None;
                self.loaded = None;
            } else {
                return vec![];
            }
        }
        // A partial the player already failed to open is only re-offered
        // once meaningfully more data has landed — the same bytes fail
        // the same way. Completion clears this via the verified-load
        // path (see the `LoadFailed` arm).
        if let Some(&failed_at) = self.partial_load_failed.get(&file) {
            let progress = self.own_progress_bps(view, file);
            if progress < failed_at.saturating_add(PARTIAL_RETRY_PROGRESS_BPS) {
                tracing::debug!(
                    %file,
                    progress,
                    failed_at,
                    "partial previously failed to load; waiting for more data"
                );
                return vec![];
            }
            self.partial_load_failed.remove(&file);
        }
        tracing::info!(%file, "download playable; loading the partial file");
        // A fresh Load re-arms the actor's EOF latch and restarts the
        // recovery cycle from scratch.
        self.eof_recovery = None;
        self.loaded = Some(LoadedFile {
            file,
            path: path.clone(),
            partial: true,
        });
        vec![
            Directive::Player(PlayerCommand::Load {
                file,
                path,
                title: playlist_title(view, file),
                resume_millis: resume_point(view),
            }),
            Directive::Player(PlayerCommand::SetPlaying(derive::playback_active(
                view, peers,
            ))),
        ]
    }

    /// Decide whether a file the user loaded directly into the player
    /// (drag-and-drop) should be adopted to clear a Missing now-playing
    /// file. We adopt only when we do **not** already hold the real video
    /// (`holds_now_playing` false — we're showing a placeholder / stale
    /// frame) and the dropped file's basename matches the now-playing
    /// entry. Filename-trusted, no hash check — the same exemption the
    /// M-key manual map gets (design.md, File Matching / Content Hash).
    fn adopt_dragged_file(&self, path: PathBuf, view: &StateView) -> Option<Directive> {
        let file = view.now_playing?;
        if self.holds_now_playing(view) {
            return None;
        }
        let want = playlist_title(view, file)
            .or_else(|| view.file_catalog.get(&file).map(|c| c.filename.clone()))?;
        let got = path.file_name()?.to_string_lossy().to_string();
        if !want.eq_ignore_ascii_case(&got) {
            tracing::debug!(
                want,
                got,
                "dropped-in file name does not match now-playing; ignoring"
            );
            return None;
        }
        tracing::info!(path = %path.display(), "adopting dropped-in file for the now-playing entry");
        let series = view
            .anidb_metadata
            .get(&file)
            .and_then(|m| m.as_ref())
            .map(|meta| match meta.series_id {
                Some(id) => crate::storage::SeriesKey::AniDb(id),
                None => crate::storage::SeriesKey::Name(meta.series_name.clone()),
            });
        Some(Directive::AdoptDraggedFile { file, path, series })
    }

    /// React to a player actor output.
    pub fn on_player(&mut self, output: PlayerOutput, view: &StateView) -> Vec<Directive> {
        match output {
            PlayerOutput::UserPaused => vec![
                // Both writes: the override shows *who* is blocking,
                // the latch keeps everyone paused even if they leave.
                Directive::Mutate(Mutation::SetManualOverride {
                    user: self.me.clone(),
                    state: Some(ManualState::Paused),
                }),
                Directive::Mutate(Mutation::SetPlaybackIntent {
                    intent: PlaybackIntent::Paused,
                }),
            ],
            PlayerOutput::GraceRefused(refusal) => match self.grace.clone() {
                Some(grace) => vec![Directive::GraceRefused { refusal, grace }],
                None => vec![],
            },
            PlayerOutput::UserUnpaused => vec![
                // "You tried!" — clear our own block and latch Playing;
                // playback starts when the last blocker clears.
                Directive::Mutate(Mutation::SetManualOverride {
                    user: self.me.clone(),
                    state: None,
                }),
                Directive::Mutate(Mutation::SetPlaybackIntent {
                    intent: PlaybackIntent::Playing,
                }),
            ],
            PlayerOutput::UserSeeked {
                from_millis,
                to_millis,
            } => {
                match view.now_playing.filter(|_| self.holds_now_playing(view)) {
                    // A seek while a placeholder / stale frame is loaded (a
                    // file dragged into mpv, or a scrubbed placeholder) must
                    // not take seek authority or publish a position for the
                    // real file — it would make the group follow a frozen
                    // placeholder. See `holds_now_playing`.
                    None => vec![],
                    // `holds_now_playing` guarantees `now_playing` is the file
                    // we hold, so it tags the published position.
                    Some(file) => {
                        // Re-anchor our own position estimate immediately —
                        // don't wait for the next PositionTick. The playable
                        // verdict and the download's sequential fetch window
                        // both derive from `last_position`, and a seek past
                        // the downloaded region must flip the verdict and
                        // re-aim the window before the demuxer walks into
                        // the unfetched zeros (design.md, File State).
                        self.last_position = Some((file, to_millis));
                        vec![
                            Directive::Mutate(Mutation::SetUserSeek {
                                file,
                                from_millis,
                                to_millis,
                            }),
                            Directive::Mutate(Mutation::SetPlaybackPosition {
                                position_millis: to_millis,
                                file,
                            }),
                        ]
                    }
                }
            }
            PlayerOutput::PositionTick {
                file,
                position_millis,
            } => {
                // A position sample measures whatever file the player has
                // loaded. When now-playing has advanced past it -- e.g. a
                // trailing tick from the just-ended file arriving after the
                // server's EOF-advance, while a still-missing next file means
                // no fresh `loadfile` reset the estimate -- it must not be
                // attributed to the new now-playing file: doing so both
                // publishes a bogus position for us and falsely records the
                // new file watched. See `stale_position_tick_*` tests.
                //
                // The same applies to a placeholder we hold (`loaded !=
                // now_playing`): its position is the placeholder's, not the
                // real video's, so a not-watching client must not publish it
                // or mark the file watched. `speaks_for_now_playing` is that
                // gate (current now-playing file AND we hold the real video).
                if !self.speaks_for_now_playing(view, file) {
                    vec![]
                } else {
                    self.last_position = Some((file, position_millis));
                    // Progress past an outstanding false-EOF recovery
                    // means the seek recovered (or playback resumed):
                    // the repetition gate re-opens. A recovery that
                    // never seeked (no target) clears on any tick — a
                    // moving player is not parked.
                    if self.eof_recovery.is_some_and(|(recovery_file, issued)| {
                        recovery_file == file
                            && issued.is_none_or(|target| position_millis > target)
                    }) {
                        self.eof_recovery = None;
                    }
                    // A tick while our own advert says the download is
                    // playable sits inside verified data (everything
                    // behind the sequential window is ed2k-verified) —
                    // the only honest false-EOF seek-back target.
                    if self
                        .loaded
                        .as_ref()
                        .is_some_and(|l| l.file == file && l.partial)
                        && matches!(
                            view.file_availability.get(&(self.me.clone(), file)),
                            Some(FileAvailability::DownloadingPlayable { .. })
                        )
                    {
                        self.verified_position = Some((file, position_millis));
                    }
                    let mut out = vec![Directive::Mutate(Mutation::SetPlaybackPosition {
                        position_millis,
                        file,
                    })];
                    out.extend(self.maybe_record_watched(view, position_millis));
                    out
                }
            }
            PlayerOutput::DurationKnown {
                file,
                duration_millis,
            } => {
                // Backfill only: the first known duration is authoritative.
                if view.duration_of(file).is_none() {
                    vec![Directive::Mutate(Mutation::SetFileDuration {
                        hash: file,
                        duration_millis,
                    })]
                } else {
                    vec![]
                }
            }
            PlayerOutput::SubtitleLine {
                text,
                speaker,
                position_millis,
            } => vec![Directive::Subtitle {
                text,
                speaker,
                video_millis: position_millis,
            }],
            PlayerOutput::Eof { file } => {
                // EOF advances the whole group (the server marks the file
                // watched, advances now-playing and The List, pauses everyone).
                // A placeholder / stale frame reuses the now-playing hash and
                // reaches `eof-reached` when its ~1s image plays out, so its
                // `Eof` carries `file == now_playing` despite nobody watching.
                // Gate it exactly like `PositionTick`: only report when we hold
                // the real now-playing video. This also harmlessly drops
                // duplicate/stale reports for an already-advanced file (the
                // server ignores those anyway). See `speaks_for_now_playing`.
                //
                // A loaded *partial* gets one more gate: it is sparse, so
                // unfetched regions read as zeros and mpv can reach
                // `eof-reached` mid-episode (a stalled download, or a seek
                // past the fetched window). Only an EOF whose last known
                // position sits within [`PARTIAL_EOF_EPSILON_MILLIS`] of
                // the entry's duration is the real end; anything earlier
                // is the zeros talking — drop it (the playable verdict
                // flips and gates instead).
                if !self.speaks_for_now_playing(view, file) {
                    vec![]
                } else if self.loaded.as_ref().is_some_and(|l| l.partial)
                    && !self.position_near_end(view, file)
                {
                    // A dropped report must not be terminal: the actor's
                    // `eof_reported` latch only clears on a `Load` or a
                    // seek echo, so without recovery even the *genuine*
                    // end-of-file after the download completes in place
                    // would be swallowed — this client would park at the
                    // phantom end forever (2026-08-20 review). But the
                    // seek must land in *verified* data, and never repeat
                    // without progress: `last_position` is the very
                    // position that produced the phantom EOF (after a
                    // user seek it IS the seek target), so seeking there
                    // spun EOF↔seek at IPC rate (2026-08-21 review).
                    // Seek to the last tick observed while our advert
                    // said playable; with no such position, or with the
                    // same target already issued and no progress since,
                    // re-arm the latch without seeking — the playable
                    // re-offer (window refilled), the in-place
                    // completion, and progress ticks are the retry
                    // paths.
                    let target = self
                        .verified_position
                        .filter(|(position_file, _)| *position_file == file)
                        .map(|(_, position)| position);
                    let already_seeked = self
                        .eof_recovery
                        .filter(|(recovery_file, _)| *recovery_file == file)
                        .and_then(|(_, issued)| issued);
                    let position_millis = match target {
                        Some(t) if already_seeked != Some(t) => Some(t),
                        _ => None,
                    };
                    // Record the rejection, keeping the last issued seek
                    // target when this round only re-arms (else the next
                    // identical EOF would re-issue it — a half-rate spin).
                    self.eof_recovery = Some((file, position_millis.or(already_seeked)));
                    tracing::warn!(
                        %file,
                        position = ?self.last_position,
                        recovery_seek = ?position_millis,
                        "ignoring EOF from a partial file away from the end"
                    );
                    vec![Directive::Player(PlayerCommand::RecoverFalseEof {
                        position_millis,
                    })]
                } else {
                    vec![Directive::ReportEof(file)]
                }
            }
            PlayerOutput::LoadFailed { file } => {
                let was_partial = self
                    .loaded
                    .as_ref()
                    .is_some_and(|l| l.file == file && l.partial);
                if self.loaded.as_ref().is_some_and(|l| l.file == file) {
                    self.loaded = None;
                }
                if was_partial {
                    // The player can't open the still-downloading partial
                    // (the canonical case: an .mp4 whose moov atom sits
                    // in the unfetched tail). The download itself is
                    // fine: there is no local copy to forget and nothing
                    // to re-resolve — a mid-download partial can never
                    // verify, and re-resolving would re-hash the moving
                    // sparse file. Remember the progress at failure;
                    // `on_download_playable` refuses the partial until
                    // meaningfully more data lands (2026-08-12 review:
                    // the load → fail → re-hash → re-load loop had no
                    // backoff and flapped availability group-wide).
                    let progress = self.own_progress_bps(view, file);
                    tracing::info!(
                        %file,
                        progress_bps = progress,
                        "player can't open the partial; deferring until more data lands"
                    );
                    self.partial_load_failed.insert(file, progress);
                    // We hold no video, so a standing `DownloadingPlayable`
                    // advert would let the group play on without us
                    // (design.md, File State — playable means "can
                    // actually play"). Downgrade to plain `Downloading`,
                    // which blocks; `correct_availability` keeps the file
                    // actor's re-adverts downgraded until the deferral
                    // clears, and the blocker overlay names us meanwhile.
                    return vec![Directive::Mutate(Mutation::SetFileAvailability {
                        file,
                        availability: FileAvailability::Downloading {
                            progress_bps: progress,
                        },
                    })];
                }
                self.resolved.remove(&file);
                let mut out = vec![
                    // Drop the file actor's stale local copy and prune its
                    // cache/hash bookkeeping (the serve-time guard's
                    // "drop + prune"); it also flips availability to Missing.
                    Directive::ForgetLocalFile { file },
                    Directive::Mutate(Mutation::SetFileAvailability {
                        file,
                        availability: FileAvailability::Missing,
                    }),
                ];
                if let Some(filename) = view.filename_of(file) {
                    self.pending_resolve.insert(file, 0);
                    out.push(Directive::Resolve {
                        file,
                        filename: filename.to_owned(),
                    });
                }
                out
            }
            PlayerOutput::PathObserved { path } => {
                self.adopt_dragged_file(path, view).into_iter().collect()
            }
            PlayerOutput::FatalCrash => vec![
                Directive::Mutate(Mutation::SetPlaybackIntent {
                    intent: PlaybackIntent::Paused,
                }),
                Directive::Mutate(Mutation::Chat {
                    text: "my player crashed — pausing".into(),
                }),
            ],
            PlayerOutput::GaveUp => vec![
                Directive::Mutate(Mutation::SetPlaybackIntent {
                    intent: PlaybackIntent::Paused,
                }),
                Directive::Mutate(Mutation::Chat {
                    text: "my player keeps crashing — giving up until someone picks another file"
                        .into(),
                }),
            ],
        }
    }
}

/// Orders concurrent playlist-add hashes within each drop batch so files
/// dropped together always publish in the order requested, each chained after
/// the previous entry's hash. Separate `HashAndAdd` requests keep independent
/// chains so a stuck hash on one file can never block later adds.
#[derive(Default)]
struct PendingHashAdds {
    chains: Vec<AddChain>,
}

struct AddChain {
    /// Anchor for the next item at the front of `items`; starts at the
    /// requested `after` and advances to each successfully published entry's
    /// id.
    cursor: Option<PlaylistEntryId>,
    items: VecDeque<PendingAddItem>,
}

struct PendingAddItem {
    path: PathBuf,
    /// `None` while the file actor is hashing; `Some` once finished and
    /// buffered behind earlier items in the same batch.
    done: Option<std::io::Result<dessplay_core::hash::Ed2kFileHash>>,
}

struct ReadyAdd {
    path: PathBuf,
    after: Option<PlaylistEntryId>,
    result: std::io::Result<dessplay_core::hash::Ed2kFileHash>,
}

impl PendingHashAdds {
    fn len(&self) -> usize {
        self.chains.iter().map(|chain| chain.items.len()).sum()
    }

    fn contains(&self, path: &Path) -> bool {
        self.chains
            .iter()
            .any(|chain| chain.items.iter().any(|item| item.path == path))
    }

    /// Enqueue a batch of files against `after`, skipping paths already in
    /// flight or duplicated in `paths`. Each batch gets its own independent
    /// chain so a stuck hash cannot stall separate subsequent adds. Returns
    /// the newly accepted paths in order.
    fn enqueue(&mut self, paths: Vec<PathBuf>, after: Option<PlaylistEntryId>) -> Vec<PathBuf> {
        let mut accepted = Vec::new();
        for path in paths {
            if self.contains(&path) || accepted.contains(&path) {
                tracing::debug!(path = %path.display(), "already hashing; ignoring re-add");
                continue;
            }
            accepted.push(path);
        }
        if accepted.is_empty() {
            return accepted;
        }
        let items = accepted
            .iter()
            .map(|path| PendingAddItem {
                path: path.clone(),
                done: None,
            })
            .collect();
        self.chains.push(AddChain {
            cursor: after,
            items,
        });
        accepted
    }

    /// Remove a path whose dispatch to the file actor failed.
    fn cancel(&mut self, path: &Path) {
        for chain in &mut self.chains {
            chain.items.retain(|item| item.path != path);
        }
        self.chains.retain(|chain| !chain.items.is_empty());
    }

    /// Record a finished hash and drain every contiguous ready item from the
    /// front of its chain, chaining each entry's anchor onto the previous
    /// published hash.
    fn complete(&mut self, done: HashedAdd) -> Vec<ReadyAdd> {
        let Some(chain_idx) = self
            .chains
            .iter()
            .position(|chain| chain.items.iter().any(|item| item.path == done.path))
        else {
            return vec![ReadyAdd {
                path: done.path,
                after: done.after,
                result: done.result,
            }];
        };
        let chain = &mut self.chains[chain_idx];
        if let Some(item) = chain.items.iter_mut().find(|item| item.path == done.path) {
            item.done = Some(done.result);
        }
        let mut ready = Vec::new();
        while chain.items.front().is_some_and(|item| item.done.is_some()) {
            let Some(item) = chain.items.pop_front() else {
                break;
            };
            let Some(result) = item.done else {
                break;
            };
            let anchor = chain.cursor;
            if let Ok(hashed) = &result {
                chain.cursor = Some(PlaylistEntryId::File(hashed.root));
            }
            ready.push(ReadyAdd {
                path: item.path,
                after: anchor,
                result,
            });
        }
        if chain.items.is_empty() {
            self.chains.remove(chain_idx);
        }
        ready
    }
}

/// The async half of the session: owns the channels around
/// [`PlayerWiring`] and executes its [`Directive`]s. Shared between
/// `run_interactive` and the multi-client harness — the caller runs the
/// select loop (it knows about its UI), the shell does everything else.
pub struct SessionShell<F: crate::player::PlayerFactory> {
    me: UserId,
    wiring: PlayerWiring,
    /// Taken on the first `Load`, when the player actor spawns.
    factory: Option<F>,
    clock: crate::actors::network::Clock,
    clock_offset: i64,
    player: Option<tokio::sync::mpsc::Sender<PlayerCommand>>,
    player_out_tx: tokio::sync::mpsc::Sender<PlayerOutput>,
    /// Player actor outputs; feed each into [`Self::on_player_output`].
    pub player_outputs: tokio::sync::mpsc::Receiver<PlayerOutput>,
    /// Commands to the file actor (resolve, hash, mapping, eviction…).
    file: tokio::sync::mpsc::Sender<FileCommand>,
    /// File-actor outputs; feed each into [`Self::on_file_output`].
    pub file_outputs: tokio::sync::mpsc::Receiver<FileOutput>,
    /// In-flight playlist-add hashes, ordered per anchor chain so multi-file
    /// and rapid drops never land out of order (and counted for the
    /// quit-time warning).
    pending_adds: PendingHashAdds,
    sync: tokio::sync::mpsc::Sender<crate::actors::sync::SyncCommand>,
    network: tokio::sync::mpsc::Sender<crate::actors::network::NetworkCommand>,
}

impl<F: crate::player::PlayerFactory> SessionShell<F> {
    /// Build a shell, spawning the file actor with `file_config`.
    /// Nothing else runs until directives start flowing.
    pub fn new(
        me: UserId,
        factory: F,
        clock: crate::actors::network::Clock,
        file_config: FileConfig,
        auto_download: bool,
        sync: tokio::sync::mpsc::Sender<crate::actors::sync::SyncCommand>,
        network: tokio::sync::mpsc::Sender<crate::actors::network::NetworkCommand>,
    ) -> Self {
        let (player_out_tx, player_outputs) = tokio::sync::mpsc::channel(256);
        let (file_tx, file_rx) = tokio::sync::mpsc::channel(64);
        let (file_out_tx, file_outputs) = tokio::sync::mpsc::channel(128);
        tokio::spawn(crate::actors::file::run(file_config, file_rx, file_out_tx));
        SessionShell {
            me: me.clone(),
            wiring: PlayerWiring::new(me).with_auto_download(auto_download),
            factory: Some(factory),
            clock,
            clock_offset: 0,
            player: None,
            player_out_tx,
            player_outputs,
            file: file_tx,
            file_outputs,
            pending_adds: PendingHashAdds::default(),
            sync,
            network,
        }
    }

    /// Hash one or more local files (in the file actor) and add them to the
    /// playlist in order after `after`. Progress and completion arrive on
    /// [`Self::file_outputs`] as [`FileOutput::Hash`] events. Hashing is
    /// around a second per gigabyte, so it must never run inline in the
    /// bridge loop — a stuck hash must not stop the UI or a quit.
    pub async fn hash_and_add(&mut self, paths: Vec<PathBuf>, after: Option<PlaylistEntryId>) {
        let to_hash = self.pending_adds.enqueue(paths, after);
        for path in to_hash {
            if self
                .file
                .send(FileCommand::HashAdd {
                    path: path.clone(),
                    after,
                })
                .await
                .is_err()
            {
                tracing::warn!("hash-add dropped: file actor is gone");
                self.pending_adds.cancel(&path);
            }
        }
    }

    /// Search Nyaa without blocking the bridge loop.
    pub async fn search_nyaa(&self, request_id: u64, query: String) {
        let _ = self
            .file
            .send(FileCommand::SearchNyaa { request_id, query })
            .await;
    }

    /// Start a selected, inspected single-file torrent import.
    pub async fn start_nyaa_import(
        &self,
        id: crate::torrent::engine::TorrentImportId,
        result: crate::torrent::nyaa::NyaaBrowseResult,
        after: Option<PlaylistEntryId>,
    ) {
        let _ = self
            .file
            .send(FileCommand::StartNyaaImport { id, result, after })
            .await;
    }

    /// Cancel a pending user-selected torrent import.
    pub async fn cancel_nyaa_import(&self, id: crate::torrent::engine::TorrentImportId) {
        let _ = self.file.send(FileCommand::CancelNyaaImport { id }).await;
    }

    /// A background hash finished: publish it (and any followers unblocked
    /// behind it in the same drop chain) to the playlist in order. Returns
    /// the published hashes in insertion order.
    pub async fn on_hashed(&mut self, done: HashedAdd) -> Vec<PlaylistEntryId> {
        let ready = self.pending_adds.complete(done);
        let mut added = Vec::new();
        for item in ready {
            let hashed = match item.result {
                Ok(hashed) => hashed,
                Err(e) => {
                    tracing::error!(path = %item.path.display(), "hashing failed: {e}");
                    continue;
                }
            };
            let entry_id = PlaylistEntryId::File(hashed.root);
            // Avoid self-anchoring (`AddPlaylistAfter { anchor: Some(File(h)), new: h }`
            // treats `h` as absent after filtering itself out and would push it to
            // the end of the playlist — e.g. dropping two copies of the same file
            // or dropping the already-selected file).
            if item.after == Some(entry_id) {
                tracing::debug!(
                    file = %hashed.root,
                    path = %item.path.display(),
                    "hash-add: already at anchor; skipping self-anchored move"
                );
                added.push(entry_id);
                let _ = self.note_local_file(hashed.root, item.path).await;
                continue;
            }
            let filename = item
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| item.path.display().to_string());
            tracing::debug!(
                file = %hashed.root,
                filename = %filename,
                "hash-add: publishing playlist entry and Ready availability"
            );
            let _ = self
                .sync
                .send(crate::actors::sync::SyncCommand::Mutate(Box::new(
                    Mutation::AddPlaylistAfter {
                        anchor: item.after,
                        new: dessplay_core::playlist::NewPlaylistEntry {
                            hash: hashed.root,
                            added_by: self.me.clone(),
                            filename,
                            size_bytes: hashed.size_bytes,
                            // Backfilled by the player's duration probe on
                            // first load.
                            duration_millis: None,
                        },
                    },
                )))
                .await;
            added.push(entry_id);
            // We picked this file: it is its own verified local copy.
            let _ = self.note_local_file(hashed.root, item.path).await;
        }
        added
    }

    /// Add a file to the playlist by hash, taking its identity from the
    /// synced file catalog. Unlike [`Self::hash_and_add`] the user need
    /// not hold the file: the normal snapshot-driven resolve then marks
    /// it Ready (we have it) or Missing → download (we don't). Returns a
    /// local chat notice on failure (the catalog entry hasn't arrived —
    /// no client has requested a lookup for this hash yet).
    pub async fn add_by_hash(
        &self,
        hash: Ed2kHash,
        after: Option<PlaylistEntryId>,
        view: &StateView,
    ) -> Option<String> {
        match add_by_hash_mutation(&self.me, hash, after, view) {
            Ok(mutation) => {
                let _ = self
                    .sync
                    .send(crate::actors::sync::SyncCommand::Mutate(Box::new(mutation)))
                    .await;
                None
            }
            Err(notice) => {
                tracing::info!(%hash, "add-by-hash: not in the file catalog yet");
                Some(notice)
            }
        }
    }

    /// Tell the file actor the media roots changed (settings save).
    pub async fn set_media_roots(&self, roots: Vec<PathBuf>) {
        let _ = self.file.send(FileCommand::SetMediaRoots(roots)).await;
    }

    /// Tell the file actor the retention policy changed (settings save).
    pub async fn set_retention(&self, retention: crate::config::CacheRetention) {
        let _ = self.file.send(FileCommand::SetRetention(retention)).await;
    }

    /// Tell the file actor the BitTorrent setting changed (settings
    /// save). Disabling applies immediately; enabling only takes effect
    /// when the engine was started (see `FileCommand::SetTorrentEnabled`).
    pub async fn set_torrent_enabled(&self, enabled: bool) {
        let _ = self
            .file
            .send(FileCommand::SetTorrentEnabled(enabled))
            .await;
    }

    /// Apply an `auto_download` setting change (settings save). The wiring
    /// is owned directly, so this is a synchronous field update — no actor
    /// round-trip.
    pub fn set_auto_download(&mut self, enabled: bool) {
        self.wiring.auto_download = enabled;
    }

    /// Ask the running player for a screenshot of `file` written to
    /// `path` (AI commentary's frame, the houseguest's TV's still).
    /// Best-effort: `None` when it may not be asked
    /// ([`PlayerWiring::may_screenshot`]) or no player has been spawned,
    /// so the caller can skip polling for a frame that will never come;
    /// else the player actor's answer to come, whether it took it (it
    /// refuses while it isn't showing `file`'s video).
    pub async fn request_screenshot(
        &self,
        path: PathBuf,
        file: Ed2kHash,
        view: &StateView,
    ) -> Option<tokio::sync::oneshot::Receiver<bool>> {
        if !self.wiring.may_screenshot(view, file) {
            tracing::trace!(%file, "screenshot: not the real now-playing video; not asked");
            return None;
        }
        let player = self.player.as_ref()?;
        let (taken, answer) = tokio::sync::oneshot::channel();
        player
            .send(PlayerCommand::Screenshot { path, file, taken })
            .await
            .ok()?;
        Some(answer)
    }

    /// Persist a manual mapping (and resolve it Verified at once).
    pub async fn set_manual_mapping(
        &self,
        file: Ed2kHash,
        path: PathBuf,
        series: Option<crate::storage::SeriesKey>,
    ) {
        let _ = self
            .file
            .send(FileCommand::SetManualMapping { file, path, series })
            .await;
    }

    /// Archive a cached file into the library under the download root
    /// (the file actor applies the archive policy).
    pub async fn archive(&self, file: Ed2kHash, series_name: Option<String>, filename: String) {
        let _ = self
            .file
            .send(FileCommand::Archive {
                file,
                series_name,
                filename,
            })
            .await;
    }

    /// Tell the file actor the archive policy changed (settings save).
    pub async fn set_archive_policy(&self, policy: crate::actors::file::ArchivePolicy) {
        let _ = self.file.send(FileCommand::SetArchivePolicy(policy)).await;
    }

    /// How many playlist-add hashes are still running (logged at quit —
    /// their adds are dropped).
    pub fn hashes_in_flight(&self) -> usize {
        self.pending_adds.len()
    }

    /// A fresh state view arrived. `state_adopted` samples the sync
    /// actor's adoption watch: whether a state has been loaded from
    /// disk or adopted from the server this session — the gate that
    /// keeps eviction off transiently-empty pre-adoption views.
    /// Returns local UI lines (subtitles + the narrator's system chat
    /// lines).
    pub async fn on_state(
        &mut self,
        view: &StateView,
        peers: &[PeerInfo],
        state_adopted: bool,
    ) -> UiLines {
        if state_adopted {
            self.wiring.note_state_adopted();
        }
        let directives = self.wiring.on_state(view, peers);
        self.execute(directives).await
    }

    /// The player actor reported something.
    pub async fn on_player_output(&mut self, output: PlayerOutput, view: &StateView) -> UiLines {
        let directives = self.wiring.on_player(output, view);
        self.execute(directives).await
    }

    /// A matcher run finished.
    pub async fn on_resolution(
        &mut self,
        file: Ed2kHash,
        resolution: Resolution,
        view: &StateView,
        peers: &[PeerInfo],
    ) -> UiLines {
        let directives = self.wiring.on_resolved(file, resolution, view, peers);
        self.execute(directives).await
    }

    /// The run loop found candidates for a local-copy offer and opened
    /// the modal (see [`PlayerWiring::note_copy_offer_shown`]).
    pub fn note_copy_offer_shown(&mut self, file: Ed2kHash) {
        self.wiring.note_copy_offer_shown(file);
    }

    /// A local-copy offer ended without a mapping — the user dismissed
    /// the modal, or no candidate qualified. Replays the deferred
    /// known-series decision (see [`PlayerWiring::on_copy_offer_closed`]).
    pub async fn on_copy_offer_closed(
        &mut self,
        file: Ed2kHash,
        view: &StateView,
        peers: &[PeerInfo],
    ) -> UiLines {
        let directives = self.wiring.on_copy_offer_closed(file, view, peers);
        self.execute(directives).await
    }

    /// We hashed and added this file ourselves. Not an in-place
    /// completion of any loaded partial: the copy is the user's own
    /// file, a different inode from anything the download assembled.
    pub async fn note_local_file(&mut self, file: Ed2kHash, path: PathBuf) -> UiLines {
        let directives = self.wiring.note_local_file(file, path, false);
        self.execute(directives).await
    }

    /// Forward a clock-sync offset to the player layer.
    pub async fn set_clock_offset(&mut self, offset_millis: i64) {
        self.clock_offset = offset_millis;
        if let Some(player) = &self.player {
            let _ = player.send(PlayerCommand::ClockOffset(offset_millis)).await;
        }
    }

    /// The latest time-sync offset (shared clock − wall clock), millis.
    /// The run loop uses it to stamp snapshots with a shared-clock
    /// `shared_now` alongside the wall-clock `now`.
    pub fn clock_offset(&self) -> i64 {
        self.clock_offset
    }

    /// The user-facing line for a write refused by an outage grace window
    /// (the player's undo, or the sync actor's refusal of any other
    /// surface's write), with the time left on the shared clock.
    pub fn grace_refused_notice(
        &self,
        refusal: GraceRefusal,
        grace: &derive::OutageGrace,
    ) -> String {
        let now = (self.clock)().saturating_add_signed(self.clock_offset);
        grace_refused_line(refusal, grace, &self.wiring.me, now)
    }

    /// Quit the player (if one ever spawned).
    pub async fn shutdown(&mut self) {
        if let Some(player) = &self.player {
            let _ = player.send(PlayerCommand::Shutdown).await;
        }
    }

    async fn execute(&mut self, directives: Vec<Directive>) -> UiLines {
        let mut lines = UiLines::default();
        for directive in directives {
            match directive {
                Directive::Player(cmd) => {
                    if self.player.is_none() {
                        // The player spawns lazily on the first load;
                        // there is nothing to control before that.
                        if matches!(cmd, PlayerCommand::Load { .. }) {
                            self.spawn_player().await;
                        } else {
                            continue;
                        }
                    }
                    if let Some(player) = &self.player {
                        match cmd {
                            // Re-derived on every snapshot, so dropping one
                            // on a full channel is safe (the next snapshot
                            // re-sends) — and an awaited send is not: the
                            // bounded channel behind a slow actor (e.g. one
                            // waiting out a 30s player relaunch) would
                            // wedge this loop within seconds of ~10/s
                            // snapshots (2026-08-12 review).
                            cmd @ PlayerCommand::SetPlaying(_) => {
                                let _ = player.try_send(cmd);
                            }
                            cmd @ PlayerCommand::SyncTo { .. } => {
                                if player.try_send(cmd).is_err() {
                                    // Re-arm the dedup so the next snapshot
                                    // re-sends even an unchanged sample.
                                    self.wiring.forget_last_synced();
                                }
                            }
                            cmd @ PlayerCommand::SetBlockerOverlay(_) => {
                                if player.try_send(cmd).is_err() {
                                    self.wiring.forget_blocker_overlay();
                                }
                            }
                            // One-shot commands (Load, Shutdown, ShowOsd,
                            // Screenshot…) are not re-derived and must not
                            // be dropped: keep the awaited send.
                            cmd => {
                                let _ = player.send(cmd).await;
                            }
                        }
                    }
                }
                Directive::Mutate(mutation) => {
                    let name = mutation.name();
                    if self
                        .sync
                        .send(crate::actors::sync::SyncCommand::Mutate(Box::new(mutation)))
                        .await
                        .is_err()
                    {
                        tracing::debug!(mutation = name, "mutation dropped: sync actor is gone");
                    }
                }
                Directive::ReportEof(file) => {
                    let _ = self
                        .network
                        .send(crate::actors::network::NetworkCommand::SendReliable(
                            Box::new(dessplay_core::net::ServerControl::EofReached { file }),
                        ))
                        .await;
                }
                Directive::Resolve { file, filename } => {
                    let _ = self
                        .file
                        .send(FileCommand::Resolve { file, filename })
                        .await;
                }
                Directive::RecordWatched {
                    file,
                    series_id,
                    series_name,
                    filename,
                } => {
                    let _ = self
                        .file
                        .send(FileCommand::RecordWatched(crate::storage::WatchRecord {
                            hash: file,
                            series_id,
                            series_name,
                            filename,
                            watched_at: (self.clock)() as i64,
                        }))
                        .await;
                }
                Directive::CheckSeriesKnown {
                    file,
                    series_id,
                    series_name,
                } => {
                    let key = match series_id {
                        Some(id) => crate::storage::SeriesKey::AniDb(id),
                        None => crate::storage::SeriesKey::Name(series_name),
                    };
                    let _ = self
                        .file
                        .send(FileCommand::CheckSeriesKnown {
                            file,
                            series: series_id,
                            key,
                        })
                        .await;
                }
                Directive::RenderPlaceholder { file, lines } => {
                    let _ = self
                        .file
                        .send(FileCommand::RenderPlaceholder { file, lines })
                        .await;
                }
                Directive::OfferLocalCopies { file, filename } => {
                    // Answered by the run loop, which holds the storage
                    // the candidate ranking joins against.
                    lines.copy_offers.push(CopyOfferRequest { file, filename });
                }
                Directive::ForgetLocalFile { file } => {
                    let _ = self.file.send(FileCommand::ForgetLocalFile { file }).await;
                }
                Directive::AdoptDraggedFile { file, path, series } => {
                    // Same sink as the M-key map: persist the mapping, then
                    // the file actor's Resolved{Verified} flows back through
                    // `on_resolved`, flipping us to Ready and loading the
                    // real video (clearing the placeholder).
                    let _ = self
                        .file
                        .send(FileCommand::SetManualMapping { file, path, series })
                        .await;
                }
                Directive::SetDownloads {
                    wanted,
                    now_playing,
                } => {
                    let _ = self
                        .file
                        .send(FileCommand::SetDownloads {
                            wanted,
                            now_playing,
                        })
                        .await;
                }
                Directive::RunEviction {
                    protected,
                    group_watched,
                    playlist,
                } => {
                    let _ = self
                        .file
                        .send(FileCommand::RunEviction {
                            protected,
                            group_watched,
                            playlist,
                        })
                        .await;
                }
                Directive::Subtitle {
                    text,
                    speaker,
                    video_millis,
                } => lines.subtitles.push(SubtitleLine {
                    text,
                    speaker,
                    video_millis,
                    // Stamp arrival with the same clock chat/system lines
                    // use, so all three share one interleave domain.
                    arrival_millis: (self.clock)(),
                }),
                Directive::SystemLine { text } => lines.system.push(SystemNotice {
                    // Same shared clock as subtitles/chat: one interleave
                    // domain in the chat log.
                    timestamp: (self.clock)(),
                    text,
                }),
                Directive::GraceRefused { refusal, grace } => {
                    let text = self.grace_refused_notice(refusal, &grace);
                    // The user acted in the player, maybe fullscreen: say
                    // it there too.
                    if let Some(player) = &self.player {
                        let _ = player.send(PlayerCommand::ShowOsd(text.clone())).await;
                    }
                    lines.system.push(SystemNotice {
                        timestamp: (self.clock)(),
                        text,
                    });
                }
            }
        }
        lines
    }

    /// A file-transfer message relayed from a peer: hand it to the file
    /// actor (download scheduling or serving).
    pub async fn on_network_peer(
        &self,
        from: dessplay_core::net::PeerId,
        message: Box<dessplay_core::net::PeerMessage>,
    ) {
        let _ = self
            .file
            .send(FileCommand::PeerMessage { from, message })
            .await;
    }

    /// A per-transfer data stream is live (either direction): hand it to
    /// the file actor, which owns it from here.
    pub async fn on_transfer_stream(
        &self,
        peer: dessplay_core::net::PeerId,
        file: dessplay_core::types::Ed2kHash,
        outbound: bool,
        stream: dessplay_core::net::BiStream,
    ) {
        let _ = self
            .file
            .send(FileCommand::TransferStream {
                peer,
                file,
                outbound,
                stream,
            })
            .await;
    }

    /// The network layer answered a stream-open request with failure:
    /// forward it so the file actor clears its pending queue and
    /// retries on its own tick (the answered-request contract).
    pub async fn on_transfer_stream_failed(
        &self,
        peer: dessplay_core::net::PeerId,
        file: dessplay_core::types::Ed2kHash,
    ) {
        let _ = self
            .file
            .send(FileCommand::TransferStreamFailed { peer, file })
            .await;
    }

    /// The control connection died — and the server tears down the
    /// session's transfer connection with it, taking any unanswered
    /// stream opens along. Tell the file actor so pending queues fail
    /// instead of waiting on answers that died with the link.
    pub async fn on_transfer_link_reset(&self) {
        let _ = self.file.send(FileCommand::TransferLinkReset).await;
    }

    async fn spawn_player(&mut self) {
        let Some(factory) = self.factory.take() else {
            return; // already spawned and gone (fatal launch failure)
        };
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(crate::actors::player::run(
            factory,
            std::sync::Arc::clone(&self.clock),
            rx,
            self.player_out_tx.clone(),
        ));
        let _ = tx.send(PlayerCommand::ClockOffset(self.clock_offset)).await;
        self.player = Some(tx);
    }

    /// Dispatch one file-actor output. Returns subtitle lines (always
    /// empty here, for a uniform shape with the other `on_*` methods)
    /// plus, for a hash-progress event, the [`HashEvent`] the caller
    /// forwards to the UI overlay. Resolution completions are applied
    /// through [`PlayerWiring::on_resolved`], so the caller passes the
    /// current view and peer list.
    pub async fn on_file_output(
        &mut self,
        output: FileOutput,
        view: &StateView,
        peers: &[PeerInfo],
    ) -> FileEffect {
        match output {
            FileOutput::Resolved { file, resolution } => {
                let directives = self.wiring.on_resolved(file, resolution, view, peers);
                self.execute(directives).await;
                FileEffect::None
            }
            FileOutput::Hash(HashEvent::Progress {
                path,
                done_bytes,
                total_bytes,
            }) => FileEffect::HashProgress {
                path,
                done_bytes,
                total_bytes,
            },
            FileOutput::Hash(HashEvent::Done(done)) => {
                let path = done.path.clone();
                let added = self.on_hashed(done).await;
                FileEffect::HashDone { path, added }
            }
            FileOutput::NyaaSearchProgress {
                request_id,
                progress,
            } => FileEffect::NyaaSearchProgress {
                request_id,
                progress,
            },
            FileOutput::NyaaSearchFinished {
                request_id,
                query,
                result,
            } => FileEffect::NyaaSearchFinished {
                request_id,
                query,
                result,
            },
            FileOutput::NyaaImportProgress {
                id,
                filename,
                stage,
                done_bytes,
                total_bytes,
            } => FileEffect::NyaaImportProgress {
                id,
                filename,
                stage,
                done_bytes,
                total_bytes,
            },
            FileOutput::NyaaImportFinished {
                id,
                filename,
                after,
                outcome,
            } => match outcome {
                crate::actors::file::NyaaImportOutcome::Added { hashed, .. } => {
                    let _ = self
                        .sync
                        .send(crate::actors::sync::SyncCommand::Mutate(Box::new(
                            Mutation::AddPlaylistAfter {
                                anchor: after,
                                new: dessplay_core::playlist::NewPlaylistEntry {
                                    hash: hashed.root,
                                    added_by: self.me.clone(),
                                    filename: filename.clone(),
                                    size_bytes: hashed.size_bytes,
                                    duration_millis: None,
                                },
                            },
                        )))
                        .await;
                    FileEffect::NyaaImportFinished {
                        id,
                        notice: format!("Added {filename} from Nyaa"),
                    }
                }
                crate::actors::file::NyaaImportOutcome::Stopped(reason) => {
                    FileEffect::NyaaImportFinished {
                        id,
                        notice: format!("Stopped Nyaa download ({filename}): {reason}"),
                    }
                }
                crate::actors::file::NyaaImportOutcome::Failed(error) => {
                    FileEffect::NyaaImportFinished {
                        id,
                        notice: format!("Nyaa add failed ({filename}): {error}"),
                    }
                }
            },
            FileOutput::SeriesKnown {
                file,
                series,
                known,
            } => {
                let directives = self
                    .wiring
                    .on_series_known(file, series, known, view, peers);
                self.execute(directives).await;
                FileEffect::None
            }
            FileOutput::PlaceholderReady { file, path } => {
                // Show the placeholder only if it's still the
                // now-playing file — and we don't already hold the real
                // video for it (a partial download can become playable
                // and load while the placeholder renders; it must not be
                // painted over). This is a direct Load that does not
                // touch the wiring's `loaded` state, so the real video
                // still loads if the file later becomes available.
                if view.now_playing == Some(file) && !self.wiring.holds_now_playing(view) {
                    let title = playlist_title(view, file);
                    self.execute(vec![Directive::Player(PlayerCommand::Load {
                        file,
                        path,
                        title,
                        // A placeholder has nothing to resume into.
                        resume_millis: None,
                    })])
                    .await;
                }
                FileEffect::None
            }
            FileOutput::SendPeer { to, message } => {
                let _ = self
                    .network
                    .send(crate::actors::network::NetworkCommand::SendPeer { to, message })
                    .await;
                FileEffect::None
            }
            FileOutput::OpenTransfer { to, file } => {
                let _ = self
                    .network
                    .send(crate::actors::network::NetworkCommand::OpenTransferStream { to, file })
                    .await;
                FileEffect::None
            }
            FileOutput::Availability { file, availability } => {
                // The advert reflects the download's state; the wiring
                // knows whether the player actually opened the partial
                // (see `correct_availability`).
                let availability = self.wiring.correct_availability(file, availability);
                let _ = self
                    .sync
                    .send(crate::actors::sync::SyncCommand::Mutate(Box::new(
                        Mutation::SetFileAvailability { file, availability },
                    )))
                    .await;
                FileEffect::None
            }
            FileOutput::DownloadComplete {
                file,
                path,
                assembled_in_place,
            } => {
                // A finished download is now a verified local copy:
                // resolve it (loads now-playing if we were waiting).
                let directives = self.wiring.note_local_file(file, path, assembled_in_place);
                self.execute(directives).await;
                FileEffect::None
            }
            FileOutput::DownloadPlayable { file, path } => {
                // Enough of the file is verified to play from here: load
                // the partial into the player if it's what we're waiting on.
                let directives = self.wiring.on_download_playable(file, path, view, peers);
                self.execute(directives).await;
                FileEffect::None
            }
            FileOutput::Archived { file, result } => {
                // The archive moved the file out of the cache (or failed).
                // Either way, tell the user via a local chat notice; on
                // success the bridge also refreshes the snapshot so the
                // "temporary" marker clears.
                if let Ok(path) = &result {
                    self.wiring.on_archived(file, path.clone());
                }
                FileEffect::Archived {
                    timestamp: (self.clock)(),
                    text: archive_notice(view, file, &result),
                }
            }
            FileOutput::LibraryIndexed { files } => {
                let directives = self.wiring.on_library_indexed(files, view);
                self.execute(directives).await;
                FileEffect::None
            }
            FileOutput::ScanProgress { done, total } => FileEffect::ScanProgress { done, total },
            FileOutput::WatchRecorded => FileEffect::WatchRecorded,
            FileOutput::Evicted { files } => {
                // The file actor deleted these cached copies and pruned
                // their bookkeeping. Forget the local resolution and
                // retract our availability so peers stop seeing us as a
                // source; the entry re-resolves to Missing if it matters
                // again.
                let directives = self.wiring.note_evicted(&files);
                self.execute(directives).await;
                FileEffect::Evicted { files }
            }
        }
    }
}

/// Resolve `file` to a List entry, auto-creating one (a `PutListEntry`
/// mutation to write alongside whatever action triggered creation) if
/// nothing claims it yet (design.md, Series Identity). `None` only when
/// the file has no metadata at all -- nothing to name a fresh entry with.
/// The synthesized id is deterministic
/// ([`dessplay_core::series_identity::derive_entry_id`]): two clients
/// independently resolving the same series converge on the same entry
/// instead of racing to create separate ones.
pub(crate) fn resolve_or_create_series_entry(
    view: &StateView,
    file: Ed2kHash,
) -> Option<(ListEntryId, Option<Mutation>)> {
    let (id, entry) = dessplay_core::series_identity::resolve_or_build_entry(view, file)?;
    Some((id, entry.map(|entry| Mutation::PutListEntry { id, entry })))
}

/// The series-watch preference a linked List entry implies for `user`: a
/// watcher commits (Watching — the group waits for them even when absent),
/// a non-watcher skips (NotWatching). The List link is the declarative
/// commitment route (design.md, The List), so the per-series auto-write
/// derived from it is *not* a user action and must not narrate. Returns
/// `None` when no linked entry with a non-empty watchers set covers
/// `series` (so a genuine first manual preference still narrates). Computed
/// purely from synced state, so every client suppresses identically.
fn list_implied_pref(
    view: &StateView,
    entry: ListEntryId,
    user: &UserId,
) -> Option<SeriesWatchState> {
    let entry = view.list_entries.get(&entry)?;
    (!entry.watchers.is_empty()).then(|| {
        if entry.watchers.contains(user) {
            SeriesWatchState::Watching
        } else {
            SeriesWatchState::NotWatching
        }
    })
}

/// Build the playlist-add mutation for an add-by-hash, taking the file's
/// identity from the synced catalog. `Err` (with a user notice) when the
/// catalog has no entry yet — no client has requested a lookup for this
/// hash, so we don't know its filename/size.
fn add_by_hash_mutation(
    me: &UserId,
    hash: Ed2kHash,
    after: Option<PlaylistEntryId>,
    view: &StateView,
) -> Result<Mutation, String> {
    let entry = view
        .file_catalog
        .get(&hash)
        .ok_or_else(|| "Can't add that yet — its file info hasn't synced.".to_string())?;
    Ok(Mutation::AddPlaylistAfter {
        anchor: after,
        new: dessplay_core::playlist::NewPlaylistEntry {
            hash,
            added_by: me.clone(),
            filename: entry.filename.clone(),
            size_bytes: entry.size_bytes,
            // Backfilled by the player's duration probe on first load (or
            // carried by the catalog later).
            duration_millis: entry.duration_millis,
        },
    })
}

/// The user-facing chat line for an archive result. Uses the playlist
/// entry's filename (falling back to the hash if the entry is gone).
fn archive_notice(view: &StateView, file: Ed2kHash, result: &Result<PathBuf, String>) -> String {
    let name = view
        .filename_of(file)
        .map(str::to_owned)
        .unwrap_or_else(|| file.to_string());
    match result {
        Ok(_) => format!("Archived {name}"),
        Err(error) => format!("Archive failed ({name}): {error}"),
    }
}

/// What a [`FileOutput`] means to the bridge loop after the shell has
/// applied its own side effects: a hashing-overlay update, or an output
/// the loop still needs to route (placeholder, eviction, …).
#[derive(Debug)]
pub enum FileEffect {
    /// Nothing further for the caller to do.
    None,
    /// Update the hashing progress overlay.
    HashProgress {
        /// File being hashed.
        path: PathBuf,
        /// Bytes read.
        done_bytes: u64,
        /// Total size (0 when unknowable).
        total_bytes: u64,
    },
    /// A hash finished; clear its overlay row and report any entries
    /// published to the playlist (in insertion order).
    HashDone {
        /// The file that finished.
        path: PathBuf,
        /// Entries published to the playlist as a result (empty on error or
        /// while buffered behind an earlier file in the same drop).
        added: Vec<PlaylistEntryId>,
    },
    /// Live work for a locally requested Nyaa search.
    NyaaSearchProgress {
        /// Unique local search request.
        request_id: u64,
        /// Current search work.
        progress: crate::torrent::nyaa::NyaaSearchProgress,
    },
    /// Results for the Nyaa search modal.
    NyaaSearchFinished {
        /// Unique local search request.
        request_id: u64,
        /// Echoed query.
        query: String,
        /// Safe single-file results or a request error.
        result: Result<Vec<crate::torrent::nyaa::NyaaBrowseResult>, String>,
    },
    /// Pending Nyaa import progress.
    NyaaImportProgress {
        /// Local import identity.
        id: crate::torrent::engine::TorrentImportId,
        /// Payload filename.
        filename: String,
        /// Current stage.
        stage: crate::actors::file::NyaaImportStage,
        /// Completed bytes.
        done_bytes: u64,
        /// Total bytes.
        total_bytes: u64,
    },
    /// A pending Nyaa import ended.
    NyaaImportFinished {
        /// Local import identity.
        id: crate::torrent::engine::TorrentImportId,
        /// Human-readable notice for the local chat log.
        notice: String,
    },
    /// An archive attempt finished (success or failure): show a local
    /// system chat line, and refresh the snapshot so a now-archived
    /// file loses its "temporary" marker.
    Archived {
        /// Shared-clock millis for the chat line.
        timestamp: u64,
        /// Human-readable result ("Archived …" / "Archive failed …").
        text: String,
    },
    /// Media-library scan hashing progress (the no-silent-work rule):
    /// the UI shows a transient one-line status while files are hashing.
    ScanProgress {
        /// Files hashed so far this scan.
        done: usize,
        /// Files needing a hash this scan.
        total: usize,
    },
    /// A watch was just recorded: refresh the snapshot so Recent Series
    /// re-reads watch history and reflects the new recency. Carries no
    /// data — watch recording produces no sync event of its own.
    WatchRecorded,
    /// Cached files were evicted: refresh the snapshot so the playlist
    /// pane drops the dim "temporary" marker for the removed rows.
    Evicted {
        /// The evicted file hashes.
        files: Vec<Ed2kHash>,
    },
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use dessplay_core::net::{Presence, Role};
    use dessplay_core::playlist::NewPlaylistEntry;
    use dessplay_core::state::CrdtState;
    use dessplay_core::types::{ActorId, PlaybackPosition, SeriesWatchState, SharedTimestamp};
    use std::num::NonZeroU64;

    use super::*;

    const A: ActorId = ActorId(1);

    fn hash(i: u8) -> Ed2kHash {
        Ed2kHash([i; 16])
    }

    fn ts(t: u64) -> SharedTimestamp {
        SharedTimestamp(t)
    }

    fn me() -> UserId {
        UserId::new("kim")
    }

    /// A verified `loaded` value for tests that force "we hold the real
    /// now-playing video" directly.
    fn loaded(i: u8) -> Option<LoadedFile> {
        Some(LoadedFile {
            file: hash(i),
            path: PathBuf::from("/media/ep1.mkv"),
            partial: false,
        })
    }

    fn user_seek(user: UserId, event_at: u64, from_millis: u64, to_millis: u64) -> UserSeek {
        UserSeek {
            user,
            file: hash(1),
            event_at: ts(event_at),
            from_millis,
            to_millis,
        }
    }

    fn peer(name: &str) -> PeerInfo {
        PeerInfo {
            username: UserId::new(name),
            role: Role::Interactive,
            presence: Presence::Present,
            addresses: vec![],
            connected_since: 0,
            grace_until: None,
        }
    }

    fn entry(i: u8, filename: &str) -> NewPlaylistEntry {
        NewPlaylistEntry {
            hash: hash(i),
            added_by: UserId::new("baughn"),
            filename: filename.into(),
            size_bytes: 1000,
            duration_millis: None,
        }
    }

    /// State with one playlist entry, now-playing, intent Playing.
    fn playing_state() -> CrdtState {
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "ep1.mkv"));
        state.set_now_playing(
            A,
            ts(2),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_playback_intent(A, ts(3), dessplay_core::types::PlaybackIntent::Playing);
        state
    }

    fn player_cmds(directives: &[Directive]) -> Vec<&PlayerCommand> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::Player(cmd) => Some(cmd),
                _ => None,
            })
            .collect()
    }

    /// Every file `directives` asks to fetch, with its fetch.
    fn fetches(directives: &[Directive]) -> Vec<(Ed2kHash, DownloadFetch)> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::SetDownloads { wanted, .. } => Some(wanted),
                _ => None,
            })
            .flatten()
            .filter_map(|w| w.fetch.clone().map(|f| (w.file, f)))
            .collect()
    }

    fn start_download_files(directives: &[Directive]) -> Vec<Ed2kHash> {
        fetches(directives).into_iter().map(|(f, _)| f).collect()
    }

    fn resolve_files(directives: &[Directive]) -> Vec<Ed2kHash> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::Resolve { file, .. } => Some(*file),
                _ => None,
            })
            .collect()
    }

    fn peer_p(name: &str, presence: Presence) -> PeerInfo {
        PeerInfo {
            presence,
            ..peer(name)
        }
    }

    fn seeder(name: &str) -> PeerInfo {
        PeerInfo {
            role: Role::Seeder,
            ..peer(name)
        }
    }

    /// The narrator's system-chat lines among a directive batch.
    fn system_texts(directives: &[Directive]) -> Vec<String> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::SystemLine { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// Baseline with `view1`/`peers1`, then narrate the diff to
    /// `view2`/`peers2`.
    fn narrate_diff(
        view1: &StateView,
        peers1: &[PeerInfo],
        view2: &StateView,
        peers2: &[PeerInfo],
    ) -> Vec<String> {
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(view1, peers1);
        system_texts(&wiring.on_state(view2, peers2))
    }

    #[test]
    fn narrator_first_snapshot_is_silent() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        assert!(system_texts(&wiring.on_state(&view, &[peer("kim")])).is_empty());
    }

    #[test]
    fn narrator_join_leave_lost_back() {
        let view = playing_state().view();
        let kb = [peer("kim"), peer("baughn")];
        let kbn = [peer("kim"), peer("baughn"), peer("nero")];
        assert_eq!(narrate_diff(&view, &kb, &view, &kbn), ["nero joined"]);
        assert_eq!(narrate_diff(&view, &kbn, &view, &kb), ["nero left"]);

        let lost = [peer("kim"), peer_p("nero", Presence::Lost)];
        let present = [peer("kim"), peer("nero")];
        assert_eq!(
            narrate_diff(&view, &present, &view, &lost),
            ["nero's connection dropped — everyone paused"]
        );
        assert_eq!(
            narrate_diff(&view, &lost, &view, &present),
            ["nero is back"]
        );
    }

    fn graced(name: &str, presence: Presence) -> PeerInfo {
        PeerInfo {
            grace_until: Some(1_000_000),
            ..peer_p(name, presence)
        }
    }

    #[test]
    fn narrator_outage_grace_lines() {
        let view = playing_state().view();
        let present = [peer("kim"), peer("nero")];
        let dropped = [peer("kim"), graced("nero", Presence::Lost)];
        let ran_out = [peer("kim"), peer_p("nero", Presence::Departed)];
        assert_eq!(
            narrate_diff(&view, &present, &view, &dropped),
            ["nero's connection dropped — playing on for 3 minutes; pause and seek are locked"]
        );
        // Lost -> Departed inside the window is still a leave...
        let departed_in_window = [peer("kim"), graced("nero", Presence::Departed)];
        assert_eq!(
            narrate_diff(&view, &dropped, &view, &departed_in_window),
            ["nero left"]
        );
        // ...and the window running out says so.
        assert_eq!(
            narrate_diff(&view, &departed_in_window, &view, &ran_out),
            ["nero is still away — playback paused"]
        );
        // A return inside the window.
        assert_eq!(
            narrate_diff(&view, &dropped, &view, &present),
            ["nero is back"]
        );
    }

    #[test]
    fn narrator_explains_the_rejoin_anchor() {
        let before = playing_state();
        let anchored = |user: &str| {
            let mut state = playing_state();
            state.set_seek_authority(
                A,
                ts(9),
                SeekAuthority::Anchor {
                    user: UserId::new(user),
                    file: hash(1),
                },
            );
            state.view()
        };
        let peers = [peer("kim"), peer("nero")];
        assert_eq!(
            narrate_diff(&before.view(), &peers, &anchored("nero"), &peers),
            ["Picking up from nero's position so nobody misses anything"]
        );
        assert_eq!(
            narrate_diff(&before.view(), &peers, &anchored("kim"), &peers),
            ["Picking up from your position so nobody misses anything"]
        );
    }

    #[test]
    fn narrator_speaks_to_us_about_our_own_link() {
        // Offline, the client lists itself Lost (inside its own window,
        // then past it); the server's list brings it back.
        let view = playing_state().view();
        let online = [peer("kim"), peer("nero")];
        let dropped = [graced("kim", Presence::Lost), peer("nero")];
        let ran_out = [peer_p("kim", Presence::Lost), peer("nero")];
        assert_eq!(
            narrate_diff(&view, &online, &view, &dropped),
            ["Your connection dropped — playing on for 3 minutes"]
        );
        assert_eq!(
            narrate_diff(&view, &dropped, &view, &ran_out),
            ["Still no connection — paused"]
        );
        assert_eq!(
            narrate_diff(&view, &ran_out, &view, &online),
            ["Reconnected"]
        );
    }

    #[test]
    fn outage_grace_overlay_and_player_lock() {
        let view = playing_state().view();
        let mut wiring = PlayerWiring::new(me());
        wiring.loaded = Some(LoadedFile {
            file: hash(1),
            path: "/media/ep1.mkv".into(),
            partial: false,
        });
        let out = wiring.on_state(&view, &[peer("kim"), graced("nero", Presence::Lost)]);
        let cmds = player_cmds(&out);
        assert!(
            cmds.iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetGraceLock(true)))
        );
        assert!(
            cmds.iter().any(|cmd| matches!(
                cmd,
                PlayerCommand::SetBlockerOverlay(Some(text))
                    if text == "nero's connection dropped — playing on; pause and seek are locked"
            )),
            "expected the grace overlay, got {out:?}"
        );
        // A refusal the player reports is worded with the window.
        let out = wiring.on_player(PlayerOutput::GraceRefused(GraceRefusal::Seek), &view);
        assert!(matches!(
            out.as_slice(),
            [Directive::GraceRefused { refusal: GraceRefusal::Seek, grace }]
                if grace.user == UserId::new("nero")
        ));

        let out = wiring.on_state(&view, &[peer("kim"), peer("nero")]);
        let cmds = player_cmds(&out);
        assert!(
            cmds.iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetGraceLock(false)))
        );
        assert!(
            cmds.iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetBlockerOverlay(None)))
        );
    }

    #[test]
    fn grace_refused_lines_name_the_wait() {
        let grace = derive::OutageGrace {
            user: UserId::new("nero"),
            until: 200_000,
        };
        assert_eq!(
            grace_refused_line(GraceRefusal::Pause, &grace, &me(), 49_500),
            "Can't pause for 2:31 — nero's connection dropped; playing on so they can catch up"
        );
        assert_eq!(
            grace_refused_line(GraceRefusal::FileChange, &grace, &me(), 199_000),
            "Can't change the file for 0:01 — nero's connection dropped; playing on so they can catch up"
        );
        let mine = derive::OutageGrace {
            user: me(),
            until: 200_000,
        };
        assert_eq!(
            grace_refused_line(GraceRefusal::Seek, &mine, &me(), 80_000),
            "Can't seek while reconnecting (2:00 left)"
        );
    }

    #[test]
    fn narrator_excludes_seeders() {
        let view = playing_state().view();
        let before = [peer("kim")];
        let after = [peer("kim"), seeder("nas")];
        assert!(narrate_diff(&view, &before, &view, &after).is_empty());
    }

    #[test]
    fn narrator_pause_resume_away_back() {
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];

        let mut state = playing_state();
        let v0 = state.view();
        state.set_manual_override(A, ts(10), baughn.clone(), Some(ManualState::Paused));
        let v_paused = state.view();
        assert_eq!(
            narrate_diff(&v0, &peers, &v_paused, &peers),
            ["baughn paused"]
        );

        state.set_manual_override(A, ts(11), baughn.clone(), None);
        let v_resumed = state.view();
        assert_eq!(
            narrate_diff(&v_paused, &peers, &v_resumed, &peers),
            ["baughn unpaused"]
        );

        // Away by another user names both; clearing it reads "is back".
        let mut state = playing_state();
        let v0 = state.view();
        state.set_manual_override(
            A,
            ts(10),
            baughn.clone(),
            Some(ManualState::Away { set_by: me() }),
        );
        let v_away = state.view();
        assert_eq!(
            narrate_diff(&v0, &peers, &v_away, &peers),
            ["kim marked baughn away"]
        );
        state.set_manual_override(A, ts(11), baughn.clone(), None);
        let v_back = state.view();
        assert_eq!(
            narrate_diff(&v_away, &peers, &v_back, &peers),
            ["baughn is back"]
        );
    }

    #[test]
    fn narrator_reserves_pause_words_for_real_playback_changes() {
        // #17: "paused"/"unpaused" only when video actually stops/starts.
        let baughn = UserId::new("baughn");
        let kim = UserId::new("kim");
        let peers = [peer("kim"), peer("baughn")];

        // Nothing is playing (intent Paused): marking yourself paused is
        // "not ready", not "paused".
        let mut state = playing_state();
        state.set_playback_intent(A, ts(5), PlaybackIntent::Paused);
        let v0 = state.view();
        state.set_manual_override(A, ts(10), baughn.clone(), Some(ManualState::Paused));
        let v1 = state.view();
        assert_eq!(
            narrate_diff(&v0, &peers, &v1, &peers),
            ["baughn is not ready"]
        );

        // Clearing your pause while someone else still blocks: playback
        // does not start, so it reads "is ready", not "unpaused".
        let mut state = playing_state();
        state.set_manual_override(A, ts(10), baughn.clone(), Some(ManualState::Paused));
        state.set_manual_override(A, ts(11), kim.clone(), Some(ManualState::Paused));
        let v0 = state.view();
        state.set_manual_override(A, ts(12), baughn.clone(), None);
        let v1 = state.view();
        assert_eq!(narrate_diff(&v0, &peers, &v1, &peers), ["baughn is ready"]);

        // The real transitions keep the real words (also covered by
        // narrator_pause_resume_away_back): kim's clear starts playback.
        let v2 = {
            state.set_manual_override(A, ts(13), kim.clone(), None);
            state.view()
        };
        assert_eq!(narrate_diff(&v1, &peers, &v2, &peers), ["kim unpaused"]);
    }

    #[test]
    fn narrator_become_ready_narrates_one_line() {
        // Regression: Ctrl-R / /ready (become_ready) is a single action that
        // writes BOTH a manual-override clear AND a NotWatching -> Maybe flip
        // of the now-playing series. The narrator must emit ONE line, not
        // "baughn unpaused" + "baughn set ... to maybe" (design.md, System
        // Messages: "one line per action, not one per register").
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];

        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let entry = link_series(&mut state, ts(1), 7);
        // Stuck Paused + auto-NotWatching (e.g. a missing unknown-series file).
        state.set_manual_override(A, ts(10), baughn.clone(), Some(ManualState::Paused));
        state.set_series_preference(
            A,
            ts(11),
            baughn.clone(),
            entry,
            SeriesWatchState::NotWatching,
            None,
        );
        let v0 = state.view();

        // One become_ready action: clear the override AND flip to Maybe.
        state.set_manual_override(A, ts(12), baughn.clone(), None);
        state.set_series_preference(
            A,
            ts(13),
            baughn.clone(),
            entry,
            SeriesWatchState::Maybe,
            None,
        );
        let v1 = state.view();

        assert_eq!(narrate_diff(&v0, &peers, &v1, &peers), ["baughn unpaused"]);
    }

    #[test]
    fn narrator_self_away() {
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];
        let mut state = playing_state();
        let v0 = state.view();
        state.set_manual_override(
            A,
            ts(10),
            baughn.clone(),
            Some(ManualState::Away {
                set_by: baughn.clone(),
            }),
        );
        let v1 = state.view();
        assert_eq!(narrate_diff(&v0, &peers, &v1, &peers), ["baughn is away"]);
    }

    #[test]
    fn narrator_not_watching_and_watching_now_playing_series() {
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];

        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let entry = link_series(&mut state, ts(1), 7);
        let v0 = state.view();
        state.set_series_preference(
            A,
            ts(20),
            baughn.clone(),
            entry,
            SeriesWatchState::NotWatching,
            None,
        );
        let v_not = state.view();
        assert_eq!(
            narrate_diff(&v0, &peers, &v_not, &peers),
            ["baughn set to not-watching Some Show (by baughn)"]
        );

        state.set_series_preference(
            A,
            ts(21),
            baughn.clone(),
            entry,
            SeriesWatchState::Watching,
            None,
        );
        let v_yes = state.view();
        assert_eq!(
            narrate_diff(&v_not, &peers, &v_yes, &peers),
            ["baughn is committed to Some Show (by baughn)"]
        );

        // Watching -> Maybe (the default) is narrated too.
        state.set_series_preference(
            A,
            ts(22),
            baughn.clone(),
            entry,
            SeriesWatchState::Maybe,
            None,
        );
        let v_maybe = state.view();
        assert_eq!(
            narrate_diff(&v_yes, &peers, &v_maybe, &peers),
            ["baughn set Some Show to maybe (by baughn)"]
        );
    }

    #[test]
    fn narrator_attributes_a_mark_others_write_to_the_real_setter() {
        // design.md #7/#13: `n` on the Users pane / `/skip <name>` writes
        // another user's preference, attributed to the actor — the narrator
        // must name them, not fall back to the (absent) subject.
        let baughn = UserId::new("baughn");
        let kim = UserId::new("kim");
        let peers = [peer("kim"), peer("baughn")];

        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let entry = link_series(&mut state, ts(1), 7);
        let v0 = state.view();
        state.set_series_preference(
            A,
            ts(20),
            kim.clone(),
            entry,
            SeriesWatchState::NotWatching,
            Some(baughn.clone()),
        );
        let v1 = state.view();
        assert_eq!(
            narrate_diff(&v0, &peers, &v1, &peers),
            ["kim set to not-watching Some Show (by baughn)"]
        );
    }

    #[test]
    fn series_preference_change_is_logged_at_info_with_diagnostic_context() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct LogWriter(Arc<Mutex<Vec<u8>>>);

        impl std::io::Write for LogWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = LogWriter(Arc::clone(&captured));
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            let peers = [peer("kim"), peer("baughn")];
            let mut state = playing_state();
            with_metadata(&mut state, hash(1), Some(7));
            let entry = link_series(&mut state, ts(1), 7);
            let v0 = state.view();
            state.set_series_preference(
                A,
                ts(7),
                UserId::new("kim"),
                entry,
                SeriesWatchState::NotWatching,
                Some(UserId::new("baughn")),
            );
            let v1 = state.view();
            let _ = narrate_diff(&v0, &peers, &v1, &peers);
        });

        let bytes = captured.lock().unwrap().clone();
        let logs = String::from_utf8(bytes).unwrap();
        assert!(logs.contains("series preference changed"), "{logs}");
        assert!(logs.contains("user=kim"), "{logs}");
        assert!(logs.contains("entry=7"), "{logs}");
        assert!(logs.contains("name=Some Show"), "{logs}");
        assert!(logs.contains("previous=Maybe"), "{logs}");
        assert!(logs.contains("current=NotWatching"), "{logs}");
        assert!(logs.contains("set_by=baughn"), "{logs}");
    }

    #[test]
    fn narrator_reports_manual_change_after_list_auto_write() {
        // Regression: the List-watchers auto-write suppression must be a
        // one-shot. After a series is auto-written (here: kim is a watcher,
        // so it auto-commits), the local user's *later* manual /watch /
        // /maybe / /skip changes for that series must still narrate — only
        // the initial None -> auto transition is silenced.
        use dessplay_core::types::ListEntryId;
        let me = me();
        let entry = ListEntryId(1);
        let peers = [peer("kim")];

        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        state.put_list_entry(A, ts(10), entry, list_entry(Some(7), &["kim"]));

        let mut wiring = PlayerWiring::new(me.clone());
        // Baseline: the List auto-write fires (kim is a watcher -> Watching),
        // populating the per-session suppression set.
        let baseline = wiring.on_state(&state.view(), &peers);
        assert!(
            preference_writes(&baseline).contains(&(entry, SeriesWatchState::Watching)),
            "List membership should auto-commit: {:?}",
            preference_writes(&baseline)
        );

        // The auto-write lands; its own narration is suppressed (intended).
        state.set_series_preference(
            A,
            ts(11),
            me.clone(),
            entry,
            SeriesWatchState::Watching,
            None,
        );
        let auto = wiring.on_state(&state.view(), &peers);
        assert!(
            !system_texts(&auto).iter().any(|l| l.contains("committed")),
            "the initial auto-write must stay silent: {:?}",
            system_texts(&auto)
        );

        // A later manual /skip MUST narrate (this is the regression).
        state.set_series_preference(
            A,
            ts(12),
            me.clone(),
            entry,
            SeriesWatchState::NotWatching,
            None,
        );
        let manual = wiring.on_state(&state.view(), &peers);
        assert_eq!(
            system_texts(&manual),
            ["kim set to not-watching Some Show (by kim)"]
        );
    }

    #[test]
    fn narrator_list_auto_write_is_consistent_across_clients() {
        // Regression: narration must be a pure function of *synced* state.
        // A List entry linked to the now-playing series auto-writes each
        // watcher's own preference, which syncs to everyone. The
        // suppression of that auto-write must be derived from the synced
        // List (not per-client local state), or every client narrates a
        // DIFFERENT set of lines for the SAME synced inputs — violating
        // "every client diffs the same synced inputs, every client narrates
        // the same lines" (design.md, System Messages).
        use dessplay_core::types::ListEntryId;
        let entry = ListEntryId(1);
        let baughn = UserId::new("baughn");
        let kim = UserId::new("kim");
        let peers = [peer("baughn"), peer("kim")];

        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        state.put_list_entry(A, ts(10), entry, list_entry(Some(7), &["baughn", "kim"]));
        let v0 = state.view();

        // Both watchers' clients write their own List-derived preference
        // (Watching, since both are watchers); both syncs reach everyone.
        state.set_series_preference(
            A,
            ts(11),
            baughn.clone(),
            entry,
            SeriesWatchState::Watching,
            None,
        );
        state.set_series_preference(
            A,
            ts(12),
            kim.clone(),
            entry,
            SeriesWatchState::Watching,
            None,
        );
        let v1 = state.view();

        // Two different clients diffing the identical synced transition.
        let mut w_baughn = PlayerWiring::new(baughn.clone());
        w_baughn.on_state(&v0, &peers);
        let baughn_lines = system_texts(&w_baughn.on_state(&v1, &peers));

        let mut w_kim = PlayerWiring::new(kim.clone());
        w_kim.on_state(&v0, &peers);
        let kim_lines = system_texts(&w_kim.on_state(&v1, &peers));

        assert_eq!(
            baughn_lines, kim_lines,
            "clients narrated different lines for the same synced transition"
        );
        // ...and specifically, the List auto-writes are silent on both.
        assert!(
            baughn_lines.is_empty(),
            "List-derived auto-writes must not narrate: {baughn_lines:?}"
        );
    }

    #[test]
    fn narrator_ignores_other_series_preference() {
        // A preference for a series other than now-playing's (e.g. the
        // List's bulk auto-writes) is not narrated.
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let v0 = state.view();
        state.set_series_preference(
            A,
            ts(20),
            baughn,
            dessplay_core::types::ListEntryId(99),
            SeriesWatchState::NotWatching,
            None,
        );
        let v1 = state.view();
        assert!(narrate_diff(&v0, &peers, &v1, &peers).is_empty());
    }

    #[test]
    fn narrator_now_playing_manual_vs_eof() {
        let peers = [peer("kim")];

        // Manual selection: prior file not watched -> "Now playing".
        let mut state = playing_state();
        state.push_playlist_entry(A, ts(4), entry(2, "ep2.mkv"));
        let v0 = state.view();
        state.set_now_playing(
            A,
            ts(10),
            Some(dessplay_core::types::NowPlaying::file(hash(2))),
        );
        let v_manual = state.view();
        assert_eq!(
            narrate_diff(&v0, &peers, &v_manual, &peers),
            ["Now playing: ep2.mkv"]
        );

        // EOF advance: prior file's watched flag flips true -> "Up next".
        let mut state = playing_state();
        state.push_playlist_entry(A, ts(4), entry(2, "ep2.mkv"));
        let v0 = state.view();
        state.set_watched(A, ts(9), hash(1), true);
        state.set_now_playing(
            A,
            ts(10),
            Some(dessplay_core::types::NowPlaying::file(hash(2))),
        );
        let v_eof = state.view();
        assert_eq!(
            narrate_diff(&v0, &peers, &v_eof, &peers),
            ["Up next: ep2.mkv"]
        );
    }

    #[test]
    fn narrator_seek_over_threshold_only() {
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];

        let mut state = playing_state();
        state.set_seek_authority(A, ts(5), SeekAuthority::Server);
        let v0 = state.view();

        state.set_seek_authority(
            A,
            ts(7),
            SeekAuthority::User(user_seek(baughn.clone(), 7, 1_000, 60_000)),
        );
        let v_jump = state.view();
        assert_eq!(
            narrate_diff(&v0, &peers, &v_jump, &peers),
            ["baughn skipped 0:01 → 1:00"]
        );

        // A sub-5s move -> not narrated.
        let mut state = playing_state();
        state.set_seek_authority(A, ts(5), SeekAuthority::Server);
        let v0 = state.view();
        state.set_seek_authority(
            A,
            ts(7),
            SeekAuthority::User(user_seek(baughn, 7, 1_000, 3_000)),
        );
        let v_small = state.view();
        assert!(narrate_diff(&v0, &peers, &v_small, &peers).is_empty());
    }

    #[test]
    fn narrator_reports_the_first_user_seek_after_server_authority() {
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];
        let mut state = playing_state();
        state.set_seek_authority(A, ts(5), SeekAuthority::Server);
        let before = state.view();

        state.set_seek_authority(
            A,
            ts(7),
            SeekAuthority::User(user_seek(baughn, 7, 1_000, 60_000)),
        );

        assert_eq!(
            narrate_diff(&before, &peers, &state.view(), &peers),
            ["baughn skipped 0:01 → 1:00"]
        );
    }

    /// A delayed explicit seek for another file must not be narrated after a
    /// now-playing transition.
    #[test]
    fn narrator_ignores_a_stale_wrong_file_prev_seek_sample() {
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];
        let mut state = playing_state();
        state.set_seek_authority(A, ts(5), SeekAuthority::Server);
        let v0 = state.view();
        let mut seek = user_seek(baughn, 7, 1_000, 60_000);
        seek.file = hash(2);
        state.set_seek_authority(A, ts(7), SeekAuthority::User(seek));
        let v1 = state.view();

        assert!(
            narrate_diff(&v0, &peers, &v1, &peers).is_empty(),
            "a wrong-file seek occurrence must not be narrated"
        );
    }

    #[test]
    fn narrator_burst_is_suppressed() {
        // A wholesale change (six joins at once) reads as a reconnect.
        let view = playing_state().view();
        let before = [peer("kim")];
        let after = [
            peer("kim"),
            peer("a"),
            peer("b"),
            peer("c"),
            peer("d"),
            peer("e"),
            peer("f"),
        ];
        assert!(narrate_diff(&view, &before, &view, &after).is_empty());
    }

    /// An archive (manual or automatic) moves the now-playing file while
    /// the player has it open. The wiring must follow the move in its
    /// bookkeeping — resolution *and* loaded path — without reloading:
    /// auto-archive fires at 85% of playback, where a reload is a
    /// visible hiccup, and a stale resolution would send a rewatch to
    /// the vanished cache path.
    #[test]
    fn archived_now_playing_re_keys_bookkeeping_without_reload() {
        let view = playing_state().view();
        let peers = [peer("kim")];
        let mut wiring = PlayerWiring::new(me());
        let out = wiring.on_resolved(
            hash(1),
            Resolution::Verified("/cache/files/aa".into()),
            &view,
            &peers,
        );
        assert!(
            player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. })),
            "the verified copy loads: {out:?}"
        );

        wiring.on_archived(hash(1), "/media/Frieren/ep1.mkv".into());
        let out = wiring.on_state(&view, &peers);
        assert!(
            !player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. })),
            "an archive must not reload the playing file: {out:?}"
        );
        assert_eq!(
            wiring.resolved.get(&hash(1)),
            Some(&Resolution::Verified("/media/Frieren/ep1.mkv".into())),
            "a rewatch must load the library copy"
        );
    }

    #[test]
    fn archive_notice_uses_filename_and_reports_outcome() {
        let view = playing_state().view();
        assert_eq!(
            archive_notice(&view, hash(1), &Ok("/media/Frieren/ep1.mkv".into())),
            "Archived ep1.mkv"
        );
        assert_eq!(
            archive_notice(&view, hash(1), &Err("disk full".into())),
            "Archive failed (ep1.mkv): disk full"
        );
        // Unknown file (not in the playlist) falls back to the hash.
        let notice = archive_notice(&view, hash(9), &Ok("/x".into()));
        assert!(notice.starts_with("Archived "), "{notice}");
    }

    #[test]
    fn add_by_hash_builds_from_catalog_and_fails_without_it() {
        let mut state = CrdtState::new();
        state.set_file_catalog(
            A,
            ts(1),
            hash(5),
            dessplay_core::types::FileCatalogEntry {
                filename: "Frieren - 05.mkv".into(),
                size_bytes: 700_000_000,
                duration_millis: None,
            },
        );
        let view = state.view();

        // In the catalog: builds an AddPlaylistAfter with its identity.
        match add_by_hash_mutation(&me(), hash(5), None, &view) {
            Ok(Mutation::AddPlaylistAfter { anchor, new }) => {
                assert_eq!(anchor, None);
                assert_eq!(new.hash, hash(5));
                assert_eq!(new.filename, "Frieren - 05.mkv");
                assert_eq!(new.size_bytes, 700_000_000);
            }
            other => panic!("unexpected: {other:?}"),
        }

        // Not in the catalog yet: a user-facing notice, no mutation.
        assert!(add_by_hash_mutation(&me(), hash(9), None, &view).is_err());
    }

    /// The single RunEviction directive in a list (panics if absent).
    fn eviction(
        directives: &[Directive],
    ) -> (&HashSet<Ed2kHash>, &HashSet<Ed2kHash>, &HashSet<Ed2kHash>) {
        directives
            .iter()
            .find_map(|d| match d {
                Directive::RunEviction {
                    protected,
                    group_watched,
                    playlist,
                } => Some((protected, group_watched, playlist)),
                _ => None,
            })
            .expect("a RunEviction directive")
    }

    fn has_eviction(directives: &[Directive]) -> bool {
        directives
            .iter()
            .any(|d| matches!(d, Directive::RunEviction { .. }))
    }

    #[test]
    fn eviction_protects_now_playing_and_unwatched_not_watched_history() {
        // Playlist: ep1 (now-playing, watched), ep2 (unwatched), ep3
        // (watched, behind the group — play history).
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "ep1.mkv"));
        state.push_playlist_entry(A, ts(2), entry(2, "ep2.mkv"));
        state.push_playlist_entry(A, ts(3), entry(3, "ep3.mkv"));
        state.set_now_playing(
            A,
            ts(4),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_watched(A, ts(5), hash(1), true);
        state.set_watched(A, ts(6), hash(3), true);
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        let resolved = wiring.resolved_with_now_playing(&view);

        let directive = wiring.plan_eviction(&view, &resolved);
        let Directive::RunEviction {
            protected,
            group_watched,
            playlist,
        } = directive
        else {
            panic!("expected RunEviction");
        };

        // now-playing protected even though it is watched (a rewatch);
        // unwatched ep2 protected; watched-history ep3 left evictable.
        assert!(protected.contains(&hash(1)));
        assert!(protected.contains(&hash(2)));
        assert!(!protected.contains(&hash(3)));
        // group_watched carries every watched flag.
        assert_eq!(group_watched, HashSet::from([hash(1), hash(3)]));
        // playlist carries every entry (so a cached file *not* here is
        // recognized as unreferenced and evictable).
        assert_eq!(playlist, HashSet::from([hash(1), hash(2), hash(3)]));
    }

    #[test]
    fn eviction_fires_on_startup_and_now_playing_change_only() {
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "ep1.mkv"));
        state.push_playlist_entry(A, ts(2), entry(2, "ep2.mkv"));
        state.set_now_playing(
            A,
            ts(3),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        let mut wiring = PlayerWiring::new(me());
        wiring.note_state_adopted();

        // Startup: a pass fires.
        let first = wiring.on_state(&state.view(), &[peer("kim")]);
        assert!(has_eviction(&first));
        let (protected, _, _) = eviction(&first);
        assert!(protected.contains(&hash(1)));

        // Same now-playing on the next snapshot: no pass.
        let second = wiring.on_state(&state.view(), &[peer("kim")]);
        assert!(!has_eviction(&second));

        // now-playing advances (EOF): a fresh pass fires.
        state.set_now_playing(
            A,
            ts(4),
            Some(dessplay_core::types::NowPlaying::file(hash(2))),
        );
        let third = wiring.on_state(&state.view(), &[peer("kim")]);
        assert!(has_eviction(&third));
    }

    /// Regression (2026-08-21 review): `/resync` (and `--reset-sync`)
    /// leave the client holding an *empty* replica until the server's
    /// state is adopted. An eviction pass planned from that transient
    /// view sees no playlist and no now-playing, so it protects nothing
    /// — under `cache_retention = 0` it deleted every cached file,
    /// including the episode mpv had open. No eviction may run until a
    /// state has been loaded from disk or adopted from the server this
    /// session.
    #[test]
    fn eviction_waits_for_state_adoption() {
        let mut wiring = PlayerWiring::new(me());

        // Startup with an empty (post-reset) view: no pass, however
        // many snapshots arrive.
        let empty = CrdtState::new().view();
        assert!(!has_eviction(&wiring.on_state(&empty, &[peer("kim")])));
        assert!(!has_eviction(&wiring.on_state(&empty, &[peer("kim")])));

        // The server's state lands (adoption). The first pass after it
        // protects the playlist.
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "ep1.mkv"));
        state.push_playlist_entry(A, ts(2), entry(2, "ep2.mkv"));
        state.set_now_playing(
            A,
            ts(3),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        wiring.note_state_adopted();
        let first = wiring.on_state(&state.view(), &[peer("kim")]);
        assert!(has_eviction(&first));
        let (protected, _, playlist) = eviction(&first);
        assert!(protected.contains(&hash(1)));
        assert!(protected.contains(&hash(2)));
        assert_eq!(playlist, &HashSet::from([hash(1), hash(2)]));
    }

    #[test]
    fn note_evicted_retracts_only_advertised_copies() {
        let mut wiring = PlayerWiring::new(me());
        wiring
            .resolved
            .insert(hash(1), Resolution::Verified("/c/1".into()));

        // hash(1) was advertised → retracted; hash(2) was never local → no-op.
        let out = wiring.note_evicted(&[hash(1), hash(2)]);
        let retracted: Vec<Ed2kHash> = out
            .iter()
            .filter_map(|d| match d {
                Directive::Mutate(Mutation::SetFileAvailability {
                    file,
                    availability: FileAvailability::Missing,
                }) => Some(*file),
                _ => None,
            })
            .collect();
        assert_eq!(retracted, vec![hash(1)]);
        assert!(!wiring.resolved.contains_key(&hash(1)));
    }

    /// The hashes a directive list asks the server to look up.
    fn lookup_hashes(directives: &[Directive]) -> Vec<Ed2kHash> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::Mutate(Mutation::RequestLookup { info }) => Some(info.hash),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn library_index_requests_lookups_for_unknown_files_only() {
        let mut state = CrdtState::new();
        // hash(2) already has metadata; hash(1) and hash(3) don't.
        state.set_anidb_metadata(
            A,
            ts(1),
            hash(2),
            Some(dessplay_core::types::AniDbMetadata {
                source: dessplay_core::types::MetadataSource::AniDb,
                series_name: "Known".into(),
                series_id: Some(dessplay_core::types::AniDbSeriesId(7)),
                episode_number: Some("1".into()),
            }),
        );
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());

        let indexed = |h, size, name: &str, mtime| IndexedFile {
            hash: h,
            size,
            filename: name.to_string(),
            mtime,
            series_hint: None,
        };
        let files = vec![
            indexed(hash(1), 100, "a.mkv", 1_000),
            indexed(hash(2), 200, "b.mkv", 2_000),
            indexed(hash(3), 300, "c.mkv", 3_000),
        ];
        let out = wiring.on_library_indexed(files.clone(), &view);
        // hash(2) is skipped (already has metadata); the rest are requested.
        assert_eq!(lookup_hashes(&out), vec![hash(1), hash(3)]);

        // Re-reporting the same batch (every scan does) requests nothing
        // new — the per-session dedup holds.
        let again = wiring.on_library_indexed(files, &view);
        assert!(lookup_hashes(&again).is_empty());
    }

    #[test]
    fn load_failure_flips_to_missing_and_re_resolves() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        // Pretend the now-playing file resolved and loaded.
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &[peer("kim")],
        );

        let out = wiring.on_player(PlayerOutput::LoadFailed { file: hash(1) }, &view);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Directive::Mutate(Mutation::SetFileAvailability {
                    file,
                    availability: FileAvailability::Missing,
                }) if *file == hash(1)
            )),
            "load failure must flip the file to Missing: {out:?}"
        );
        assert!(
            out.iter().any(|d| matches!(
                d,
                Directive::Resolve { file, filename } if *file == hash(1) && filename == "ep1.mkv"
            )),
            "load failure must re-resolve the file: {out:?}"
        );
        // It must also tell the file actor to drop + prune its bookkeeping,
        // mirroring the serve-time guard (design.md: both runtime guards
        // "drop the local copy, prune its bookkeeping, ... re-resolve").
        assert!(
            out.iter()
                .any(|d| matches!(d, Directive::ForgetLocalFile { file } if *file == hash(1))),
            "load failure must forget/prune the local copy: {out:?}"
        );
    }

    #[test]
    fn unresolved_entries_trigger_one_resolve_each() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let first = wiring.on_state(&view, &[peer("kim")]);
        let resolves: Vec<_> = first
            .iter()
            .filter(|d| matches!(d, Directive::Resolve { .. }))
            .collect();
        assert_eq!(resolves.len(), 1);
        // Same view again: the resolve is pending, not re-issued.
        let second = wiring.on_state(&view, &[peer("kim")]);
        assert!(
            !second
                .iter()
                .any(|d| matches!(d, Directive::Resolve { .. })),
            "resolve must not be re-issued while pending"
        );
    }

    /// Belt-and-braces for the 2026-08-20 review's pending-resolve wedge:
    /// even if a `Resolved` answer is lost (a bug, a dropped channel), the
    /// entry must not stay pending for the process lifetime — after the
    /// retry window the resolve is re-requested.
    #[test]
    fn an_unanswered_resolve_is_re_requested_after_the_retry_window() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let first = wiring.on_state(&view, &[peer("kim")]);
        assert_eq!(resolve_files(&first), vec![hash(1)]);
        // The answer never arrives. Within the window: no re-request.
        for _ in 0..RESOLVE_RETRY_SNAPSHOTS - 1 {
            let out = wiring.on_state(&view, &[peer("kim")]);
            assert!(
                resolve_files(&out).is_empty(),
                "resolve re-requested before the retry window elapsed"
            );
        }
        // The window elapses: re-requested, exactly once.
        let out = wiring.on_state(&view, &[peer("kim")]);
        assert_eq!(
            resolve_files(&out),
            vec![hash(1)],
            "an unanswered resolve must be re-requested after the retry window"
        );
        // ...and the clock restarts: not again on the very next snapshot.
        let out = wiring.on_state(&view, &[peer("kim")]);
        assert!(resolve_files(&out).is_empty());
    }

    #[test]
    fn watched_history_behind_cursor_is_not_resolved() {
        // A group-watched entry *behind* the now-playing cursor is history:
        // we do not re-hash/re-fetch it. (An in-window watched entry — a
        // re-watch — *is* resolved; see
        // watched_in_window_redownloads_but_behind_cursor_does_not.)
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(2, "old.mkv")); // idx 0, behind cursor
        state.push_playlist_entry(A, ts(2), entry(1, "ep1.mkv")); // idx 1, now-playing
        state.set_now_playing(
            A,
            ts(3),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_playback_intent(A, ts(4), PlaybackIntent::Playing);
        state.set_watched(A, ts(5), hash(2), true);
        let mut wiring = PlayerWiring::new(me());
        let resolves = resolve_files(&wiring.on_state(&state.view(), &[peer("kim")]));
        assert_eq!(
            resolves,
            vec![hash(1)],
            "watched history behind the cursor must be skipped"
        );
    }

    #[test]
    fn verified_resolution_loads_now_playing_and_reports_ready() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        wiring.on_state(&view, &[peer("kim")]);
        let directives = wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &[peer("kim")],
        );
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetFileAvailability {
                availability: FileAvailability::Ready,
                ..
            })
        )));
        assert!(
            player_cmds(&directives)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. })),
            "verified now-playing must load"
        );
    }

    #[test]
    fn playable_download_loads_the_partial_and_speaks_for_the_group() {
        // Regression (design.md, File State): the group's gate opened once
        // everyone reached 20%, but the downloading client never loaded
        // the partial file — its player sat on the placeholder while the
        // group played on without it.
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);

        let out =
            wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        let load = player_cmds(&out).into_iter().find_map(|cmd| match cmd {
            PlayerCommand::Load {
                file, path, title, ..
            } => Some((*file, path.clone(), title.clone())),
            _ => None,
        });
        assert_eq!(
            load,
            Some((
                hash(1),
                PathBuf::from("/cache/files/aa"),
                Some("ep1.mkv".to_string())
            )),
            "a playable now-playing download must load the partial file"
        );

        // Re-emitted playable edges (the file actor re-offers ~1/s) are
        // no-ops once loaded.
        assert!(
            wiring
                .on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")])
                .is_empty()
        );

        // Holding the playing partial counts as holding the real video:
        // position ticks publish (every byte behind the window is
        // ed2k-verified, so the sample is as trustworthy as a Ready
        // holder's — and it feeds our own download anchor).
        let out = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 5_000,
            },
            &view,
        );
        assert!(
            out.iter()
                .any(|d| matches!(d, Directive::Mutate(Mutation::SetPlaybackPosition { .. }))),
            "a partial-file player must publish positions: {out:?}"
        );
    }

    #[test]
    fn playable_download_for_a_non_now_playing_file_does_not_load() {
        // A prefetch becoming playable must not clobber the player.
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let out =
            wiring.on_download_playable(hash(2), "/cache/files/bb".into(), &view, &[peer("kim")]);
        assert!(out.is_empty());
    }

    #[test]
    fn adopted_local_copy_at_a_new_path_reloads_the_player() {
        // Regression (2026-08-12 review): `loaded` was a bare hash, so
        // when the "local copy trumps the download" path deleted the
        // partial and resolved Verified at a media-root path, the
        // same-hash guard skipped the reload — the player kept playing
        // the deleted partial's orphaned inode while advertising Ready.
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);

        let out = wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &[peer("kim")],
        );
        let load = player_cmds(&out).into_iter().find_map(|cmd| match cmd {
            PlayerCommand::Load { path, .. } => Some(path.clone()),
            _ => None,
        });
        assert_eq!(
            load,
            Some(PathBuf::from("/media/ep1.mkv")),
            "a verified copy at a different path must re-issue the Load"
        );
    }

    #[test]
    fn in_place_download_completion_does_not_reload() {
        // The partial assembles at its final cache path, so the
        // download's own completion — same inode, the player's open fd
        // sees the full content — needs no reload (design.md, File
        // State). Only this genuinely-in-place case may skip the
        // reload; a verified copy *placed over* the same path is the
        // reload case (`import_completion_at_the_partial_path_reloads_
        // the_player` — this test used to conflate the two).
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);

        let out = wiring.note_local_file(hash(1), "/cache/files/aa".into(), true);
        assert!(
            !player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. })),
            "an in-place completion must not reload"
        );
        let out = wiring.on_state(&view, &[peer("kim")]);
        assert!(
            !player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. })),
            "later snapshots must not reload the same copy either"
        );
    }

    #[test]
    fn import_completion_at_the_partial_path_reloads_the_player() {
        // Regression (2026-08-20 review): the browse import lands its
        // verified payload at the same hash-addressed cache path the peer
        // download was assembling into — the cancel unlinks the partial
        // (mpv keeps its fd on the orphaned truncated inode) and the
        // placement creates a *new* inode at the old path. Path equality
        // then stood in for content identity: the completion flipped
        // `partial` off without a reload, so mpv played the deleted
        // orphan and its truncated EOF advanced the whole group.
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);

        // The import placed a fresh inode over the path (not the
        // download's own in-place completion).
        wiring.note_local_file(hash(1), "/cache/files/aa".into(), false);

        // Until the reload lands we do not hold the video: the orphan's
        // truncated EOF must not advance the group.
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert!(
            !out.iter().any(|d| matches!(d, Directive::ReportEof(_))),
            "the deleted orphan's EOF must not advance the group: {out:?}"
        );

        // The next snapshot must re-issue the Load for the fresh copy.
        let out = wiring.on_state(&view, &[peer("kim")]);
        let load = player_cmds(&out).into_iter().find_map(|cmd| match cmd {
            PlayerCommand::Load { path, .. } => Some(path.clone()),
            _ => None,
        });
        assert_eq!(
            load,
            Some(PathBuf::from("/cache/files/aa")),
            "a verified copy replacing the loaded partial's inode must re-issue the Load"
        );
    }

    #[test]
    fn partial_eof_away_from_the_end_is_not_reported() {
        // Regression (2026-08-12 review): a sparse partial reads zeros
        // past the fetched region, so mpv can report `eof-reached`
        // mid-episode (a stalled download, or a seek past the window).
        // Forwarding it would mark the episode watched and advance
        // now-playing for the whole group off one bogus report.
        let mut wiring = PlayerWiring::new(me());
        let view = timed_state(1_000_000).view();
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 400_000,
            },
            &view,
        );
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert!(
            !out.iter().any(|d| matches!(d, Directive::ReportEof(_))),
            "a partial's EOF at 40% of the duration must not be reported: {out:?}"
        );
    }

    #[test]
    fn partial_eof_at_the_end_is_reported() {
        // The genuine end of a still-flagged partial (position within
        // the epsilon of the duration) must still advance the group.
        let mut wiring = PlayerWiring::new(me());
        let view = timed_state(1_000_000).view();
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 999_000,
            },
            &view,
        );
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert!(
            out.iter().any(|d| matches!(d, Directive::ReportEof(_))),
            "a partial's EOF at the real end must be reported: {out:?}"
        );
    }

    /// `timed_state` plus our own `DownloadingPlayable` advert for
    /// hash(1) — the availability an actually-playing mid-download
    /// session has in view (the file actor's verdict, round-tripped
    /// through the sync state). Ticks recorded against this view count
    /// as verified positions for false-EOF recovery.
    fn playable_state(duration_millis: u64) -> CrdtState {
        let mut state = timed_state(duration_millis);
        state.set_file_availability(
            A,
            ts(10),
            me(),
            hash(1),
            FileAvailability::DownloadingPlayable {
                progress_bps: 4_000,
            },
        );
        state
    }

    /// The recovery seek targets in a directive list (None = a re-arm
    /// with no seek).
    fn recovery_seeks(directives: &[Directive]) -> Vec<Option<u64>> {
        player_cmds(directives)
            .iter()
            .filter_map(|cmd| match cmd {
                PlayerCommand::RecoverFalseEof { position_millis } => Some(*position_millis),
                _ => None,
            })
            .collect()
    }

    /// A wiring playing the now-playing entry as a partial, with one
    /// verified tick at `position` already observed.
    fn partial_playback_at(view: &StateView, position: u64) -> PlayerWiring {
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), view, &[peer("kim")]);
        wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: position,
            },
            view,
        );
        wiring
    }

    #[test]
    fn rejected_partial_eof_issues_a_recovery_command() {
        // Regression (2026-08-20 review): the partial-EOF gate was
        // one-sided. The player actor latches `eof_reported` the moment
        // it emits `Eof`, and the latch clears only on a `Load` or a
        // seek echo — neither of which a silently dropped report
        // triggers. mpv parked at the phantom end (`--keep-open`) and
        // even the *genuine* end-of-file EOF after the download
        // completed in place was swallowed: this client never advanced
        // the group off the episode. Rejecting a partial's EOF must
        // therefore issue a recovery command that re-arms the latch and
        // seeks back into verified data.
        let view = playable_state(1_000_000).view();
        let mut wiring = partial_playback_at(&view, 400_000);
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert!(
            !out.iter().any(|d| matches!(d, Directive::ReportEof(_))),
            "a partial's EOF at 40% must not be reported: {out:?}"
        );
        assert_eq!(
            recovery_seeks(&out),
            vec![Some(400_000)],
            "a rejected partial EOF must issue a recovery seek back to \
             the last verified position: {out:?}"
        );

        // The download completes in place while the recovery is
        // outstanding: mpv may be parked at the phantom end with no
        // further EOF ever coming (`--keep-open`, no reload), so the
        // wiring must reload the now-complete file through the normal
        // resolve path (2026-08-21 review).
        wiring.note_local_file(hash(1), "/cache/files/aa".into(), true);
        let out = wiring.on_state(&view, &[peer("kim")]);
        assert!(
            player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { file, .. } if *file == hash(1))),
            "an in-place completion with a rejected EOF outstanding must \
             re-issue the Load: {out:?}"
        );

        // The reloaded file plays to its real end: the genuine EOF must
        // still advance the group.
        wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 999_000,
            },
            &view,
        );
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert!(
            out.iter().any(|d| matches!(d, Directive::ReportEof(_))),
            "the genuine EOF after completion must still be reported: {out:?}"
        );
    }

    #[test]
    fn eof_recovery_never_repeats_a_seek_without_progress() {
        // Regression (2026-08-21 review): the recovery seek target was
        // `last_position` — the very position that produced the phantom
        // EOF — so mpv re-walked into the same zeros and the pair spun
        // EOF↔seek at IPC rate. A repeated rejection without progress
        // in between must re-arm without seeking; a tick past the
        // target re-opens the gate.
        let view = playable_state(1_000_000).view();
        let mut wiring = partial_playback_at(&view, 400_000);

        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert_eq!(recovery_seeks(&out), vec![Some(400_000)]);

        // The seek lands in the same data-less spot: EOF again, twice.
        // No further seeks — re-arm only.
        for _ in 0..2 {
            let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
            assert_eq!(
                recovery_seeks(&out),
                vec![None],
                "a repeated rejection without progress must not re-seek: {out:?}"
            );
        }

        // Real progress (a tick past the target) re-opens the gate: the
        // next rejection may seek again, to the new verified position.
        wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 450_000,
            },
            &view,
        );
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert_eq!(recovery_seeks(&out), vec![Some(450_000)]);
    }

    #[test]
    fn eof_recovery_with_no_position_for_the_file_rearms_without_seeking() {
        // Regression (2026-08-21 review): with no position attributed
        // to the file, the recovery seeked to `map_or(0, ..)` = 0 —
        // rewinding the episode and, with seek authority, publishing
        // position 0 to the whole group. "No honest position" must be
        // a re-arm, never an invented seek.
        let view = playable_state(1_000_000).view();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        // No tick ever attributed to the file: EOF right after load.
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert!(
            !out.iter().any(|d| matches!(d, Directive::ReportEof(_))),
            "the phantom EOF must still be rejected: {out:?}"
        );
        assert_eq!(
            recovery_seeks(&out),
            vec![None],
            "no honest position ⇒ re-arm without a seek: {out:?}"
        );
    }

    #[test]
    fn eof_recovery_ignores_the_unverified_user_seek_target() {
        // A user seek past the fetched window updates `last_position`
        // to the seek target — a provably data-less position (it is
        // what produced the phantom EOF). The recovery must seek to the
        // last *verified* position instead (2026-08-21 review).
        let view = playable_state(1_000_000).view();
        let mut wiring = partial_playback_at(&view, 400_000);
        wiring.on_player(
            PlayerOutput::UserSeeked {
                from_millis: 400_000,
                to_millis: 900_000,
            },
            &view,
        );
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert_eq!(
            recovery_seeks(&out),
            vec![Some(400_000)],
            "the recovery must target verified data, not the user's \
             data-less seek target: {out:?}"
        );
    }

    #[test]
    fn refilled_window_retries_the_recovery_seek() {
        // While a recovery is outstanding and mpv is parked (re-armed
        // but not seeked), the file actor's playable re-offer is the
        // retry signal: the window refilled, so the seek into verified
        // data is issued again (~1/s at most — the re-offer cadence).
        let view = playable_state(1_000_000).view();
        let mut wiring = partial_playback_at(&view, 400_000);
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert_eq!(recovery_seeks(&out), vec![Some(400_000)]);
        let out = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert_eq!(recovery_seeks(&out), vec![None], "parked, no re-seek");

        let out =
            wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        assert_eq!(
            recovery_seeks(&out),
            vec![Some(400_000)],
            "the playable re-offer must retry the recovery seek: {out:?}"
        );

        // Without an outstanding recovery the re-offer stays a no-op.
        wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 450_000,
            },
            &view,
        );
        let out =
            wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        assert!(
            out.is_empty(),
            "a re-offered playable edge for a healthy loaded file must \
             stay a no-op: {out:?}"
        );
    }

    #[test]
    fn unopenable_partial_is_not_reoffered_until_more_data_lands() {
        // Regression (2026-08-12 review): mpv failing to open a partial
        // (the canonical case: an .mp4 whose moov atom sits in the
        // unfetched tail) looped load → fail → full re-hash of the
        // moving sparse file → re-load, flapping availability
        // group-wide with no backoff. After a partial LoadFailed the
        // partial must not be re-offered until meaningfully more data
        // (+10%) lands, and no re-resolve may be issued while the
        // download is running (it can never verify).
        let mut state = playing_state();
        state.set_file_availability(
            A,
            ts(5),
            me(),
            hash(1),
            FileAvailability::DownloadingPlayable {
                progress_bps: 2_000,
            },
        );
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        let out =
            wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        assert!(
            player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. }))
        );

        // The player can't open it.
        let out = wiring.on_player(PlayerOutput::LoadFailed { file: hash(1) }, &view);
        assert!(
            !out.iter().any(|d| matches!(
                d,
                Directive::Resolve { .. } | Directive::ForgetLocalFile { .. }
            )),
            "an unopenable partial must not re-resolve (the download is still running): {out:?}"
        );

        // Re-offered at the same progress: refused.
        let out =
            wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        assert!(
            out.is_empty(),
            "the failed partial must not be re-offered without new data: {out:?}"
        );

        // Not enough new data yet (+9%): still refused.
        state.set_file_availability(
            A,
            ts(6),
            me(),
            hash(1),
            FileAvailability::DownloadingPlayable {
                progress_bps: 2_900,
            },
        );
        let view = state.view();
        let out =
            wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        assert!(out.is_empty(), "+9% is not meaningful new data: {out:?}");

        // +10%: worth another try.
        state.set_file_availability(
            A,
            ts(7),
            me(),
            hash(1),
            FileAvailability::DownloadingPlayable {
                progress_bps: 3_000,
            },
        );
        let view = state.view();
        let out =
            wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        assert!(
            player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. })),
            "+10% more data must re-offer the partial: {out:?}"
        );
    }

    #[test]
    fn partial_load_failure_gates_the_group() {
        // Regression (2026-08-20 review): after a partial `LoadFailed`
        // the arm recorded the failure and returned *no* directives, so
        // the client kept advertising `DownloadingPlayable` — which
        // permits playback — while holding no video: the group unpaused
        // and watched without them. The failure must immediately
        // downgrade our advert to plain `Downloading` (which blocks).
        let mut state = playing_state();
        state.set_file_availability(
            A,
            ts(5),
            me(),
            hash(1),
            FileAvailability::DownloadingPlayable {
                progress_bps: 2_000,
            },
        );
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);

        let out = wiring.on_player(PlayerOutput::LoadFailed { file: hash(1) }, &view);
        assert!(
            out.iter().any(|d| matches!(
                d,
                Directive::Mutate(Mutation::SetFileAvailability {
                    availability: FileAvailability::Downloading { .. },
                    ..
                })
            )),
            "an unopenable partial must gate the group (we hold no video): {out:?}"
        );

        // The file actor keeps re-advertising the download as playable
        // (it only knows the window is verified, not that the player
        // failed to open it): the advert must stay downgraded while the
        // retry is deferred…
        assert!(
            matches!(
                wiring.correct_availability(
                    hash(1),
                    FileAvailability::DownloadingPlayable {
                        progress_bps: 2_500
                    }
                ),
                FileAvailability::Downloading {
                    progress_bps: 2_500
                }
            ),
            "re-adverts must stay downgraded while the partial is unopenable"
        );

        // …and pass through again once enough new data lands for a
        // retry (the deferral clears with the re-offer).
        state.set_file_availability(
            A,
            ts(6),
            me(),
            hash(1),
            FileAvailability::DownloadingPlayable {
                progress_bps: 3_000,
            },
        );
        let view = state.view();
        let out =
            wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        assert!(
            player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. })),
            "+10% more data must re-offer the partial: {out:?}"
        );
        assert!(
            matches!(
                wiring.correct_availability(
                    hash(1),
                    FileAvailability::DownloadingPlayable {
                        progress_bps: 3_000
                    }
                ),
                FileAvailability::DownloadingPlayable { .. }
            ),
            "a re-offered partial advertises playable again"
        );
    }

    #[test]
    fn user_seek_reanchors_the_download_window_immediately() {
        // Regression (2026-08-12 review): the playable verdict and the
        // sequential fetch window are derived from `last_position`,
        // which only updated on `PositionTick` — so for 1–2s after a
        // seek past the downloaded region the client kept advertising
        // DownloadingPlayable while demuxing zeros. The seek itself
        // must re-anchor synchronously.
        let chunk = dessplay_core::net::CHUNK_SIZE;
        let mut state = CrdtState::new();
        state.push_playlist_entry(
            A,
            ts(1),
            NewPlaylistEntry {
                hash: hash(1),
                added_by: UserId::new("baughn"),
                filename: "ep1.mkv".into(),
                size_bytes: 1000 * chunk,
                duration_millis: NonZeroU64::new(1_000_000),
            },
        );
        state.set_now_playing(
            A,
            ts(2),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_playback_intent(A, ts(3), dessplay_core::types::PlaybackIntent::Playing);
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);

        // A user seek to 50% — no PositionTick yet.
        wiring.on_player(
            PlayerOutput::UserSeeked {
                from_millis: 0,
                to_millis: 500_000,
            },
            &view,
        );
        let anchor = fetches(&wiring.on_state(&view, &[peer("kim")]))
            .first()
            .map(|(_, f)| f.play_chunk);
        assert_eq!(
            anchor,
            Some(500),
            "a user seek must re-anchor the download window without waiting for a tick"
        );
    }

    #[test]
    fn download_anchor_follows_our_playback_position() {
        let chunk = dessplay_core::net::CHUNK_SIZE;
        let mut state = CrdtState::new();
        state.push_playlist_entry(
            A,
            ts(1),
            NewPlaylistEntry {
                hash: hash(1),
                added_by: UserId::new("baughn"),
                filename: "ep1.mkv".into(),
                size_bytes: 1000 * chunk,
                duration_millis: NonZeroU64::new(1_000_000),
            },
        );
        state.set_now_playing(
            A,
            ts(2),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_playback_intent(A, ts(3), dessplay_core::types::PlaybackIntent::Playing);
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&view, &[peer("kim")]);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);

        let anchor = |directives: &[Directive]| {
            fetches(directives)
                .into_iter()
                .find_map(|(file, f)| (file == hash(1)).then_some(f.play_chunk))
        };
        // No position yet: anchored at the start.
        assert_eq!(anchor(&wiring.on_state(&view, &[peer("kim")])), Some(0));

        // The partial loads and playback reaches 50%: the anchor lands
        // on the proportional chunk, so the sequential window (and the
        // playable check) track where we actually are.
        wiring.on_download_playable(hash(1), "/cache/files/aa".into(), &view, &[peer("kim")]);
        wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 500_000,
            },
            &view,
        );
        assert_eq!(anchor(&wiring.on_state(&view, &[peer("kim")])), Some(500));
    }

    #[test]
    fn downloading_playable_peer_is_a_valid_position_source() {
        // A DownloadingPlayable peer is playing the real file, so their
        // file-tagged position elects/validates like a Ready holder's —
        // when the whole group is downloading a fresh episode they are
        // the only leaders there are. A plain Downloading peer stays
        // ineligible.
        let mut state = playing_state();
        let baughn = UserId::new("baughn");
        state.set_file_availability(
            A,
            ts(5),
            baughn.clone(),
            hash(1),
            FileAvailability::DownloadingPlayable {
                progress_bps: 4_000,
            },
        );
        state.set_playback_position(
            A,
            ts(6),
            baughn.clone(),
            dessplay_core::types::PlaybackPosition {
                position_millis: 60_000,
                timestamp: ts(6),
                file: hash(1),
            },
        );
        let peers = [peer("kim"), peer("baughn")];
        let positions = same_file_positions(&state.view(), &peers);
        assert_eq!(
            positions.iter().map(|(u, _)| u.clone()).collect::<Vec<_>>(),
            vec![baughn.clone()]
        );

        // Downgraded to a plain (unplayable) Downloading: no longer a
        // valid source.
        state.set_file_availability(
            A,
            ts(7),
            baughn,
            hash(1),
            FileAvailability::Downloading {
                progress_bps: 4_000,
            },
        );
        assert!(same_file_positions(&state.view(), &peers).is_empty());
    }

    #[test]
    fn load_title_is_the_playlist_filename_not_the_on_disk_path() {
        // Regression: cache downloads are hash-named on disk, so the load
        // must carry the playlist filename as the display title — otherwise
        // mpv shows the ed2k hash.
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        wiring.on_state(&view, &[peer("kim")]);
        // Resolve to a hash-named cache path (not the real filename).
        let directives = wiring.on_resolved(
            hash(1),
            Resolution::Verified("/cache/dessplay/files/0123abcd".into()),
            &view,
            &[peer("kim")],
        );
        let title = player_cmds(&directives)
            .into_iter()
            .find_map(|cmd| match cmd {
                PlayerCommand::Load { title, .. } => Some(title.clone()),
                _ => None,
            });
        assert_eq!(
            title,
            Some(Some("ep1.mkv".to_string())),
            "load must title the player with the playlist filename, not the hash path"
        );
    }

    #[test]
    fn mismatch_reports_missing_and_never_loads() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        wiring.on_state(&view, &[peer("kim")]);
        let directives = wiring.on_resolved(
            hash(1),
            Resolution::HashMismatch("/media/ep1.mkv".into()),
            &view,
            &[peer("kim")],
        );
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetFileAvailability {
                availability: FileAvailability::Missing,
                ..
            })
        )));
        assert!(
            player_cmds(&directives).is_empty(),
            "mismatch must not load"
        );
    }

    #[test]
    fn derived_playing_state_is_reasserted_once_loaded() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        // Not loaded yet: no SetPlaying.
        let before = wiring.on_state(&view, &[peer("kim")]);
        assert!(
            !player_cmds(&before)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetPlaying(_)))
        );
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &[peer("kim")],
        );
        let after = wiring.on_state(&view, &[peer("kim")]);
        assert!(
            player_cmds(&after)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetPlaying(true))),
            "intent Playing + no blockers must reach the player"
        );
    }

    #[test]
    fn authority_samples_become_sync_to_but_never_our_own() {
        let mut state = playing_state();
        state.set_seek_authority(
            A,
            ts(10),
            dessplay_core::types::SeekAuthority::User(user_seek(
                UserId::new("baughn"),
                4,
                0,
                10_000,
            )),
        );
        state.set_playback_position(
            A,
            ts(11),
            UserId::new("baughn"),
            PlaybackPosition {
                position_millis: 60_000,
                timestamp: ts(11),
                file: hash(1),
            },
        );
        // The authority must be a valid same-file source to be followed:
        // someone who seeked is watching the file, hence Ready for it.
        state.set_file_availability(
            A,
            ts(12),
            UserId::new("baughn"),
            hash(1),
            FileAvailability::Ready,
        );
        let mut wiring = PlayerWiring::new(me());
        let view = state.view();
        wiring.on_state(&view, &[peer("kim"), peer("baughn")]);
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &[peer("kim"), peer("baughn")],
        );
        let directives = wiring.on_state(&view, &[peer("kim"), peer("baughn")]);
        assert!(
            player_cmds(&directives).iter().any(|cmd| matches!(
                cmd,
                PlayerCommand::SyncTo {
                    position_millis: 60_000,
                    ..
                }
            )),
            "remote authority position must be followed"
        );
        // The same sample again: deduped.
        let again = wiring.on_state(&view, &[peer("kim"), peer("baughn")]);
        assert!(
            !player_cmds(&again)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SyncTo { .. }))
        );

        // Authority moves to us: our own samples must not echo back.
        state.set_seek_authority(
            A,
            ts(20),
            dessplay_core::types::SeekAuthority::User(user_seek(me(), 20, 0, 10_000)),
        );
        state.set_playback_position(
            A,
            ts(21),
            me(),
            PlaybackPosition {
                position_millis: 70_000,
                timestamp: ts(21),
                file: hash(1),
            },
        );
        let directives = wiring.on_state(&state.view(), &[peer("kim"), peer("baughn")]);
        assert!(
            !player_cmds(&directives)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SyncTo { .. })),
            "we never sync to ourselves"
        );
    }

    /// The first resolved `Load` of now-playing, as its `resume_millis`.
    fn first_load_resume(view: &StateView) -> Option<Option<u64>> {
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(view, &[]);
        let out = wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            view,
            &[],
        );
        player_cmds(&out).into_iter().find_map(|cmd| match cmd {
            PlayerCommand::Load { resume_millis, .. } => Some(*resume_millis),
            _ => None,
        })
    }

    /// Resumption (design.md, Playback Rules: Saved position): a load of
    /// now-playing resumes at the file's group saved position. Raw
    /// position samples never override it — not even a same-file one
    /// further ahead, which is an absent user's arbitrarily stale latest.
    #[test]
    fn a_load_resumes_from_the_saved_position_not_raw_samples() {
        let mut state = playing_state();
        state.set_seek_authority(A, ts(4), dessplay_core::types::SeekAuthority::Server);
        state.set_saved_position(ActorId::SERVER, ts(5), hash(1), 1_200_000);
        state.set_playback_position(
            A,
            ts(6),
            UserId::new("zombie"),
            PlaybackPosition {
                position_millis: 3_000_000,
                timestamp: ts(6),
                file: hash(1),
            },
        );
        assert_eq!(
            first_load_resume(&state.view()),
            Some(Some(1_200_000)),
            "a load must resume at the saved position"
        );
    }

    /// No saved position (or a saved 0) starts at zero, whatever the
    /// samples say.
    #[test]
    fn a_load_without_a_saved_position_starts_at_zero() {
        let mut state = playing_state();
        state.set_playback_position(
            A,
            ts(5),
            me(),
            PlaybackPosition {
                position_millis: 3_000_000,
                timestamp: ts(5),
                file: hash(1),
            },
        );
        assert_eq!(
            first_load_resume(&state.view()),
            Some(None),
            "no saved position: load at zero"
        );
        state.set_saved_position(ActorId::SERVER, ts(6), hash(1), 0);
        assert_eq!(
            first_load_resume(&state.view()),
            Some(None),
            "a saved 0 (finished file): load at zero"
        );
    }

    #[test]
    fn server_authority_follows_furthest_ahead_same_file_peer() {
        // The Server holds seek authority (the default after an EOF-advance
        // or a manual now-playing change, until someone seeks). It has no
        // position of its own, so clients must fall back to following the
        // furthest-ahead peer that has the now-playing file *loaded* — the
        // regression: previously nothing was followed and any offset (e.g.
        // a player that started late) sat uncorrected for the whole episode.
        let mut state = playing_state();
        state.set_seek_authority(A, ts(4), dessplay_core::types::SeekAuthority::Server);

        // baughn: present, has now-playing (hash 1) loaded, far ahead.
        state.set_file_availability(
            A,
            ts(5),
            UserId::new("baughn"),
            hash(1),
            FileAvailability::Ready,
        );
        state.set_playback_position(
            A,
            ts(6),
            UserId::new("baughn"),
            PlaybackPosition {
                position_millis: 600_000,
                timestamp: ts(6),
                file: hash(1),
            },
        );

        // zombie: present and wildly "ahead", but on a *different* file
        // (Ready on hash 2, nothing for hash 1). A stale/other-file
        // position that must never be elected leader.
        state.set_file_availability(
            A,
            ts(7),
            UserId::new("zombie"),
            hash(2),
            FileAvailability::Ready,
        );
        state.set_playback_position(
            A,
            ts(8),
            UserId::new("zombie"),
            PlaybackPosition {
                position_millis: 9_000_000,
                timestamp: ts(8),
                file: hash(2),
            },
        );

        // us (kim): behind, has now-playing loaded.
        state.set_file_availability(A, ts(9), me(), hash(1), FileAvailability::Ready);
        state.set_playback_position(
            A,
            ts(10),
            me(),
            PlaybackPosition {
                position_millis: 100_000,
                timestamp: ts(10),
                file: hash(1),
            },
        );

        let peers = [peer("baughn"), peer("zombie")];
        let mut wiring = PlayerWiring::new(me());
        let view = state.view();
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &peers,
        );
        let directives = wiring.on_state(&view, &peers);

        let synced: Vec<u64> = player_cmds(&directives)
            .iter()
            .filter_map(|cmd| match cmd {
                PlayerCommand::SyncTo {
                    position_millis, ..
                } => Some(*position_millis),
                _ => None,
            })
            .collect();
        assert_eq!(
            synced,
            vec![600_000],
            "must follow the furthest-ahead peer that has the now-playing file \
             loaded, ignoring the absent/other-file/stale positions"
        );
    }

    #[test]
    fn server_authority_leader_follows_no_one() {
        // When *we* are the furthest-ahead same-file peer under Server
        // authority, we are the reference and must not chase anyone behind
        // us (no group rewind).
        let mut state = playing_state();
        state.set_seek_authority(A, ts(4), dessplay_core::types::SeekAuthority::Server);
        // A peer behind us.
        state.set_file_availability(
            A,
            ts(5),
            UserId::new("baughn"),
            hash(1),
            FileAvailability::Ready,
        );
        state.set_playback_position(
            A,
            ts(6),
            UserId::new("baughn"),
            PlaybackPosition {
                position_millis: 100_000,
                timestamp: ts(6),
                file: hash(1),
            },
        );
        // us (kim): ahead.
        state.set_file_availability(A, ts(7), me(), hash(1), FileAvailability::Ready);
        state.set_playback_position(
            A,
            ts(8),
            me(),
            PlaybackPosition {
                position_millis: 600_000,
                timestamp: ts(8),
                file: hash(1),
            },
        );

        let peers = [peer("baughn")];
        let mut wiring = PlayerWiring::new(me());
        let view = state.view();
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &peers,
        );
        let directives = wiring.on_state(&view, &peers);
        assert!(
            !player_cmds(&directives)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SyncTo { .. })),
            "the leader follows no one"
        );
    }

    #[test]
    fn user_authority_on_a_placeholder_is_not_followed() {
        // Regression (the "Kill Ao" incident): a not-watching user whose
        // player shows a placeholder still publishes a frozen position and
        // could hold seek authority. The group must NOT slave to it — a user
        // authority is followed only when it is a valid same-file source
        // (Present + advertises the now-playing file Ready). Here dagger is
        // the authority but is not Ready, so we fall through to the leader.
        let mut state = playing_state();
        state.set_seek_authority(
            A,
            ts(4),
            dessplay_core::types::SeekAuthority::User(user_seek(
                UserId::new("dagger"),
                4,
                0,
                10_000,
            )),
        );
        // dagger: the (bogus) authority — a frozen position but NOT Ready for
        // the now-playing file (he is watching a placeholder).
        state.set_playback_position(
            A,
            ts(5),
            UserId::new("dagger"),
            PlaybackPosition {
                position_millis: 5_000,
                timestamp: ts(5),
                file: hash(2),
            },
        );
        // baughn: a valid same-file leader, far ahead.
        state.set_file_availability(
            A,
            ts(6),
            UserId::new("baughn"),
            hash(1),
            FileAvailability::Ready,
        );
        state.set_playback_position(
            A,
            ts(7),
            UserId::new("baughn"),
            PlaybackPosition {
                position_millis: 600_000,
                timestamp: ts(7),
                file: hash(1),
            },
        );
        // us (kim): Ready, behind.
        state.set_file_availability(A, ts(8), me(), hash(1), FileAvailability::Ready);
        state.set_playback_position(
            A,
            ts(9),
            me(),
            PlaybackPosition {
                position_millis: 100_000,
                timestamp: ts(9),
                file: hash(1),
            },
        );

        let peers = [peer("baughn"), peer("dagger")];
        let mut wiring = PlayerWiring::new(me());
        let view = state.view();
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &peers,
        );
        let directives = wiring.on_state(&view, &peers);

        let synced: Vec<u64> = player_cmds(&directives)
            .iter()
            .filter_map(|cmd| match cmd {
                PlayerCommand::SyncTo {
                    position_millis, ..
                } => Some(*position_millis),
                _ => None,
            })
            .collect();
        assert_eq!(
            synced,
            vec![600_000],
            "must follow the valid same-file leader, never the not-watching \
             authority's frozen position (5_000)"
        );
    }

    /// Regression: when the followed position reference drops (the leader
    /// departs and we become the furthest-ahead same-file peer), the client
    /// must release any in-progress drift slew back to 1.0x. Drift correction
    /// is reactive — it only touches speed inside a SyncTo — so with no
    /// reference nothing else restores the rate, and the whole group would
    /// chase our ~2%-fast reported position.
    #[test]
    fn losing_the_position_reference_releases_the_slew() {
        let mut state = playing_state();
        // baughn: a valid same-file leader, far ahead of us.
        state.set_file_availability(
            A,
            ts(6),
            UserId::new("baughn"),
            hash(1),
            FileAvailability::Ready,
        );
        state.set_playback_position(
            A,
            ts(7),
            UserId::new("baughn"),
            PlaybackPosition {
                position_millis: 600_000,
                timestamp: ts(7),
                file: hash(1),
            },
        );
        // us (kim): Ready, behind — we would slew forward to catch up.
        state.set_file_availability(A, ts(8), me(), hash(1), FileAvailability::Ready);
        state.set_playback_position(
            A,
            ts(9),
            me(),
            PlaybackPosition {
                position_millis: 100_000,
                timestamp: ts(9),
                file: hash(1),
            },
        );

        let mut wiring = PlayerWiring::new(me());
        let view = state.view();
        let peers = [peer("kim"), peer("baughn")];
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &peers,
        );

        // Frame 1: we follow baughn (the leader) — a SyncTo, and we'd slew.
        let d1 = wiring.on_state(&view, &peers);
        assert!(
            player_cmds(&d1)
                .iter()
                .any(|c| matches!(c, PlayerCommand::SyncTo { .. })),
            "should follow the leader"
        );

        // Frame 2: baughn departs. We are now the furthest-ahead same-file
        // peer (the leader follows no one), so the reference drops and the
        // slew must be released.
        let peers = [peer("kim"), peer_p("baughn", Presence::Departed)];
        let d2 = wiring.on_state(&view, &peers);
        assert!(
            player_cmds(&d2)
                .iter()
                .any(|c| matches!(c, PlayerCommand::ReleaseSlew)),
            "losing the position reference must release the slew"
        );
    }

    #[test]
    fn position_tick_against_a_placeholder_is_not_published() {
        // A client showing a placeholder (file missing / not watching) has
        // `loaded != now_playing`. A position tick then measures the
        // placeholder, not the real video, so it must not be published as our
        // position nor mark the file watched — else a not-watching peer
        // injects a frozen position into the group's leader election (and
        // falsely records the file watched).
        let mut wiring = PlayerWiring::new(me());
        let view = timed_state(100_000).view(); // now_playing hash(1), not loaded
        let directives = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 90_000,
            },
            &view,
        );
        assert!(
            !directives
                .iter()
                .any(|d| matches!(d, Directive::Mutate(Mutation::SetPlaybackPosition { .. }))),
            "a placeholder tick must not publish our position"
        );
        assert!(
            watched_records(&directives).is_empty(),
            "a placeholder tick must not mark the file watched"
        );

        // Once we hold the real video, the same tick IS credited.
        wiring.loaded = loaded(1);
        let credited = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 90_000,
            },
            &view,
        );
        assert!(
            credited.iter().any(|d| matches!(
                d,
                Directive::Mutate(Mutation::SetPlaybackPosition {
                    position_millis: 90_000,
                    ..
                })
            )),
            "a tick for the real now-playing video must still be published"
        );
    }

    #[test]
    fn user_seek_on_a_placeholder_takes_no_authority() {
        // A seek observed while a placeholder / stale frame is loaded (the
        // user dragged a file into mpv, or scrubbed the placeholder) must NOT
        // take seek authority or publish a position for the real file — it
        // would make the whole group follow a frozen placeholder.
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view(); // now_playing hash(1), not loaded
        let directives = wiring.on_player(
            PlayerOutput::UserSeeked {
                from_millis: 0,
                to_millis: 5_000,
            },
            &view,
        );
        assert!(
            !directives
                .iter()
                .any(|d| matches!(d, Directive::Mutate(Mutation::SetUserSeek { .. }))),
            "a placeholder seek must not take authority"
        );
        assert!(
            !directives
                .iter()
                .any(|d| matches!(d, Directive::Mutate(Mutation::SetPlaybackPosition { .. }))),
            "a placeholder seek must not publish a position"
        );

        // With the real video loaded, a seek DOES take authority.
        wiring.loaded = loaded(1);
        let real = wiring.on_player(
            PlayerOutput::UserSeeked {
                from_millis: 0,
                to_millis: 5_000,
            },
            &view,
        );
        assert!(
            real.iter()
                .any(|d| matches!(d, Directive::Mutate(Mutation::SetUserSeek { .. }))),
            "a seek on the real now-playing video must take authority"
        );
    }

    #[test]
    fn dragged_in_matching_name_is_adopted() {
        // Placeholder state (we don't hold the now-playing video). The user
        // drops a file whose name matches the now-playing entry — adopt it as
        // a manual mapping, even though it lives outside the media roots.
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view(); // now_playing hash(1), filename ep1.mkv
        let directives = wiring.on_player(
            PlayerOutput::PathObserved {
                path: "/somewhere/else/ep1.mkv".into(),
            },
            &view,
        );
        let adopted = directives.iter().find_map(|d| match d {
            Directive::AdoptDraggedFile { file, path, .. } => Some((*file, path.clone())),
            _ => None,
        });
        assert_eq!(adopted, Some((hash(1), "/somewhere/else/ep1.mkv".into())));
    }

    #[test]
    fn dragged_in_wrong_name_is_ignored() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let directives = wiring.on_player(
            PlayerOutput::PathObserved {
                path: "/somewhere/random.mkv".into(),
            },
            &view,
        );
        assert!(
            !directives
                .iter()
                .any(|d| matches!(d, Directive::AdoptDraggedFile { .. })),
            "a drop whose name doesn't match now-playing must be ignored"
        );
    }

    #[test]
    fn dragged_in_ignored_when_already_holding_the_video() {
        // We already hold the real now-playing video; a stray path
        // observation (e.g. a late echo) must not trigger re-adoption.
        let mut wiring = PlayerWiring::new(me());
        wiring.loaded = loaded(1);
        let view = playing_state().view();
        let directives = wiring.on_player(
            PlayerOutput::PathObserved {
                path: "/somewhere/ep1.mkv".into(),
            },
            &view,
        );
        assert!(
            !directives
                .iter()
                .any(|d| matches!(d, Directive::AdoptDraggedFile { .. }))
        );
    }

    proptest::proptest! {
        /// Whatever the seek authority and per-peer availability/position, the
        /// position reference we slave to (when any) is ALWAYS a valid
        /// same-file source — present and advertising the now-playing file
        /// Ready. A not-watching / placeholder / absent / other-file peer must
        /// never be followed, no matter how it became (or held) seek
        /// authority. This is the single invariant behind the "group followed
        /// a not-watching user's frozen position" bug.
        #[test]
        fn position_reference_is_always_a_valid_same_file_source(
            // (ready?, position?, present?, stale-file?) for up to four
            // candidate peers. `stale-file?` tags the peer's position against
            // a *different* file (hash(2)) than now-playing (hash(1)) -- the
            // prefetch race: a peer advertises Ready for the new file while
            // its position register still holds the previous file's sample.
            specs in proptest::collection::vec(
                (
                    proptest::bool::ANY,
                    proptest::option::of(0u64..1_000_000),
                    proptest::bool::ANY,
                    proptest::bool::ANY,
                ),
                0..4,
            ),
            // 0 = Server, 1 = User(me), 2..=5 = User(candidate[k-2]),
            // 6 = Laggard(now-playing), 7..=10 = Anchor(candidate[k-7]).
            authority_sel in 0usize..11,
        ) {
            use dessplay_core::net::Presence;
            let names = ["baughn", "dagger", "nero", "zombie"];
            let mut state = playing_state(); // now_playing hash(1), intent Playing
            let mut t = 100u64;
            let mut peers = Vec::new();
            for (i, (ready, pos, present, stale)) in specs.iter().enumerate() {
                let user = UserId::new(names[i]);
                if *ready {
                    state.set_file_availability(A, ts(t), user.clone(), hash(1), FileAvailability::Ready);
                    t += 1;
                }
                if let Some(p) = pos {
                    // hash(2) = a stale sample for a *previous* file; hash(1) =
                    // the real now-playing video.
                    let pos_file = if *stale { hash(2) } else { hash(1) };
                    state.set_playback_position(
                        A,
                        ts(t),
                        user.clone(),
                        PlaybackPosition { position_millis: *p, timestamp: ts(t), file: pos_file },
                    );
                    t += 1;
                }
                let presence = if *present { Presence::Present } else { Presence::Lost };
                peers.push(peer_p(names[i], presence));
            }
            let authority = match authority_sel {
                0 => SeekAuthority::Server,
                1 => SeekAuthority::User(user_seek(me(), t, 0, 10_000)),
                6 => SeekAuthority::Laggard(hash(1)),
                k @ 7.. => SeekAuthority::Anchor {
                    user: UserId::new(names[(k - 7) % names.len()]),
                    file: hash(1),
                },
                k => SeekAuthority::User(user_seek(
                    UserId::new(names[(k - 2) % names.len()]),
                    t,
                    0,
                    10_000,
                )),
            };
            state.set_seek_authority(A, ts(t), authority);
            let view = state.view();
            let wiring = PlayerWiring::new(me());

            let eligible = same_file_positions(&view, &peers);
            // The invariant the stale-position bug violated: an eligible
            // (same-file) position is tagged for the now-playing file, never a
            // stale sample left over from a previous file. `Ready` alone does
            // not imply it -- it is set on prefetch (see `on_resolved`).
            for (u, p) in &eligible {
                proptest::prop_assert_eq!(
                    p.file, hash(1),
                    "same_file_positions included {}'s position tagged for {:?}, not now-playing {:?}",
                    u, p.file, hash(1)
                );
            }
            let reference = wiring.position_reference(&view, &peers);
            // Under Laggard, the reference is the rejoin laggard (never the
            // front) whenever there is one and it isn't us.
            if authority_sel == 6 {
                let laggard = derive::rejoin_laggard(&view, &peers);
                let expected = laggard.filter(|(u, _)| *u != me());
                proptest::prop_assert_eq!(&reference, &expected);
            }
            if let Some((u, p)) = reference {
                proptest::prop_assert!(
                    eligible.iter().any(|(eu, _)| *eu == u),
                    "position_reference returned {u}, not a valid same-file source; eligible = {:?}",
                    eligible.iter().map(|(e, _)| e.to_string()).collect::<Vec<_>>(),
                );
                proptest::prop_assert_eq!(
                    p.file, hash(1),
                    "position_reference followed {}'s stale position (file {:?})", u, p.file
                );
            }
        }
    }

    #[test]
    fn chat_backlog_is_history_but_new_messages_are_osd() {
        let mut state = playing_state();
        state.append_chat(dessplay_core::types::ChatMessage {
            timestamp: ts(5),
            sender: UserId::new("baughn"),
            text: "old".into(),
        });
        let mut wiring = PlayerWiring::new(me());
        let first = wiring.on_state(&state.view(), &[peer("kim")]);
        assert!(
            !player_cmds(&first)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::ShowOsd(_))),
            "the backlog is not news"
        );
        state.append_chat(dessplay_core::types::ChatMessage {
            timestamp: ts(6),
            sender: UserId::new("baughn"),
            text: "hello!".into(),
        });
        let second = wiring.on_state(&state.view(), &[peer("kim")]);
        let osd: Vec<_> = player_cmds(&second)
            .into_iter()
            .filter_map(|cmd| match cmd {
                PlayerCommand::ShowOsd(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(osd, vec!["baughn: hello!"]);
    }

    #[test]
    fn own_chat_messages_are_not_echoed_to_the_osd() {
        // #30: your own words don't need showing back at you.
        let mut state = playing_state();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&state.view(), &[peer("kim")]);
        state.append_chat(dessplay_core::types::ChatMessage {
            timestamp: ts(6),
            sender: me(),
            text: "my own line".into(),
        });
        state.append_chat(dessplay_core::types::ChatMessage {
            timestamp: ts(7),
            sender: UserId::new("baughn"),
            text: "a reply".into(),
        });
        let out = wiring.on_state(&state.view(), &[peer("kim")]);
        let osd: Vec<_> = player_cmds(&out)
            .into_iter()
            .filter_map(|cmd| match cmd {
                PlayerCommand::ShowOsd(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(osd, vec!["baughn: a reply"]);
    }

    #[test]
    fn osd_masks_spoilers_with_the_static_scramble() {
        // `||spoiler||` runs never reach the video overlay in the clear:
        // the OSD has no reveal affordance. The mask uses the same seed
        // as the chat pane's generation-0 scramble.
        let mut state = playing_state();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&state.view(), &[peer("kim")]);
        state.append_chat(dessplay_core::types::ChatMessage {
            timestamp: ts(6),
            sender: UserId::new("baughn"),
            text: "the ||secret|| twist".into(),
        });
        state.append_chat(dessplay_core::types::ChatMessage {
            timestamp: ts(7),
            sender: UserId::new("baughn"),
            text: dessplay_core::types::encode_action("spoils ||everything||"),
        });
        let out = wiring.on_state(&state.view(), &[peer("kim")]);
        let osd: Vec<_> = player_cmds(&out)
            .into_iter()
            .filter_map(|cmd| match cmd {
                PlayerCommand::ShowOsd(text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(osd.len(), 2);
        for line in &osd {
            assert!(!line.contains('|'), "bars leaked: {line:?}");
        }
        assert!(!osd[0].contains("secret"), "spoiler leaked: {:?}", osd[0]);
        assert_eq!(
            osd[0],
            format!(
                "baughn: {}",
                spoiler::mask_message("the ||secret|| twist", ts(6).0, "baughn")
            )
        );
        // The `/me` action is masked inside its decoded phrase.
        assert!(osd[1].starts_with("* baughn "), "got {:?}", osd[1]);
        assert!(
            !osd[1].contains("everything"),
            "spoiler leaked: {:?}",
            osd[1]
        );
    }

    #[test]
    fn blocker_overlay_tracks_blockers_and_clears() {
        // #14: the "Waiting for …" summary is set while someone blocks
        // (shown to everyone, blocker included) and cleared when the last
        // blocker goes.
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];
        let mut state = playing_state();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&state.view(), &peers);

        state.set_manual_override(A, ts(10), baughn.clone(), Some(ManualState::Paused));
        let out = wiring.on_state(&state.view(), &peers);
        assert!(
            player_cmds(&out).iter().any(|cmd| matches!(
                cmd,
                PlayerCommand::SetBlockerOverlay(Some(text))
                    if text == "Waiting for baughn (paused)"
            )),
            "expected the waiting overlay, got {out:?}"
        );

        // Unchanged blockers: no re-send.
        let repeat = wiring.on_state(&state.view(), &peers);
        assert!(
            !player_cmds(&repeat)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetBlockerOverlay(_))),
            "unchanged overlay must not be re-sent"
        );

        state.set_manual_override(A, ts(11), baughn.clone(), None);
        let cleared = wiring.on_state(&state.view(), &peers);
        assert!(
            player_cmds(&cleared)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetBlockerOverlay(None))),
            "expected the overlay to clear, got {cleared:?}"
        );
    }

    #[test]
    fn dropped_overlay_clear_is_resent_after_forget() {
        // Regression (2026-08-20 review): `blocker_overlay_sent`'s
        // "nothing sent yet" sentinel `(None, None)` was also a real key
        // — the no-blocker, nothing-loaded state. When the overlay
        // *clear*'s `try_send` failed on a full player channel,
        // `forget_blocker_overlay` re-armed with exactly the key that
        // failed to deliver, so the dedup never retried and a stale
        // "Waiting for …" line stayed on the OSD indefinitely.
        let baughn = UserId::new("baughn");
        let peers = [peer("kim"), peer("baughn")];
        let mut state = playing_state();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&state.view(), &peers);

        // The overlay goes up (nothing loaded, so the key's file half
        // is None)…
        state.set_manual_override(A, ts(10), baughn.clone(), Some(ManualState::Paused));
        wiring.on_state(&state.view(), &peers);
        // …and the blocker goes away: the clear is emitted…
        state.set_manual_override(A, ts(11), baughn, None);
        let cleared = wiring.on_state(&state.view(), &peers);
        assert!(
            player_cmds(&cleared)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetBlockerOverlay(None))),
            "expected the overlay clear: {cleared:?}"
        );
        // …but dropped on a full player channel.
        wiring.forget_blocker_overlay();
        let out = wiring.on_state(&state.view(), &peers);
        assert!(
            player_cmds(&out)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::SetBlockerOverlay(None))),
            "a dropped overlay clear must be re-sent after forget: {out:?}"
        );
    }

    #[test]
    fn action_chat_renders_as_osd_emote() {
        let mut state = playing_state();
        let mut wiring = PlayerWiring::new(me());
        // Establish the chat baseline (backlog is not news).
        wiring.on_state(&state.view(), &[peer("kim")]);
        state.append_chat(dessplay_core::types::ChatMessage {
            timestamp: ts(6),
            sender: UserId::new("baughn"),
            text: dessplay_core::types::encode_action("waves"),
        });
        let out = wiring.on_state(&state.view(), &[peer("kim")]);
        let osd: Vec<_> = player_cmds(&out)
            .into_iter()
            .filter_map(|cmd| match cmd {
                PlayerCommand::ShowOsd(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(osd, vec!["* baughn waves"]);
    }

    #[test]
    fn user_pause_writes_override_and_latch() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let directives = wiring.on_player(PlayerOutput::UserPaused, &view);
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetManualOverride {
                state: Some(ManualState::Paused),
                ..
            })
        )));
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetPlaybackIntent {
                intent: PlaybackIntent::Paused
            })
        )));
    }

    #[test]
    fn user_unpause_clears_override_and_latches_playing() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let directives = wiring.on_player(PlayerOutput::UserUnpaused, &view);
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetManualOverride { state: None, .. })
        )));
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetPlaybackIntent {
                intent: PlaybackIntent::Playing
            })
        )));
    }

    #[test]
    fn user_unpause_clears_an_away() {
        // Attempting to unpause is activity from my client, so it clears
        // an Away set on me (same SetManualOverride{None} path as a plain
        // unpause). Documents the away-clearing spec.
        let mut wiring = PlayerWiring::new(me());
        let mut state = playing_state();
        state.set_manual_override(
            A,
            ts(4),
            me(),
            Some(ManualState::Away {
                set_by: UserId::new("baughn"),
            }),
        );
        let view = state.view();
        let directives = wiring.on_player(PlayerOutput::UserUnpaused, &view);
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetManualOverride { state: None, .. })
        )));
    }

    /// Outage rejoin (design.md, Presence): we came back from the pause
    /// further along than the group. Under Server authority nobody would
    /// pull us back (and the others would chase us forward); under
    /// Laggard we follow the furthest-behind peer back, and once the
    /// unpause pins them as the Anchor we keep following them.
    #[test]
    fn an_ahead_client_follows_the_laggard_back_after_an_outage_pause() {
        let sync_target = |authority: SeekAuthority| {
            let mut state = playing_state();
            state.set_playback_intent(A, ts(4), PlaybackIntent::Paused);
            for (t, who, at) in [(10, me(), 130_000), (11, UserId::new("baughn"), 100_000)] {
                state.set_file_availability(
                    A,
                    ts(t),
                    who.clone(),
                    hash(1),
                    FileAvailability::Ready,
                );
                state.set_playback_position(
                    A,
                    ts(t),
                    who,
                    PlaybackPosition {
                        position_millis: at,
                        timestamp: ts(t),
                        file: hash(1),
                    },
                );
            }
            state.set_seek_authority(A, ts(20), authority);
            let mut wiring = PlayerWiring::new(me());
            wiring.loaded = loaded(1);
            let out = wiring.on_state(&state.view(), &[peer("kim"), peer("baughn")]);
            player_cmds(&out).into_iter().find_map(|cmd| match cmd {
                PlayerCommand::SyncTo {
                    position_millis,
                    playing,
                    ..
                } => Some((*position_millis, *playing)),
                _ => None,
            })
        };
        assert_eq!(sync_target(SeekAuthority::Server), None);
        assert_eq!(
            sync_target(SeekAuthority::Laggard(hash(1))),
            Some((100_000, false))
        );
        assert_eq!(
            sync_target(SeekAuthority::Anchor {
                user: UserId::new("baughn"),
                file: hash(1),
            }),
            Some((100_000, false))
        );
        // A Laggard for some other file is no reason to rewind.
        assert_eq!(sync_target(SeekAuthority::Laggard(hash(2))), None);
    }

    #[test]
    fn user_seek_takes_authority_and_publishes_position() {
        let mut wiring = PlayerWiring::new(me());
        wiring.loaded = loaded(1); // we hold the real now-playing video
        let view = playing_state().view();
        let directives = wiring.on_player(
            PlayerOutput::UserSeeked {
                from_millis: 10_000,
                to_millis: 90_000,
            },
            &view,
        );
        assert!(
            directives
                .iter()
                .any(|d| matches!(d, Directive::Mutate(Mutation::SetUserSeek { .. })))
        );
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetPlaybackPosition {
                position_millis: 90_000,
                ..
            })
        )));
    }

    #[test]
    fn duration_backfills_only_when_absent() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let directives = wiring.on_player(
            PlayerOutput::DurationKnown {
                file: hash(1),
                duration_millis: NonZeroU64::new(1_440_000).unwrap(),
            },
            &view,
        );
        assert!(
            directives
                .iter()
                .any(|d| matches!(d, Directive::Mutate(Mutation::SetFileDuration { .. })))
        );

        // Entry already has a duration: nothing to do.
        let mut state = CrdtState::new();
        let mut with_duration = entry(1, "ep1.mkv");
        with_duration.duration_millis = NonZeroU64::new(1_440_000);
        state.push_playlist_entry(A, ts(1), with_duration);
        let directives = wiring.on_player(
            PlayerOutput::DurationKnown {
                file: hash(1),
                duration_millis: NonZeroU64::new(999).unwrap(),
            },
            &state.view(),
        );
        assert!(directives.is_empty());
    }

    fn watched_records(directives: &[Directive]) -> Vec<Ed2kHash> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::RecordWatched { file, .. } => Some(*file),
                _ => None,
            })
            .collect()
    }

    /// A playing_state whose entry has a known duration, so the 85%
    /// threshold is computable.
    fn timed_state(duration_millis: u64) -> CrdtState {
        let mut state = CrdtState::new();
        let mut e = entry(1, "ep1.mkv");
        e.duration_millis = NonZeroU64::new(duration_millis);
        state.push_playlist_entry(A, ts(1), e);
        state.set_now_playing(
            A,
            ts(2),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_playback_intent(A, ts(3), dessplay_core::types::PlaybackIntent::Playing);
        state
    }

    #[test]
    fn crossing_85_percent_records_watched_once() {
        let mut wiring = PlayerWiring::new(me());
        wiring.loaded = loaded(1); // we hold the real now-playing video
        let view = timed_state(100_000).view();
        // Below threshold: nothing.
        let before = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 80_000,
            },
            &view,
        );
        assert!(watched_records(&before).is_empty());
        // At 85%: recorded.
        let at = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 85_000,
            },
            &view,
        );
        assert_eq!(watched_records(&at), vec![hash(1)]);
        // Later ticks: not re-recorded.
        let after = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 95_000,
            },
            &view,
        );
        assert!(watched_records(&after).is_empty());
    }

    #[test]
    fn stale_position_tick_from_old_file_is_not_credited_to_now_playing() {
        // Regression: the previous file hit EOF, the server advanced
        // now-playing to a file we don't hold (so no fresh `loadfile`
        // reset the player's estimate), and a trailing position tick from
        // the *old* file then arrived. It must not be attributed to the
        // new now-playing file -- neither marking it watched nor
        // publishing it as our position. (docs/design.md, Watch Tracking)
        let mut wiring = PlayerWiring::new(me());
        wiring.loaded = loaded(1); // we hold the real now-playing video
        // now-playing is hash(1) with a known 100s duration.
        let view = timed_state(100_000).view();
        // A trailing tick from a different (just-ended) file, well past
        // hash(1)'s 85% threshold.
        let directives = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(2),
                position_millis: 99_000,
            },
            &view,
        );
        assert!(
            watched_records(&directives).is_empty(),
            "a tick from another file must not mark now-playing watched"
        );
        assert!(
            !directives
                .iter()
                .any(|d| matches!(d, Directive::Mutate(Mutation::SetPlaybackPosition { .. }))),
            "a tick from another file must not publish our position"
        );
        // And a genuine tick for now-playing still records it: the guard
        // rejects only mismatched files, it doesn't wedge recording.
        let genuine = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 90_000,
            },
            &view,
        );
        assert_eq!(watched_records(&genuine), vec![hash(1)]);
    }

    #[test]
    fn watched_record_carries_series_metadata() {
        let mut state = timed_state(100_000);
        state.set_anidb_metadata(
            A,
            ts(4),
            hash(1),
            Some(dessplay_core::types::AniDbMetadata {
                source: dessplay_core::types::MetadataSource::AniDb,
                series_name: "Frieren".into(),
                series_id: Some(dessplay_core::types::AniDbSeriesId(42)),
                episode_number: Some("1".into()),
            }),
        );
        let mut wiring = PlayerWiring::new(me());
        wiring.loaded = loaded(1); // we hold the real now-playing video
        let directives = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 90_000,
            },
            &state.view(),
        );
        match directives.iter().find_map(|d| match d {
            Directive::RecordWatched {
                series_id,
                series_name,
                ..
            } => Some((series_id, series_name)),
            _ => None,
        }) {
            Some((series_id, series_name)) => {
                assert_eq!(*series_id, Some(dessplay_core::types::AniDbSeriesId(42)));
                assert_eq!(series_name.as_deref(), Some("Frieren"));
            }
            None => panic!("expected a RecordWatched directive"),
        }
    }

    #[test]
    fn no_duration_means_no_watched_record() {
        // Entry without a duration: the threshold is uncomputable, so
        // the 85% rule never fires (the EOF report still marks group
        // progress separately).
        let mut wiring = PlayerWiring::new(me());
        wiring.loaded = loaded(1); // we hold the real now-playing video
        let view = playing_state().view(); // entry(1) has duration None
        let directives = wiring.on_player(
            PlayerOutput::PositionTick {
                file: hash(1),
                position_millis: 9_999_999,
            },
            &view,
        );
        assert!(watched_records(&directives).is_empty());
    }

    fn series_pref_writes(
        directives: &[Directive],
    ) -> Vec<(dessplay_core::types::ListEntryId, SeriesWatchState)> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::Mutate(Mutation::SetSeriesPreference { entry, pref, .. }) => {
                    Some((*entry, *pref))
                }
                _ => None,
            })
            .collect()
    }

    fn has_placeholder(directives: &[Directive]) -> bool {
        directives
            .iter()
            .any(|d| matches!(d, Directive::RenderPlaceholder { .. }))
    }

    fn with_metadata(state: &mut CrdtState, file: Ed2kHash, series_id: Option<u32>) {
        state.set_anidb_metadata(
            A,
            ts(50),
            file,
            Some(dessplay_core::types::AniDbMetadata {
                source: dessplay_core::types::MetadataSource::AniDb,
                series_name: "Some Show".into(),
                series_id: series_id.map(dessplay_core::types::AniDbSeriesId),
                episode_number: Some("1".into()),
            }),
        );
    }

    #[test]
    fn placeholder_lists_who_is_and_isnt_watching() {
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let entry = link_series(&mut state, ts(1), 7);
        // ben paused, cat away, dan not-watching the now-playing series;
        // ann keeps the Maybe default (actively watching).
        state.set_manual_override(A, ts(10), UserId::new("ben"), Some(ManualState::Paused));
        state.set_manual_override(
            A,
            ts(11),
            UserId::new("cat"),
            Some(ManualState::Away {
                set_by: UserId::new("kim"),
            }),
        );
        state.set_series_preference(
            A,
            ts(12),
            UserId::new("dan"),
            entry,
            SeriesWatchState::NotWatching,
            None,
        );
        let view = state.view();

        // A seeder is never listed (excluded like everywhere else).
        let peers = [
            peer("ann"),
            peer("ben"),
            peer("cat"),
            peer("dan"),
            seeder("nas"),
        ];
        let lines = placeholder_lines(&view, &peers, hash(1));

        assert_eq!(lines[0], "ep1.mkv");
        assert_eq!(lines[1], "You don't have this file");
        assert_eq!(lines[2], "");
        // Only the actively-watching peer (Maybe) is "watching"; paused /
        // away / not-watching peers go under "Not watching".
        assert_eq!(lines[3], "Watching: ann");
        assert_eq!(lines[4], "Not watching: ben, cat, dan");
    }

    #[test]
    fn missing_now_playing_with_metadata_triggers_a_known_series_check() {
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_state(&view, &[peer("kim")]);
        // The file resolves Missing (not found).
        let on_missing = wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        assert!(on_missing.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetFileAvailability {
                availability: FileAvailability::Missing,
                ..
            })
        )));
        // The next snapshot asks whether the series is known (once).
        let next = wiring.on_state(&view, &[peer("kim")]);
        let checks: Vec<_> = next
            .iter()
            .filter(|d| matches!(d, Directive::CheckSeriesKnown { .. }))
            .collect();
        assert_eq!(checks.len(), 1);
        // Not re-asked on the following snapshot.
        let again = wiring.on_state(&view, &[peer("kim")]);
        assert!(
            !again
                .iter()
                .any(|d| matches!(d, Directive::CheckSeriesKnown { .. }))
        );
    }

    #[test]
    fn unknown_series_with_id_marks_not_watching_and_shows_placeholder() {
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.on_series_known(
            hash(1),
            Some(dessplay_core::types::AniDbSeriesId(7)),
            false, // unknown
            &view,
            &[peer("kim")],
        );
        // No List entry claims the file yet, so it auto-creates one
        // (design.md, Series Identity) -- the synthesized id is random, so
        // check the write's shape and that PutListEntry used the same id,
        // rather than asserting an exact id.
        let writes = series_pref_writes(&directives);
        assert_eq!(writes.len(), 1);
        let (entry_id, pref) = writes[0];
        assert_eq!(pref, SeriesWatchState::NotWatching);
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::PutListEntry { id, entry })
                if *id == entry_id && entry.anidb_series_id == Some(dessplay_core::types::AniDbSeriesId(7))
        )));
        assert!(has_placeholder(&directives));
    }

    #[test]
    fn known_series_keeps_blocking_no_placeholder() {
        let view = playing_state().view();
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.on_series_known(
            hash(1),
            Some(dessplay_core::types::AniDbSeriesId(7)),
            true, // known: you should have it
            &view,
            &[peer("kim")],
        );
        assert!(directives.is_empty());
    }

    #[test]
    fn unknown_series_without_id_blocks_with_no_auto_not_watching() {
        // Option B: a no-series-id missing file stays blocking; the
        // manual not-watching action is the escape hatch.
        let view = playing_state().view();
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.on_series_known(hash(1), None, false, &view, &[peer("kim")]);
        assert!(directives.is_empty());
    }

    #[test]
    fn a_manual_watch_choice_is_never_overridden_by_the_missing_branch() {
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let entry = link_series(&mut state, ts(1), 7);
        state.set_series_preference(A, ts(60), me(), entry, SeriesWatchState::Watching, None);
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.on_series_known(
            hash(1),
            Some(dessplay_core::types::AniDbSeriesId(7)),
            false,
            &view,
            &[peer("kim")],
        );
        // They chose to watch: no auto-NotWatching, and no placeholder
        // (they block legitimately on the missing file).
        assert!(directives.is_empty());
    }

    #[test]
    fn downloadable_missing_file_is_not_auto_not_watching() {
        // Bug 1b: a missing/unknown-series file that a present peer (the
        // seeder) advertises Ready is obtainable — it should download,
        // not flip us to a sticky NotWatching. We still show a
        // placeholder while it arrives.
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        state.set_file_availability(
            A,
            ts(40),
            UserId::new("nas"),
            hash(1),
            FileAvailability::Ready,
        );
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.on_series_known(
            hash(1),
            Some(dessplay_core::types::AniDbSeriesId(7)),
            false, // unknown
            &view,
            &[peer("kim"), peer("nas")],
        );
        assert!(
            series_pref_writes(&directives).is_empty(),
            "a downloadable file must not be auto-NotWatching: {directives:?}"
        );
        assert!(has_placeholder(&directives));
    }

    /// Every want-set order in `directives`.
    fn priority_orders(directives: &[Directive]) -> Vec<Vec<Ed2kHash>> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::SetDownloads { wanted, .. } => {
                    Some(wanted.iter().map(|w| w.file).collect())
                }
                _ => None,
            })
            .collect()
    }

    /// The want-set is every unwatched entry plus now-playing itself
    /// (design.md, Pre-fetching): an unwatched entry *behind* the cursor
    /// downloads too (it's unseen), a watched entry ahead does not (its
    /// rewatch fetch starts when it becomes now-playing), and a watched
    /// now-playing still downloads (a rewatch is a watch). The
    /// want-set's order is the anchored ranking.
    #[test]
    fn want_set_is_all_unwatched_plus_now_playing_in_anchored_order() {
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "behind-unseen.mkv"));
        state.push_playlist_entry(A, ts(2), entry(2, "behind-watched.mkv"));
        state.push_playlist_entry(A, ts(3), entry(3, "now-rewatch.mkv"));
        state.push_playlist_entry(A, ts(4), entry(4, "ahead.mkv"));
        state.push_playlist_entry(A, ts(5), entry(5, "ahead-watched.mkv"));
        state.set_now_playing(
            A,
            ts(6),
            Some(dessplay_core::types::NowPlaying::file(hash(3))),
        );
        state.set_playback_intent(A, ts(7), PlaybackIntent::Playing);
        for h in [hash(2), hash(3), hash(5)] {
            state.set_watched(A, ts(8), h, true);
        }
        // A present peer advertises everything Ready (it holds them all).
        for i in 1..=5 {
            state.set_file_availability(
                A,
                ts(9),
                UserId::new("nas"),
                hash(i),
                FileAvailability::Ready,
            );
        }
        let view = state.view();
        let peers = [peer("kim"), peer("nas")];

        let mut wiring = PlayerWiring::new(me());
        let first = wiring.on_state(&view, &peers);
        // Resolution: the whole want-set resolves — including the
        // unwatched entry behind the cursor and the watched now-playing —
        // while watched non-now-playing history does not.
        let resolves = resolve_files(&first);
        for h in [hash(1), hash(3), hash(4)] {
            assert!(
                resolves.contains(&h),
                "wanted entry must resolve: {resolves:?}"
            );
        }
        for h in [hash(2), hash(5)] {
            assert!(
                !resolves.contains(&h),
                "watched history must not resolve: {resolves:?}"
            );
        }
        // The fill order is the anchored ranking of the want-set:
        // now-playing, then ahead, then behind.
        assert_eq!(
            priority_orders(&first),
            vec![vec![hash(3), hash(4), hash(1)]]
        );

        // Each looked-up entry comes back Missing (we hold nothing).
        for h in &resolves {
            wiring.on_resolved(*h, Resolution::NotFound, &view, &peers);
        }
        let second = wiring.on_state(&view, &peers);
        let downloads = start_download_files(&second);
        for h in [hash(1), hash(3), hash(4)] {
            assert!(
                downloads.contains(&h),
                "want-set must download: {downloads:?}"
            );
        }
        for h in [hash(2), hash(5)] {
            assert!(
                !downloads.contains(&h),
                "watched history must not download: {downloads:?}"
            );
        }
        assert_eq!(
            priority_orders(&second),
            vec![vec![hash(3), hash(4), hash(1)]],
            "the want-set is declarative: re-sent whole on every plan"
        );

        // Now-playing advances: the ranking re-anchors and goes out once.
        // Entry 3 leaves the want-set (watched, no longer now-playing).
        state.set_now_playing(
            A,
            ts(10),
            Some(dessplay_core::types::NowPlaying::file(hash(4))),
        );
        let view = state.view();
        let third = wiring.on_state(&view, &peers);
        assert_eq!(priority_orders(&third), vec![vec![hash(4), hash(1)]]);
    }

    #[test]
    fn windowed_missing_file_without_a_source_still_emits() {
        // A windowed missing file is emitted even when no present peer
        // advertises it — the peer path inside the file actor treats an
        // empty source set as the ordinary awaiting-source state.
        // Sources fill in the moment a peer appears.
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "now.mkv")); // now-playing
        state.push_playlist_entry(A, ts(2), entry(2, "ahead.mkv")); // in window
        state.set_now_playing(
            A,
            ts(3),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_playback_intent(A, ts(4), PlaybackIntent::Playing);
        let view = state.view();
        let peers = [peer("kim")]; // only us; nobody advertises the files

        let mut wiring = PlayerWiring::new(me());
        // Both windowed entries come back Missing (we hold neither).
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        wiring.on_resolved(hash(2), Resolution::NotFound, &view, &peers);

        // No source: emitted anyway, with an empty source set.
        let directives = wiring.on_state(&view, &peers);
        let downloads = start_download_files(&directives);
        assert!(
            downloads.contains(&hash(1)) && downloads.contains(&hash(2)),
            "windowed missing files must emit even without a source: {downloads:?}"
        );
        for (_, fetch) in fetches(&directives) {
            assert!(fetch.sources.is_empty(), "no present peer advertises these");
        }

        // A peer now advertises the ahead entry Ready: its emission
        // carries the source.
        state.set_file_availability(
            A,
            ts(5),
            UserId::new("nas"),
            hash(2),
            FileAvailability::Ready,
        );
        let view = state.view();
        let peers = [peer("kim"), peer("nas")];
        let sources_for_2 = fetches(&wiring.on_state(&view, &peers))
            .into_iter()
            .find_map(|(file, f)| (file == hash(2)).then_some(f.sources))
            .expect("the windowed file must still emit");
        assert_eq!(
            sources_for_2,
            vec![crate::download::DownloadSource::ready(
                dessplay_core::net::PeerId::new("nas")
            )]
        );
    }

    #[test]
    fn download_sources_tiers_seeders_and_excludes_oracle_and_downloading_interactive() {
        use crate::download::DownloadSource;
        use dessplay_core::net::{PeerId, Presence, Role};

        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "deca.mkv"));
        state.set_now_playing(
            A,
            ts(2),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        // tsugumi: Seeder actively Downloading -> preferred_partial
        state.set_file_availability(
            A,
            ts(3),
            UserId::new("tsugumi"),
            hash(1),
            FileAvailability::Downloading { progress_bps: 0 },
        );
        // tsugumi2: Seeder DownloadingPlayable -> preferred_partial
        state.set_file_availability(
            A,
            ts(4),
            UserId::new("tsugumi2"),
            hash(1),
            FileAvailability::DownloadingPlayable { progress_bps: 2500 },
        );
        // backup: Seeder Ready -> preferred_ready
        state.set_file_availability(
            A,
            ts(5),
            UserId::new("backup"),
            hash(1),
            FileAvailability::Ready,
        );
        // dagger: Interactive Ready -> ready (fallback)
        state.set_file_availability(
            A,
            ts(6),
            UserId::new("dagger"),
            hash(1),
            FileAvailability::Ready,
        );
        // nero: Interactive Downloading -> NOT a source (no interactive P2P)
        state.set_file_availability(
            A,
            ts(7),
            UserId::new("nero"),
            hash(1),
            FileAvailability::Downloading { progress_bps: 1500 },
        );
        // offline_seed: Seeder Ready but Lost -> NOT a source
        state.set_file_availability(
            A,
            ts(8),
            UserId::new("offline_seed"),
            hash(1),
            FileAvailability::Ready,
        );
        // oracle: Role::Seeder with NO FileAvailability -> excluded

        let mk = |name: &str, role: Role, presence: Presence| PeerInfo {
            username: UserId::new(name),
            role,
            presence,
            addresses: vec![],
            connected_since: 0,
            grace_until: None,
        };
        let peers = [
            mk("kim", Role::Interactive, Presence::Present),
            mk("tsugumi", Role::Seeder, Presence::Present),
            mk("tsugumi2", Role::Seeder, Presence::Present),
            mk("backup", Role::Seeder, Presence::Present),
            mk("oracle", Role::Seeder, Presence::Present),
            mk("dagger", Role::Interactive, Presence::Present),
            mk("nero", Role::Interactive, Presence::Present),
            mk("offline_seed", Role::Seeder, Presence::Lost),
        ];
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        let sources = fetches(&wiring.on_state(&view, &peers))
            .into_iter()
            .find_map(|(file, f)| (file == hash(1)).then_some(f.sources))
            .expect("now-playing download must emit");
        assert_eq!(
            sources,
            vec![
                DownloadSource::preferred_partial(PeerId::new("tsugumi")),
                DownloadSource::preferred_partial(PeerId::new("tsugumi2")),
                DownloadSource::preferred_ready(PeerId::new("backup")),
                DownloadSource::ready(PeerId::new("dagger")),
            ]
        );
    }

    #[test]
    fn not_watching_series_is_not_prefetched() {
        // A windowed missing file whose series we've marked NotWatching is
        // not auto-downloaded even with a present source; flipping the
        // series to Watching makes the window download (design.md,
        // Pre-fetching).
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "now.mkv")); // now-playing
        state.push_playlist_entry(A, ts(2), entry(2, "ahead.mkv")); // in window
        state.set_now_playing(
            A,
            ts(3),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_playback_intent(A, ts(4), PlaybackIntent::Playing);
        // Both belong to series 7, and a present peer holds both.
        with_metadata(&mut state, hash(1), Some(7));
        with_metadata(&mut state, hash(2), Some(7));
        for h in [hash(1), hash(2)] {
            state.set_file_availability(A, ts(5), UserId::new("nas"), h, FileAvailability::Ready);
        }
        let entry = link_series(&mut state, ts(1), 7);
        state.set_series_preference(A, ts(6), me(), entry, SeriesWatchState::NotWatching, None);
        let view = state.view();
        let peers = [peer("kim"), peer("nas")];

        let mut wiring = PlayerWiring::new(me());
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        wiring.on_resolved(hash(2), Resolution::NotFound, &view, &peers);
        let downloads = start_download_files(&wiring.on_state(&view, &peers));
        assert!(
            downloads.is_empty(),
            "a NotWatching series must not prefetch: {downloads:?}"
        );

        // Commit to the series: now the whole window downloads.
        state.set_series_preference(A, ts(7), me(), entry, SeriesWatchState::Watching, None);
        let view = state.view();
        let downloads = start_download_files(&wiring.on_state(&view, &peers));
        assert!(
            downloads.contains(&hash(1)) && downloads.contains(&hash(2)),
            "a Watching series must prefetch the window: {downloads:?}"
        );
    }

    #[test]
    fn auto_download_off_suppresses_prefetch() {
        // With the `auto_download` setting off the client never fetches
        // file contents — neither the prefetch-ahead nor the now-playing
        // file — even with a present Ready source. Turning it back on
        // resumes the whole window (design.md, Pre-fetching).
        let mut state = CrdtState::new();
        state.push_playlist_entry(A, ts(1), entry(1, "now.mkv")); // now-playing
        state.push_playlist_entry(A, ts(2), entry(2, "ahead.mkv")); // in window
        state.set_now_playing(
            A,
            ts(3),
            Some(dessplay_core::types::NowPlaying::file(hash(1))),
        );
        state.set_playback_intent(A, ts(4), PlaybackIntent::Playing);
        // A present peer holds both windowed entries.
        for h in [hash(1), hash(2)] {
            state.set_file_availability(A, ts(5), UserId::new("nas"), h, FileAvailability::Ready);
        }
        let view = state.view();
        let peers = [peer("kim"), peer("nas")];

        let mut wiring = PlayerWiring::new(me());
        wiring.auto_download = false;
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        wiring.on_resolved(hash(2), Resolution::NotFound, &view, &peers);
        let downloads = start_download_files(&wiring.on_state(&view, &peers));
        assert!(
            downloads.is_empty(),
            "auto_download off must not fetch the now-playing file or prefetch: {downloads:?}"
        );

        // Re-enable: the window downloads as usual.
        wiring.auto_download = true;
        let downloads = start_download_files(&wiring.on_state(&view, &peers));
        assert!(
            downloads.contains(&hash(1)) && downloads.contains(&hash(2)),
            "auto_download on must prefetch the window: {downloads:?}"
        );

        // Off again, mid-transfer: the plan must *say* so — an empty
        // want-set, which cancels the downloads now in flight. Saying
        // nothing left them running (the 2026-10-14 class).
        wiring.auto_download = false;
        assert_eq!(
            priority_orders(&wiring.on_state(&view, &peers)),
            vec![Vec::<Ed2kHash>::new()],
            "switching auto_download off must emit an empty want-set"
        );
    }

    #[test]
    fn auto_download_off_flips_unknown_series_to_not_watching() {
        // An obtainable unknown-series missing now-playing file is normally
        // *suppressed* (it will download instead of writing a sticky
        // NotWatching). With auto_download off it will never download, so
        // it must flip to NotWatching immediately rather than wait on a
        // download that never arrives.
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        state.set_file_availability(
            A,
            ts(40),
            UserId::new("nas"),
            hash(1),
            FileAvailability::Ready,
        );
        let view = state.view();
        let peers = [peer("kim"), peer("nas")];

        // Default (auto_download on): obtainable, so suppressed.
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.on_series_known(
            hash(1),
            Some(dessplay_core::types::AniDbSeriesId(7)),
            false, // unknown
            &view,
            &peers,
        );
        assert!(
            series_pref_writes(&directives).is_empty(),
            "auto_download on: a downloadable file must not auto-NotWatching: {directives:?}"
        );
        assert!(has_placeholder(&directives));

        // auto_download off: treated as unobtainable, flips to NotWatching.
        let mut wiring = PlayerWiring::new(me());
        wiring.auto_download = false;
        let directives = wiring.on_series_known(
            hash(1),
            Some(dessplay_core::types::AniDbSeriesId(7)),
            false, // unknown
            &view,
            &peers,
        );
        let writes = series_pref_writes(&directives);
        assert_eq!(writes.len(), 1);
        assert_eq!(
            writes[0].1,
            SeriesWatchState::NotWatching,
            "auto_download off: an unobtainable unknown-series file must flip to NotWatching"
        );
        assert!(has_placeholder(&directives));
    }

    fn offer_files(directives: &[Directive]) -> Vec<Ed2kHash> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::OfferLocalCopies { file, .. } => Some(*file),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn copy_offer_fires_once_per_missing_now_playing_with_auto_download_off() {
        // Proposal 2026-08-31-local-copy-offer: derived from state, so
        // any arrival channel (here: a NotFound resolution while
        // now-playing) raises it — once per file per session.
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let view = state.view();
        let peers = [peer("kim")];
        let mut wiring = PlayerWiring::new(me());
        wiring.auto_download = false;
        // Unresolved yet: no offer (the file may turn out to be local).
        assert!(offer_files(&wiring.on_state(&view, &peers)).is_empty());
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        assert_eq!(offer_files(&wiring.on_state(&view, &peers)), vec![hash(1)]);
        assert!(
            offer_files(&wiring.on_state(&view, &peers)).is_empty(),
            "once per file per session"
        );
    }

    #[test]
    fn copy_offer_fires_on_hash_mismatch_too() {
        // A name-matched file with the wrong hash IS the motivating case
        // (two valid encodes under one filename) — it must offer exactly
        // like NotFound.
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let view = state.view();
        let peers = [peer("kim")];
        let mut wiring = PlayerWiring::new(me());
        wiring.auto_download = false;
        wiring.on_resolved(
            hash(1),
            Resolution::HashMismatch("/media/ep1.mkv".into()),
            &view,
            &peers,
        );
        assert_eq!(offer_files(&wiring.on_state(&view, &peers)), vec![hash(1)]);
    }

    #[test]
    fn copy_offer_needs_auto_download_off_and_metadata() {
        let peers = [peer("kim")];
        // auto_download on: the download resolves it; never offer.
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        assert!(offer_files(&wiring.on_state(&view, &peers)).is_empty());

        // No metadata yet: wait for it (the same gate as the
        // known-series check); it fires once the register fills.
        let state = playing_state();
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        wiring.auto_download = false;
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        assert!(offer_files(&wiring.on_state(&view, &peers)).is_empty());
    }

    #[test]
    fn copy_offer_skips_a_not_watching_series() {
        // A NotWatching user isn't blocking and doesn't want a dialog.
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let entry = link_series(&mut state, ts(4), 7);
        state.set_series_preference(A, ts(5), me(), entry, SeriesWatchState::NotWatching, None);
        let view = state.view();
        let peers = [peer("kim")];
        let mut wiring = PlayerWiring::new(me());
        wiring.auto_download = false;
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        assert!(offer_files(&wiring.on_state(&view, &peers)).is_empty());
    }

    #[test]
    fn pending_copy_offer_defers_auto_not_watching_until_dismissal() {
        // While the offer modal is open, the unknown-series
        // auto-NotWatching decision must wait — the user must not be
        // marked NotWatching under a dialog asking whether they want to
        // watch their own copy. Dismissal replays it.
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let view = state.view();
        let peers = [peer("kim")];
        let mut wiring = PlayerWiring::new(me());
        wiring.auto_download = false;
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        assert_eq!(offer_files(&wiring.on_state(&view, &peers)), vec![hash(1)]);
        wiring.note_copy_offer_shown(hash(1));

        let directives = wiring.on_series_known(
            hash(1),
            Some(dessplay_core::types::AniDbSeriesId(7)),
            false, // unknown
            &view,
            &peers,
        );
        assert!(
            directives.is_empty(),
            "the known-series answer must defer behind the open offer: {directives:?}"
        );

        let directives = wiring.on_copy_offer_closed(hash(1), &view, &peers);
        let writes = series_pref_writes(&directives);
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].1, SeriesWatchState::NotWatching);
        assert!(has_placeholder(&directives));
    }

    #[test]
    fn verified_copy_drops_the_deferred_decision_and_rearms_the_offer() {
        // Choosing a candidate maps it; the mapping resolves Verified,
        // which settles the offer: no NotWatching write on close, and
        // the once-per-file latch re-arms (a copy that later vanishes is
        // a fresh incident, not a dismissal re-raise).
        let mut state = playing_state();
        with_metadata(&mut state, hash(1), Some(7));
        let view = state.view();
        let peers = [peer("kim")];
        let mut wiring = PlayerWiring::new(me());
        wiring.auto_download = false;
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        assert_eq!(offer_files(&wiring.on_state(&view, &peers)), vec![hash(1)]);
        wiring.note_copy_offer_shown(hash(1));
        wiring.on_series_known(
            hash(1),
            Some(dessplay_core::types::AniDbSeriesId(7)),
            false,
            &view,
            &peers,
        );

        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/other-encode.mkv".into()),
            &view,
            &peers,
        );
        let directives = wiring.on_copy_offer_closed(hash(1), &view, &peers);
        assert!(
            series_pref_writes(&directives).is_empty(),
            "a verified copy must drop the deferred NotWatching: {directives:?}"
        );

        // The copy vanishes later (a re-requested resolve answers
        // NotFound): a fresh offer is allowed.
        wiring.pending_resolve.insert(hash(1), 0);
        wiring.on_resolved(hash(1), Resolution::NotFound, &view, &peers);
        assert_eq!(offer_files(&wiring.on_state(&view, &peers)), vec![hash(1)]);
    }

    #[test]
    fn unpause_does_not_resume_a_stale_file_after_now_playing_changes() {
        // Bug 2: once now-playing switches to a file we don't hold, the
        // previously-loaded real video must be held paused — not resumed
        // when the group unpauses.
        let mut state = playing_state();
        state.push_playlist_entry(A, ts(4), entry(2, "ep2.mkv"));
        let view = state.view();
        let mut wiring = PlayerWiring::new(me());
        // ep1 resolves and loads as the real video.
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &[peer("kim")],
        );
        // Now-playing switches to ep2, which we don't have.
        state.set_now_playing(
            A,
            ts(5),
            Some(dessplay_core::types::NowPlaying::file(hash(2))),
        );
        let view = state.view();
        let directives = wiring.on_state(&view, &[peer("kim")]);
        let cmds = player_cmds(&directives);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, PlayerCommand::SetPlaying(false))),
            "the stale ep1 must be held paused: {cmds:?}"
        );
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, PlayerCommand::SetPlaying(true))),
            "must not resume stale ep1 while ep2 is now-playing: {cmds:?}"
        );
    }

    /// A frame of the now-playing file may be asked of the player only
    /// when this client holds it `Ready` *and* told the player to load
    /// its real video: not while the placeholder (which reuses the hash)
    /// or the episode before is up, though the file is `Ready` (phase 5c
    /// D7 review: a prefetched next episode is `Ready` before it loads,
    /// and a finished download is `Ready` while the placeholder shows).
    #[test]
    fn a_screenshot_is_asked_only_of_the_real_now_playing_video() {
        let mut wiring = PlayerWiring::new(me());
        let mut state = playing_state();
        assert!(
            !wiring.may_screenshot(&state.view(), hash(1)),
            "not reported held"
        );
        state.set_file_availability(A, ts(4), me(), hash(1), FileAvailability::Ready);
        let view = state.view();
        assert!(
            !wiring.may_screenshot(&view, hash(1)),
            "Ready, but only the placeholder (or nothing) loaded"
        );
        wiring.loaded = loaded(2);
        assert!(
            !wiring.may_screenshot(&view, hash(1)),
            "Ready, but the episode before loaded"
        );
        wiring.loaded = loaded(1);
        assert!(wiring.may_screenshot(&view, hash(1)), "the real video");
        assert!(!wiring.may_screenshot(&view, hash(2)), "another file");
        state.set_file_availability(
            A,
            ts(5),
            me(),
            hash(1),
            FileAvailability::Downloading { progress_bps: 5000 },
        );
        assert!(
            !wiring.may_screenshot(&state.view(), hash(1)),
            "a partial is not held"
        );
    }

    #[test]
    fn eof_from_a_placeholder_is_not_reported_to_the_server() {
        // Regression: a downloading / not-watching client holds the
        // placeholder PNG (`FileOutput::PlaceholderReady` reuses the
        // now-playing hash but deliberately leaves `loaded` untouched, so
        // `loaded != now_playing`). If a manual unpause lets that ~1s image
        // play out, the player echoes `Eof { file: now_playing }`. Reporting
        // it would let the server advance now-playing, set the watched flag,
        // advance The List, and pause the whole group for an episode nobody
        // watched. The EOF report must be gated on holding the real
        // now-playing video, exactly like the `UserSeeked` / `PositionTick`
        // arms. See `holds_now_playing` / `speaks_for_now_playing`.
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view(); // now-playing = hash(1)
        // `loaded` is None — we only ever held a placeholder for hash(1).
        let directives = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert!(
            !directives
                .iter()
                .any(|d| matches!(d, Directive::ReportEof(_))),
            "a placeholder/stale EOF must not advance the group: {directives:?}"
        );
    }

    #[test]
    fn eof_and_fatal_crash_map_to_their_directives() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        // Hold the real verified now-playing video, so the EOF speaks for the
        // group (`loaded == now_playing`); a placeholder EOF would be gated
        // out — see `eof_from_a_placeholder_is_not_reported_to_the_server`.
        wiring.on_resolved(
            hash(1),
            Resolution::Verified("/media/ep1.mkv".into()),
            &view,
            &[peer("baughn")],
        );
        let directives = wiring.on_player(PlayerOutput::Eof { file: hash(1) }, &view);
        assert!(
            directives
                .iter()
                .any(|d| matches!(d, Directive::ReportEof(h) if *h == hash(1)))
        );
        let directives = wiring.on_player(PlayerOutput::FatalCrash, &view);
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetPlaybackIntent {
                intent: PlaybackIntent::Paused
            })
        )));
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::Chat { text }) if text == "my player crashed — pausing"
        )));
    }

    #[test]
    fn give_up_pauses_and_posts_chat() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let directives = wiring.on_player(PlayerOutput::GaveUp, &view);
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetPlaybackIntent {
                intent: PlaybackIntent::Paused
            })
        )));
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::Chat { text })
                if text == "my player keeps crashing — giving up until someone picks another file"
        )));
    }

    #[test]
    fn note_local_file_skips_the_matcher_and_reports_ready() {
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.note_local_file(hash(1), "/media/ep1.mkv".into(), false);
        assert!(directives.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetFileAvailability {
                availability: FileAvailability::Ready,
                ..
            })
        )));
        // The entry arriving later in the view must not re-resolve.
        let view = playing_state().view();
        let on_state = wiring.on_state(&view, &[peer("kim")]);
        assert!(
            !on_state
                .iter()
                .any(|d| matches!(d, Directive::Resolve { .. })),
            "locally-added files are already verified"
        );
        // And now-playing loads straight away.
        assert!(
            player_cmds(&on_state)
                .iter()
                .any(|cmd| matches!(cmd, PlayerCommand::Load { .. }))
        );
    }

    /// Regression (Phase 31): a `NotFound` resolve that was already in
    /// flight when the user hash-added the file themselves must not land
    /// late and clobber the verified entry — before the fix it overwrote
    /// `Resolution::Verified`, retracted our Ready advert group-wide, and
    /// started a pointless download of a file sitting on disk.
    #[test]
    fn stale_not_found_resolve_does_not_clobber_a_noted_local_file() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        // The snapshot arms a resolve for the entry (it is now in flight).
        let first = wiring.on_state(&view, &[peer("kim")]);
        assert!(resolve_files(&first).contains(&hash(1)));
        // Before the walk answers, the user hash-adds the file themselves.
        wiring.note_local_file(hash(1), "/anywhere/ep1.mkv".into(), false);
        // The stale walk answer lands late: it must not retract Ready.
        let stale = wiring.on_resolved(hash(1), Resolution::NotFound, &view, &[peer("kim")]);
        assert!(
            !stale.iter().any(|d| matches!(
                d,
                Directive::Mutate(Mutation::SetFileAvailability {
                    availability: FileAvailability::Missing,
                    ..
                })
            )),
            "stale NotFound clobbered the verified local file: {stale:?}"
        );
        // And no download of a file we hold starts on the next snapshot.
        let next = wiring.on_state(&view, &[peer("kim")]);
        assert!(
            start_download_files(&next).is_empty(),
            "started downloading a file we hold: {next:?}"
        );
    }

    fn lookup_requests(directives: &[Directive]) -> Vec<Ed2kHash> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::Mutate(Mutation::RequestLookup { info }) => Some(info.hash),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn entries_without_metadata_get_one_lookup_request() {
        let mut wiring = PlayerWiring::new(me());
        let view = playing_state().view();
        let first = wiring.on_state(&view, &[peer("kim")]);
        assert_eq!(lookup_requests(&first), vec![hash(1)]);
        // Not re-requested on the next snapshot.
        let second = wiring.on_state(&view, &[peer("kim")]);
        assert!(lookup_requests(&second).is_empty());
    }

    #[test]
    fn entries_with_metadata_are_not_looked_up() {
        let mut state = playing_state();
        state.set_anidb_metadata(
            A,
            ts(4),
            hash(1),
            Some(dessplay_core::types::AniDbMetadata {
                source: dessplay_core::types::MetadataSource::AniDb,
                series_name: "Frieren".into(),
                series_id: Some(dessplay_core::types::AniDbSeriesId(1)),
                episode_number: Some("1".into()),
            }),
        );
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.on_state(&state.view(), &[peer("kim")]);
        assert!(lookup_requests(&directives).is_empty());
    }

    fn list_entry(series: Option<u32>, watchers: &[&str]) -> dessplay_core::types::SeriesListEntry {
        dessplay_core::types::SeriesListEntry {
            name: "Some Show".into(),
            nero_name: None,
            genre: None,
            notes: vec![],
            recommender: None,
            status: dessplay_core::types::ListStatus::Active,
            status_note: None,
            source: None,
            watchers: watchers.iter().map(|w| UserId::new(*w)).collect(),
            anidb_series_id: series.map(dessplay_core::types::AniDbSeriesId),
            local_aliases: Default::default(),
            manual_files: Default::default(),
            anidb_unavailable: false,
        }
    }

    fn preference_writes(
        directives: &[Directive],
    ) -> Vec<(dessplay_core::types::ListEntryId, SeriesWatchState)> {
        directives
            .iter()
            .filter_map(|d| match d {
                Directive::Mutate(Mutation::SetSeriesPreference { entry, pref, .. }) => {
                    Some((*entry, *pref))
                }
                _ => None,
            })
            .collect()
    }

    /// Link a List entry (no watchers) to `series`, matching
    /// `with_metadata`'s "Some Show" name, so preferences and narration
    /// resolve through it (design.md, Series Identity).
    fn link_series(
        state: &mut CrdtState,
        ts: SharedTimestamp,
        series: u32,
    ) -> dessplay_core::types::ListEntryId {
        let id = dessplay_core::types::ListEntryId(series as u128);
        state.put_list_entry(A, ts, id, list_entry(Some(series), &[]));
        id
    }

    #[test]
    fn non_watchers_of_a_linked_entry_become_not_watching_once() {
        use dessplay_core::types::ListEntryId;
        let mut state = CrdtState::new();
        // kim is not in the watchers set.
        state.put_list_entry(
            A,
            ts(1),
            ListEntryId(1),
            list_entry(Some(7), &["baughn", "nero"]),
        );
        let mut wiring = PlayerWiring::new(me());
        let view = state.view();
        let first = wiring.on_state(&view, &[peer("kim")]);
        assert_eq!(
            preference_writes(&first),
            vec![(ListEntryId(1), SeriesWatchState::NotWatching)]
        );
        // Once per session, not per snapshot.
        let second = wiring.on_state(&view, &[peer("kim")]);
        assert!(preference_writes(&second).is_empty());
    }

    #[test]
    fn watcher_membership_and_manual_choices_are_respected() {
        use dessplay_core::types::ListEntryId;
        let mut state = CrdtState::new();
        // kim is a watcher of this one: commits (Watching).
        state.put_list_entry(
            A,
            ts(1),
            ListEntryId(1),
            list_entry(Some(7), &["kim", "nero"]),
        );
        // Unlinked, kim not a watcher: still auto-writes (design.md, Series
        // Identity -- watchers wiring keys on the entry's own id, not its
        // AniDB link, so an unlinked entry commits/excludes exactly like a
        // linked one).
        state.put_list_entry(A, ts(2), ListEntryId(2), list_entry(None, &["nero"]));
        // Empty watchers means "unrecorded", not "nobody": no write.
        state.put_list_entry(A, ts(3), ListEntryId(3), list_entry(Some(8), &[]));
        // kim already chose to watch series 9 despite not being listed:
        // the manual preference wins (no auto-write at all).
        state.put_list_entry(A, ts(4), ListEntryId(4), list_entry(Some(9), &["nero"]));
        state.set_series_preference(
            A,
            ts(5),
            me(),
            ListEntryId(4),
            SeriesWatchState::Watching,
            None,
        );
        let mut wiring = PlayerWiring::new(me());
        let directives = wiring.on_state(&state.view(), &[peer("kim")]);
        // Entries 1 and 2 auto-write (commitment or exclusion); the empty
        // and manually-chosen entries are untouched.
        assert_eq!(
            preference_writes(&directives),
            vec![
                (ListEntryId(1), SeriesWatchState::Watching),
                (ListEntryId(2), SeriesWatchState::NotWatching),
            ]
        );
    }

    fn fake_file_hash(id: u8) -> dessplay_core::hash::Ed2kFileHash {
        dessplay_core::hash::Ed2kFileHash {
            root: hash(id),
            blocks: vec![dessplay_core::hash::Ed2kBlockHash([id; 16])],
            size_bytes: 1_000,
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(
            dessplay_core::test_support::proptest_cases(128)
        ))]

        /// For any multi-file drop (with optional hash failures) and any
        /// completion order from the blocking pool, `PendingHashAdds` always
        /// publishes the succeeding files in exact requested order right after
        /// the anchor — never reversed or scrambled.
        #[test]
        fn pending_hash_adds_preserves_order_under_arbitrary_completion_order(
            outcomes in proptest::collection::vec(proptest::bool::ANY, 1..=8),
            order_keys in proptest::collection::vec(0u32..10_000, 8),
            anchor_at_start in proptest::bool::ANY,
        ) {
            let mut state = CrdtState::new();
            let existing = [hash(100), hash(101)];
            state.push_playlist_entry(
                A,
                ts(1),
                dessplay_core::playlist::NewPlaylistEntry {
                    hash: existing[0],
                    added_by: me(),
                    filename: "existing-0.mkv".into(),
                    size_bytes: 1,
                    duration_millis: None,
                },
            );
            state.push_playlist_entry(
                A,
                ts(2),
                dessplay_core::playlist::NewPlaylistEntry {
                    hash: existing[1],
                    added_by: me(),
                    filename: "existing-1.mkv".into(),
                    size_bytes: 1,
                    duration_millis: None,
                },
            );
            let anchor = if anchor_at_start {
                Some(PlaylistEntryId::File(existing[0]))
            } else {
                Some(PlaylistEntryId::File(existing[1]))
            };

            let paths: Vec<PathBuf> = (0..outcomes.len())
                .map(|i| PathBuf::from(format!("/tmp/ep{i:02}.mkv")))
                .collect();
            let mut queue = PendingHashAdds::default();
            let accepted = queue.enqueue(paths.clone(), anchor);
            proptest::prop_assert_eq!(accepted, paths.clone());
            proptest::prop_assert_eq!(queue.len(), paths.len());

            // Complete hashes in an arbitrary permutation determined by `order_keys`.
            let mut completion_order: Vec<usize> = (0..outcomes.len()).collect();
            completion_order.sort_by_key(|&i| order_keys[i]);

            let mut next_ts = 10u64;
            for idx in completion_order {
                let result = if outcomes[idx] {
                    Ok(fake_file_hash((idx + 1) as u8))
                } else {
                    Err(std::io::Error::other("copy in progress"))
                };
                for ready in queue.complete(HashedAdd {
                    path: paths[idx].clone(),
                    after: anchor,
                    result,
                }) {
                    if let Ok(hashed) = ready.result {
                        next_ts += 1;
                        state.add_playlist_entry_after(
                            A,
                            ts(next_ts),
                            ready.after.as_ref(),
                            dessplay_core::playlist::NewPlaylistEntry {
                                hash: hashed.root,
                                added_by: me(),
                                filename: ready.path.display().to_string(),
                                size_bytes: hashed.size_bytes,
                                duration_millis: None,
                            },
                        );
                    }
                }
            }
            proptest::prop_assert_eq!(queue.len(), 0);

            let expected_added: Vec<Ed2kHash> = outcomes
                .iter()
                .enumerate()
                .filter_map(|(i, &ok)| ok.then_some(hash((i + 1) as u8)))
                .collect();
            let mut expected = vec![existing[0]];
            if anchor_at_start {
                expected.extend(expected_added);
                expected.push(existing[1]);
            } else {
                expected.push(existing[1]);
                expected.extend(expected_added);
            }
            let actual: Vec<Ed2kHash> = state
                .playlist_entries()
                .into_iter()
                .filter_map(|e| e.hash())
                .collect();
            proptest::prop_assert_eq!(actual, expected);
        }
    }

    #[test]
    fn separate_add_is_not_blocked_by_a_stuck_hash_at_the_same_anchor() {
        let mut queue = PendingHashAdds::default();
        let stuck = PathBuf::from("/tmp/stuck.mkv");
        let real = PathBuf::from("/tmp/real.mkv");
        assert_eq!(queue.enqueue(vec![stuck.clone()], None), vec![stuck]);
        assert_eq!(queue.enqueue(vec![real.clone()], None), vec![real.clone()]);

        // The second independent add finishes and drains immediately even
        // while the first hash never completes.
        let ready = queue.complete(HashedAdd {
            path: real,
            after: None,
            result: Ok(fake_file_hash(2)),
        });
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].after, None);
        assert_eq!(ready[0].result.as_ref().unwrap().root, hash(2));
        assert_eq!(queue.len(), 1);
    }

    /// Series prefetching & live edits:
    /// - `N = 2 -> 1` drops ep 2 from `SetDownloads` (declarative cancel).
    /// - `N = 1 -> 0` mid-play keeps `now_playing` in `wanted` & eviction
    ///   protection via `file_catalog` fallback so an active partial
    ///   download is never killed mid-episode.
    /// - With `auto_download = false`, advancing to ep 2 triggers a fresh
    ///   `OfferLocalCopies` and `DurationKnown` backfills `SetFileDuration`.
    #[test]
    fn series_prefetch_cancellation_midplay_zero_and_local_copy_offer() {
        use dessplay_core::types::{
            AniDbMetadata, AniDbSeriesId, EpisodeKey, FileCatalogEntry, MetadataSource, NowPlaying,
            SeriesCursor, SeriesPlaylistId,
        };

        let mut state = CrdtState::new();
        let series = AniDbSeriesId(88);
        let sid = SeriesPlaylistId(88);
        for (i, ep) in [(1u8, "1"), (2u8, "2")] {
            state.set_file_catalog(
                A,
                ts(i as u64),
                hash(i),
                FileCatalogEntry {
                    filename: format!("Show - 0{i}.mkv"),
                    size_bytes: 1_000 * i as u64,
                    duration_millis: None,
                },
            );
            state.set_anidb_metadata(
                A,
                ts(10 + i as u64),
                hash(i),
                Some(AniDbMetadata {
                    source: MetadataSource::AniDb,
                    series_name: "Show".into(),
                    series_id: Some(series),
                    episode_number: Some(ep.into()),
                }),
            );
        }
        let mut t = 20u64;
        state.add_series_after(
            A,
            || {
                t += 1;
                ts(t)
            },
            None,
            sid,
            me(),
            SeriesCursor {
                season: series,
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(hash(1)),
                reference_filename: Some("Show - 01.mkv".into()),
            },
            2,
        );
        state.set_now_playing(A, ts(30), Some(NowPlaying::series(sid, hash(1))));
        state.set_file_availability(
            A,
            ts(31),
            UserId::new("nas"),
            hash(1),
            FileAvailability::Ready,
        );
        state.set_file_availability(
            A,
            ts(32),
            UserId::new("nas"),
            hash(2),
            FileAvailability::Ready,
        );

        let peers = [peer("kim"), peer("nas")];
        let mut wiring = PlayerWiring::new(me());
        wiring.note_state_adopted();
        // Both ep 1 and ep 2 resolved missing -> both in SetDownloads.
        let _ = wiring.on_state(&state.view(), &peers);
        let _ = wiring.on_resolved(hash(1), Resolution::NotFound, &state.view(), &peers);
        let _ = wiring.on_resolved(hash(2), Resolution::NotFound, &state.view(), &peers);

        let dirs = wiring.on_state(&state.view(), &peers);
        assert_eq!(priority_orders(&dirs), vec![vec![hash(1), hash(2)]]);

        // Decrement N = 2 -> 1: ep 2 leaves SetDownloads immediately.
        state.set_series_count(A, ts(40), sid, 1);
        let dirs = wiring.on_state(&state.view(), &peers);
        assert_eq!(priority_orders(&dirs), vec![vec![hash(1)]]);

        // Decrement N = 1 -> 0 while ep 1 is still playing: ep 1 remains in
        // SetDownloads via `file_catalog` fallback so an active partial
        // download isn't killed mid-episode.
        state.set_series_count(A, ts(41), sid, 0);
        let dirs = wiring.on_state(&state.view(), &peers);
        assert_eq!(priority_orders(&dirs), vec![vec![hash(1)]]);

        // DurationKnown on a series episode emits SetFileDuration.
        let dur = NonZeroU64::new(1_440_000).unwrap();
        let dur_dirs = wiring.on_player(
            PlayerOutput::DurationKnown {
                file: hash(1),
                duration_millis: dur,
            },
            &state.view(),
        );
        assert!(dur_dirs.iter().any(|d| matches!(
            d,
            Directive::Mutate(Mutation::SetFileDuration {
                hash: h,
                duration_millis: d_ms
            }) if *h == hash(1) && *d_ms == dur
        )));

        // Auto-download off + advance to ep 2: OfferLocalCopies fires for ep 2
        // and narrator prints "Up next:".
        wiring.auto_download = false;
        state.set_watched(A, ts(50), hash(1), true);
        state.set_series_cursor(
            A,
            ts(51),
            sid,
            SeriesCursor {
                season: series,
                episode: Some(EpisodeKey::regular(2)),
                selected_file: Some(hash(2)),
                reference_filename: Some("Show - 02.mkv".into()),
            },
        );
        state.set_series_count(A, ts(52), sid, 1);
        state.set_now_playing(A, ts(53), Some(NowPlaying::series(sid, hash(2))));
        let dirs = wiring.on_state(&state.view(), &peers);
        assert_eq!(offer_files(&dirs), vec![hash(2)]);
        assert!(dirs.iter().any(|d| matches!(
            d,
            Directive::SystemLine { text } if text == "Up next: Show - 02.mkv"
        )));
    }
}
