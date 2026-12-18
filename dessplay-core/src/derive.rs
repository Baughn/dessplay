//! Derived state: pure functions from (resolved view, peer list) to the
//! product-level facts the UI, the player layer, and the server all
//! need — a user's effective state, and whether video actually plays.
//!
//! Everything here quantifies over the **peer list** (the server's
//! presence view), not over the CRDT maps: a user with no peer entry does
//! not exist for gating purposes, and seeders never gate anything. The
//! caller should therefore pass a list pre-merged with
//! [`merge_known_offline`], or a committed user unseen since the last
//! server restart silently stops gating. A
//! departed user's replicated state is ignored **unless** they are
//! *committed* (Watching) to the now-playing series — a commitment gates
//! across absence ("wait for me even if I've been gone a week"), cleared
//! only by their return or a per-file [acknowledge](StateView::acknowledged_absent).
//!
//! See docs/design.md (User States, Playback Rules, Presence).

use crate::net::{KnownUser, PeerInfo, Presence, Role};
use crate::series_order::ResolvedPlaylistFile;
use crate::state::StateView;
use crate::types::{
    Ed2kHash, FileAvailability, ManualState, PlaybackIntent, PlaybackPosition, PlaylistEntryId,
    SeriesWatchState, UserId,
};

/// A user's effective state, derived from their manual override and
/// their watch preference for the now-playing file's series.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum DerivedUserState {
    /// No override, **committed** (Watching) to the current series: gates
    /// playback, and keeps gating even while absent.
    Ready,
    /// No override, **Maybe** (the default) on the current series: gates
    /// only while present.
    Maybe,
    /// Manual override: blocks playback.
    Paused,
    /// Marked away by someone else: does not block playback.
    Away {
        /// Who set it, for display.
        set_by: UserId,
    },
    /// The now-playing file's series is marked NotWatching: does not
    /// block playback.
    NotWatching,
}

/// Why playback is blocked, per blocking user.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlockReason {
    /// Manual pause.
    Paused,
    /// File absent or hash-mismatched.
    FileMissing,
    /// Still downloading, not yet complete enough to play.
    Downloading,
    /// A **committed** (Watching) user is absent (Lost or Departed) and
    /// has not been acknowledged for the current file. Replaces the old
    /// blanket "Lost" reason: an absent Maybe user no longer blocks, so
    /// the only absent-and-blocking case is a committed one.
    CommittedAbsent,
}

/// One user blocking playback, with the reason — feeds the OSD summary
/// and the Users pane.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Blocker {
    /// Who.
    pub user: UserId,
    /// Why.
    pub reason: BlockReason,
}

/// A user's effective commitment to the series of an arbitrary `file`
/// (not necessarily now-playing): the stored preference, or the default
/// [`SeriesWatchState::Maybe`] when there is no preference or no List
/// entry claims the file yet (design.md, Series Identity -- AniDB linking
/// is enrichment only, never required for this). Used by prefetch gating
/// and the playlist watch tag as well as [`effective_watch`].
pub fn series_watch_for_file(
    view: &StateView,
    user: &UserId,
    file: crate::types::Ed2kHash,
) -> SeriesWatchState {
    let Some(entry) = crate::series_identity::resolve_series_entry_for_file(view, file) else {
        return SeriesWatchState::Maybe;
    };
    // Fold over every entry in the franchise (proposal 2026-08-28): legacy
    // per-season entries may each carry a preference, and a commitment
    // made on any season is a commitment to the show. Watching >
    // NotWatching > Maybe — Maybe is the neutral state and never
    // overrides an explicit choice; Watching wins the (unlikely) conflict
    // because silently un-committing someone is the worse failure.
    let siblings = view
        .list_entries
        .get(&entry)
        .and_then(|e| e.anidb_series_id)
        .map(|series| crate::series_identity::entries_claiming_series(view, series))
        .unwrap_or_else(|| vec![entry]);
    siblings
        .into_iter()
        .filter_map(|entry| view.series_preference.get(&(user.clone(), entry)))
        .map(|pref| pref.state)
        .fold(SeriesWatchState::Maybe, |acc, state| match (acc, state) {
            (SeriesWatchState::Watching, _) | (_, SeriesWatchState::Watching) => {
                SeriesWatchState::Watching
            }
            (SeriesWatchState::NotWatching, _) | (_, SeriesWatchState::NotWatching) => {
                SeriesWatchState::NotWatching
            }
            (SeriesWatchState::Maybe, SeriesWatchState::Maybe) => SeriesWatchState::Maybe,
        })
}

/// Resolved playlist files in download-priority order, anchored at
/// `anchor` (normally now-playing): the anchor first, then files after it
/// in resolved playlist order (nearest first), then files before it
/// nearest-first (lowest priority — a just-skipped-back entry is likelier
/// to be replayed than the playlist head). Deduplicates by `hash` while
/// preserving first occurrence in priority order (so a file appearing in
/// both a `Series` window and a standalone `File` entry is scheduled
/// once). No anchor, or an anchor not on the resolved playlist, degrades
/// to deduplicated playlist order. Filtering (watched, NotWatching,
/// already-local) stays with the callers: session and seeder want
/// different want-sets over the same ranking (design.md, Pre-fetching).
pub fn anchored_download_order(
    playlist: &[ResolvedPlaylistFile],
    anchor: Option<Ed2kHash>,
) -> Vec<&ResolvedPlaylistFile> {
    anchored_download_order_for_entry(playlist, None, anchor)
}

/// Like [`anchored_download_order`], preferring the slot matching both
/// `anchor_entry` and `anchor_file` when the same file appears in more
/// than one playlist entry (e.g. a standalone `File` alongside a `Series`
/// entry whose window also resolves to that episode).
pub fn anchored_download_order_for_entry(
    playlist: &[ResolvedPlaylistFile],
    anchor_entry: Option<PlaylistEntryId>,
    anchor_file: Option<Ed2kHash>,
) -> Vec<&ResolvedPlaylistFile> {
    let idx = anchor_file.and_then(|file| {
        anchor_entry
            .and_then(|entry| {
                playlist
                    .iter()
                    .position(|e| e.entry_id == entry && e.hash == file)
            })
            .or_else(|| playlist.iter().position(|e| e.hash == file))
    });
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(playlist.len());
    match idx {
        Some(i) => {
            for entry in playlist[i..].iter().chain(playlist[..i].iter().rev()) {
                if seen.insert(entry.hash) {
                    out.push(entry);
                }
            }
        }
        None => {
            for entry in playlist {
                if seen.insert(entry.hash) {
                    out.push(entry);
                }
            }
        }
    }
    out
}

/// A user's effective commitment to the **now-playing** file's series
/// (the gating-relevant one). Maybe when nothing is playing.
fn effective_watch(view: &StateView, user: &UserId) -> SeriesWatchState {
    match view.now_playing {
        Some(file) => series_watch_for_file(view, user, file),
        None => SeriesWatchState::Maybe,
    }
}

/// Derive a user's effective state. The manual override wins; otherwise
/// the now-playing file's series commitment decides (default Maybe).
pub fn user_state(view: &StateView, user: &UserId) -> DerivedUserState {
    match view.manual_override.get(user) {
        Some(Some(ManualState::Paused)) => return DerivedUserState::Paused,
        Some(Some(ManualState::Away { set_by })) => {
            return DerivedUserState::Away {
                set_by: set_by.clone(),
            };
        }
        _ => {}
    }
    match effective_watch(view, user) {
        SeriesWatchState::Watching => DerivedUserState::Ready,
        SeriesWatchState::Maybe => DerivedUserState::Maybe,
        SeriesWatchState::NotWatching => DerivedUserState::NotWatching,
    }
}

/// Why this user's file state blocks playback of now-playing, if it
/// does.
///
/// An *unreported* availability permits: until the file actor (Phase 9)
/// writes `Missing` promptly on a failed match, blocking on absence-of-
/// data would deadlock every session. The downloading split is decided
/// at the source: the downloading client advertises `Downloading`
/// (a chunk is missing within the 20% window ahead of its playback
/// position — blocks) or `DownloadingPlayable` (the window is verified —
/// permits), because only it holds the chunk bitmap and its own player
/// position. The design's "download speed exceeds bitrate" half of the
/// rule remains deferred (design.md, Future Plans).
fn file_block_reason(view: &StateView, user: &UserId) -> Option<BlockReason> {
    let file = view.now_playing?;
    match view.file_availability.get(&(user.clone(), file)) {
        None
        | Some(FileAvailability::Ready)
        | Some(FileAvailability::DownloadingPlayable { .. }) => None,
        Some(FileAvailability::Missing) => Some(BlockReason::FileMissing),
        Some(FileAvailability::Downloading { .. }) => Some(BlockReason::Downloading),
    }
}

/// Does this user's file state permit playback of now-playing?
/// See [`file_block_reason`] for the rules.
pub fn file_permits(view: &StateView, user: &UserId) -> bool {
    file_block_reason(view, user).is_none()
}

/// The now-playing file, if `user` holds it whole on disk (`Ready`): not
/// while it's missing or downloading, nor before its state is reported.
/// What may be screenshotted of it (the player shows a placeholder
/// otherwise): AI commentary's frame and the houseguest's TV.
pub fn held_now_playing(view: &StateView, user: &UserId) -> Option<Ed2kHash> {
    let file = view.now_playing?;
    (view.file_availability.get(&(user.clone(), file)) == Some(&FileAvailability::Ready))
        .then_some(file)
}

/// Why a *present* user (committed or Maybe) blocks now-playing: a manual
/// pause beats their file state, otherwise the file state decides.
fn present_block_reason(
    view: &StateView,
    user: &UserId,
    manual: Option<&ManualState>,
) -> Option<BlockReason> {
    if matches!(manual, Some(ManualState::Paused)) {
        Some(BlockReason::Paused)
    } else {
        file_block_reason(view, user)
    }
}

/// Everyone currently blocking playback, with reasons. Empty means
/// gating permits (intent and now-playing are checked separately by
/// [`playback_active`]).
///
/// Quantifies over interactive peers only (seeders never gate; a user
/// with no peer entry is ignored). The matrix over (commitment ×
/// presence), with the manual override mixed in:
///
/// - **Absent inside an outage grace window** never blocks (see
///   [`outage_grace`]).
/// - **Away** (any presence) never blocks — also the manual escape hatch.
/// - **NotWatching** (any presence) never blocks.
/// - **Watching** (committed): present → manual-pause / file state;
///   absent (Lost/Departed) → `CommittedAbsent`, unless `(now-playing,
///   user)` is in `acknowledged_absent`.
/// - **Maybe** (default): present → manual-pause / file state; absent →
///   never blocks.
pub fn playback_blockers(view: &StateView, peers: &[PeerInfo]) -> Vec<Blocker> {
    let now_playing = view.now_playing;
    let mut blockers = Vec::new();
    for peer in peers {
        if peer.role != Role::Interactive {
            continue;
        }
        let user = &peer.username;
        let manual = view.manual_override.get(user).and_then(|m| m.as_ref());

        // Away never blocks, at any presence (it is how an absent person
        // is excused, and how a committed-absent block is acknowledged via
        // the per-user route — the per-file route is below).
        if matches!(manual, Some(ManualState::Away { .. })) {
            continue;
        }

        // An absent peer inside their outage grace never blocks: the
        // group is dead-reckoning through their outage (design.md,
        // Presence). They were not blocking when they dropped — the
        // server only opens a window while the video plays.
        if peer.presence != Presence::Present && peer.grace_until.is_some() {
            continue;
        }

        let reason = match effective_watch(view, user) {
            SeriesWatchState::NotWatching => None,
            SeriesWatchState::Maybe => match peer.presence {
                Presence::Present => present_block_reason(view, user, manual),
                Presence::Lost | Presence::Departed => None,
            },
            SeriesWatchState::Watching => match peer.presence {
                Presence::Present => present_block_reason(view, user, manual),
                Presence::Lost | Presence::Departed => {
                    let acknowledged = now_playing.is_some_and(|file| {
                        view.acknowledged_absent.contains(&(file, user.clone()))
                    });
                    (!acknowledged).then_some(BlockReason::CommittedAbsent)
                }
            },
        };
        if let Some(reason) = reason {
            blockers.push(Blocker {
                user: user.clone(),
                reason,
            });
        }
    }
    blockers
}

/// How long a known-offline user keeps gating after their last connect or
/// disconnect: within this window they are synthesized into the peer list
/// as Departed (see [`merge_known_offline`]), past it they age out. A week
/// matches the design's own commitment phrasing ("wait for me even if I've
/// been gone a week") and bounds how long a stale username (e.g. after a
/// naming-convention change) can keep gating.
pub const KNOWN_OFFLINE_GATING_HORIZON_MILLIS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Merge the server's `known_offline` registry (design.md #15) into the
/// peer list as synthesized **Departed** interactive entries, so a
/// committed (Watching) user who hasn't connected this server-process
/// lifetime still gates playback. Without this, a server restart silently
/// waived every absent user's commitment: [`playback_blockers`] quantifies
/// over peer entries only, and the restart empties the in-memory registry
/// (regression 2026-07-18, an unpause played past a committed Nero).
///
/// Real peer entries are preserved verbatim and are never shadowed — the
/// server's `known_offline` also lists Lost/Departed peers that still hold
/// a registry entry. Only users seen within
/// [`KNOWN_OFFLINE_GATING_HORIZON_MILLIS`] of `now_millis` (shared-clock)
/// are synthesized. Seeders never appear: the server records only
/// interactive connections in `known_users`.
pub fn merge_known_offline(
    peers: &[PeerInfo],
    known_offline: &[KnownUser],
    now_millis: u64,
) -> Vec<PeerInfo> {
    let mut merged = peers.to_vec();
    for user in known_offline {
        // saturating_sub: a last_seen slightly in the future (clock skew
        // between the server's registry and our shared-clock estimate)
        // counts as just-seen, not as ancient.
        if now_millis.saturating_sub(user.last_seen) > KNOWN_OFFLINE_GATING_HORIZON_MILLIS {
            continue;
        }
        if merged.iter().any(|p| p.username == user.username) {
            continue;
        }
        merged.push(PeerInfo {
            username: user.username.clone(),
            role: Role::Interactive,
            presence: Presence::Departed,
            addresses: Vec::new(),
            connected_since: user.last_seen,
            grace_until: None,
        });
    }
    merged
}

/// Every peer who has `file` **loaded**, with their position sample, in
/// username order: present interactive peers whose latest position is for
/// `file`. The one eligibility rule for every position-based decision —
/// leader election, user-authority validation, the outage rejoin laggard
/// and the saved-position median — so they can never disagree about who
/// is really playing the file. It excludes peers who are absent, on a
/// different file, or watching a placeholder (file missing / still
/// downloading / not watching): their position is stale or for some other
/// file.
///
/// Two independent gates, both required:
/// - availability `Ready` or `DownloadingPlayable` for `file` (they hold
///   the real video; a downloader whose window ahead is verified is
///   playing it from its partial, and when the whole group is downloading
///   a fresh episode they are the only sources there are), and
/// - the position's **own `file` tag** equals `file`.
///
/// The file tag is the load-bearing one. `Ready` alone is **not** enough:
/// it is set on prefetch, so right after a now-playing transition a peer
/// can advertise Ready for the *new* file while its position register
/// still holds the *previous* file's sample — and a single follow of that
/// stale value latches the whole group forward onto it. The tag is a
/// clock-free identity check. See [`PlaybackPosition::file`].
pub fn loaded_positions(
    view: &StateView,
    peers: &[PeerInfo],
    file: Ed2kHash,
) -> Vec<(UserId, PlaybackPosition)> {
    let loaded: std::collections::BTreeMap<UserId, PlaybackPosition> = peers
        .iter()
        .filter(|p| p.presence == Presence::Present && p.role == Role::Interactive)
        .filter(|p| {
            matches!(
                view.file_availability.get(&(p.username.clone(), file)),
                Some(FileAvailability::Ready) | Some(FileAvailability::DownloadingPlayable { .. })
            )
        })
        .filter_map(|p| {
            view.playback_position
                .get(&p.username)
                .filter(|pos| pos.file == file)
                .map(|pos| (p.username.clone(), *pos))
        })
        .collect();
    loaded.into_iter().collect()
}

/// Whom the group follows after an outage pause (design.md, Presence:
/// outage grace): the **furthest-behind** peer with now-playing loaded
/// ([`loaded_positions`]), so nobody skips video. A dropped client may
/// have played on longer than the group (it learned of the drop later)
/// or shorter, and following the front would skip the rest forward.
///
/// Only peers within [`OUTAGE_GRACE_MILLIS`] of the furthest-ahead one
/// count: the outage logic can never open a gap wider than its own
/// window, so anyone further back holds a stale position (a relaunch
/// resuming at an old saved position, a late joiner) and catches up
/// instead of rewinding the room. Ties go to the first in username order.
pub fn rejoin_laggard(view: &StateView, peers: &[PeerInfo]) -> Option<(UserId, PlaybackPosition)> {
    let loaded = loaded_positions(view, peers, view.now_playing?);
    let front = loaded.iter().map(|(_, pos)| pos.position_millis).max()?;
    loaded
        .into_iter()
        .filter(|(_, pos)| pos.position_millis.saturating_add(OUTAGE_GRACE_MILLIS) >= front)
        .min_by_key(|(_, pos)| pos.position_millis)
}

/// Fraction of a file's duration past which it counts as watched
/// (design.md, Watch Tracking): the personal watch record and
/// auto-archive fire here, and a saved position at or past it is stored
/// as 0 ([`saved_position`]).
pub const WATCHED_FRACTION: f64 = 0.85;

/// The group saved position to store for `file` when the group stops
/// watching it (design.md, Playback Rules: Saved position): the median
/// position of every user who has the file **loaded**, as `peers` saw
/// them just before the change, or 0 when that median is at or past
/// [`WATCHED_FRACTION`] of the file's playlist duration. `None` when
/// nobody had it loaded, so the caller leaves any earlier value alone.
///
/// "Loaded" is the leader-eligibility test: a present interactive peer
/// who advertises `file` `Ready` or `DownloadingPlayable` and whose
/// position carries `file`'s tag. With an even count the median is the
/// mean of the two middle values.
pub fn saved_position(view: &StateView, peers: &[PeerInfo], file: Ed2kHash) -> Option<u64> {
    let mut positions: Vec<u64> = loaded_positions(view, peers, file)
        .into_iter()
        .map(|(_, pos)| pos.position_millis)
        .collect();
    if positions.is_empty() {
        return None;
    }
    positions.sort_unstable();
    let mid = positions.len() / 2;
    let median = if positions.len() % 2 == 1 {
        positions[mid]
    } else {
        ((positions[mid - 1] as u128 + positions[mid] as u128) / 2) as u64
    };
    let duration = view.duration_of(file);
    match duration {
        Some(d) if median as f64 >= WATCHED_FRACTION * d.get() as f64 => Some(0),
        _ => Some(median),
    }
}

/// How long the group plays on after someone's connection drops mid-play
/// (design.md, Presence: outage grace). Measured from the moment the drop
/// is detected — the server's Lost transition, or the dropped client's own
/// link-down — not from the last packet.
pub const OUTAGE_GRACE_MILLIS: u64 = 3 * 60 * 1000;

/// An open outage grace window: someone dropped while the video played.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutageGrace {
    /// Who dropped (the earliest-ending window, if several are open).
    pub user: UserId,
    /// Shared-clock millis when the window ends and everyone pauses.
    pub until: u64,
}

/// The outage grace window currently in force, if any: the soonest-ending
/// one among absent interactive peers. While one is open, pausing,
/// seeking and changing the now-playing file are locked for everyone
/// (design.md, Presence), so nobody strands the person dead-reckoning
/// through their outage.
pub fn outage_grace(peers: &[PeerInfo]) -> Option<OutageGrace> {
    peers
        .iter()
        .filter(|p| p.role == Role::Interactive && p.presence != Presence::Present)
        .filter_map(|p| {
            p.grace_until.map(|until| OutageGrace {
                user: p.username.clone(),
                until,
            })
        })
        .min_by_key(|g| g.until)
}

/// The derived playback state: video plays iff the intent latch is
/// `Playing`, something is queued as now-playing, and nobody blocks.
pub fn playback_active(view: &StateView, peers: &[PeerInfo]) -> bool {
    view.playback_intent == PlaybackIntent::Playing
        && view.now_playing.is_some()
        && playback_blockers(view, peers).is_empty()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::state::CrdtState;
    use crate::types::{
        ActorId, AniDbMetadata, AniDbSeriesId, Ed2kHash, ListEntryId, ListStatus, MetadataSource,
        NowPlaying, SeriesListEntry, SharedTimestamp,
    };

    const SERVER: ActorId = ActorId::SERVER;

    fn ts(t: u64) -> SharedTimestamp {
        SharedTimestamp(t)
    }

    fn hash(i: u8) -> Ed2kHash {
        Ed2kHash([i; 16])
    }

    /// Link a List entry to `series` so `series_watch_for_file`'s
    /// resolution (design.md, Series Identity) can find preferences
    /// written against it. Tests key preferences on the returned
    /// `ListEntryId`, not the raw `AniDbSeriesId`, mirroring how a real
    /// AniDB-linked series always has a backing entry.
    fn link_series(
        state: &mut CrdtState,
        ts: SharedTimestamp,
        series: AniDbSeriesId,
    ) -> ListEntryId {
        let id = ListEntryId(series.0 as u128);
        state.put_list_entry(
            SERVER,
            ts,
            id,
            SeriesListEntry {
                name: "Frieren".into(),
                nero_name: None,
                genre: None,
                notes: Vec::new(),
                recommender: None,
                status: ListStatus::Active,
                status_note: None,
                source: None,
                watchers: Default::default(),
                anidb_series_id: Some(series),
                local_aliases: Default::default(),
                manual_files: Default::default(),
                anidb_unavailable: false,
            },
        );
        id
    }

    /// The now-playing file is held only when this user has it `Ready`:
    /// not missing, downloading, unreported, someone else's, or with
    /// nothing playing.
    #[test]
    fn the_now_playing_file_is_held_only_ready() {
        let (alice, bob) = (UserId::new("alice"), UserId::new("bob"));
        let mut state = CrdtState::new();
        assert_eq!(
            held_now_playing(&state.view(), &alice),
            None,
            "nothing playing"
        );
        state.set_now_playing(SERVER, ts(1), Some(NowPlaying::file(hash(1))));
        assert_eq!(held_now_playing(&state.view(), &alice), None, "unreported");
        for (t, availability, held) in [
            (2, FileAvailability::Missing, None),
            (
                3,
                FileAvailability::Downloading { progress_bps: 9000 },
                None,
            ),
            (4, FileAvailability::Ready, Some(hash(1))),
        ] {
            state.set_file_availability(SERVER, ts(t), alice.clone(), hash(1), availability);
            assert_eq!(held_now_playing(&state.view(), &alice), held, "{t}");
            assert_eq!(
                held_now_playing(&state.view(), &bob),
                None,
                "{t}: not bob's"
            );
        }
        state.set_now_playing(SERVER, ts(5), Some(NowPlaying::file(hash(2))));
        assert_eq!(
            held_now_playing(&state.view(), &alice),
            None,
            "another file"
        );
    }

    /// Preference folding across a franchise (proposal 2026-08-28): with
    /// legacy per-season entries, a user's commitment to a file is the fold
    /// of their preference on *every* entry in the franchise — Watching >
    /// NotWatching > Maybe — so a commitment made on season one still
    /// gates season three.
    #[test]
    fn series_watch_folds_preferences_across_the_franchise() {
        use crate::types::{RelationKind, SeriesRelation, SeriesRelations, SeriesWatchState};
        let mut state = CrdtState::new();
        let relations = |title: &str, kind: RelationKind, target: u32| SeriesRelations {
            title: title.into(),
            year: None,
            episode_count: None,
            relations: [SeriesRelation {
                kind,
                target: AniDbSeriesId(target),
            }]
            .into_iter()
            .collect(),
            short_titles: vec![],
        };
        state.set_series_relations(
            SERVER,
            ts(1),
            AniDbSeriesId(1),
            relations("S1", RelationKind::Sequel, 2),
        );
        state.set_series_relations(
            SERVER,
            ts(1),
            AniDbSeriesId(2),
            relations("S2", RelationKind::Prequel, 1),
        );
        state.set_anidb_metadata(
            SERVER,
            ts(1),
            hash(2),
            Some(AniDbMetadata {
                source: MetadataSource::AniDb,
                series_name: "S2".into(),
                series_id: Some(AniDbSeriesId(2)),
                episode_number: Some("1".into()),
            }),
        );
        let s1 = link_series(&mut state, ts(2), AniDbSeriesId(1));
        let s2 = link_series(&mut state, ts(2), AniDbSeriesId(2));
        let alice = UserId::new("alice");
        let watch = |view: &StateView| series_watch_for_file(view, &alice, hash(2));

        assert_eq!(watch(&state.view()), SeriesWatchState::Maybe);
        state.set_series_preference(
            SERVER,
            ts(3),
            alice.clone(),
            s1,
            SeriesWatchState::NotWatching,
            None,
        );
        assert_eq!(
            watch(&state.view()),
            SeriesWatchState::NotWatching,
            "an explicit choice on any season counts"
        );
        state.set_series_preference(
            SERVER,
            ts(4),
            alice.clone(),
            s2,
            SeriesWatchState::Maybe,
            None,
        );
        assert_eq!(
            watch(&state.view()),
            SeriesWatchState::NotWatching,
            "Maybe is neutral, never overrides"
        );
        state.set_series_preference(
            SERVER,
            ts(5),
            alice.clone(),
            s2,
            SeriesWatchState::Watching,
            None,
        );
        assert_eq!(
            watch(&state.view()),
            SeriesWatchState::Watching,
            "Watching wins a conflict"
        );
    }

    fn peer(name: &str, role: Role, presence: Presence) -> PeerInfo {
        PeerInfo {
            username: UserId::new(name),
            role,
            presence,
            addresses: vec![],
            connected_since: 0,
            grace_until: None,
        }
    }

    /// An absent interactive peer inside an outage grace window.
    fn in_grace(name: &str, presence: Presence, until: u64) -> PeerInfo {
        PeerInfo {
            grace_until: Some(until),
            ..peer(name, Role::Interactive, presence)
        }
    }

    fn present(name: &str) -> PeerInfo {
        peer(name, Role::Interactive, Presence::Present)
    }

    /// A state with now-playing set and intent Playing: the baseline
    /// where everything else permits playback.
    fn playing_state() -> CrdtState {
        let mut state = CrdtState::new();
        state.set_now_playing(SERVER, ts(1), Some(NowPlaying::file(hash(1))));
        state.set_playback_intent(SERVER, ts(2), PlaybackIntent::Playing);
        state
    }

    /// A playlist of `n` resolved entries with hashes `hash(1)..=hash(n)` in
    /// order, built through the real ordering & projection machinery.
    fn playlist_of(n: u8) -> Vec<ResolvedPlaylistFile> {
        let mut state = CrdtState::new();
        for i in 1..=n {
            state.push_playlist_entry(
                SERVER,
                ts(i as u64),
                crate::playlist::NewPlaylistEntry {
                    hash: hash(i),
                    added_by: UserId::new("kim"),
                    filename: format!("ep{i}.mkv"),
                    size_bytes: 1,
                    duration_millis: None,
                },
            );
        }
        crate::series_order::resolve_playlist_files_uncached(&state.view())
    }

    fn order_of(entries: Vec<&ResolvedPlaylistFile>) -> Vec<u8> {
        entries.iter().map(|e| e.hash.0[0]).collect()
    }

    #[test]
    fn anchored_order_puts_after_entries_first_then_before_nearest_first() {
        let playlist = playlist_of(5);
        let order = anchored_download_order(&playlist, Some(hash(3)));
        assert_eq!(order_of(order), vec![3, 4, 5, 2, 1]);
    }

    #[test]
    fn anchored_order_at_the_edges() {
        let playlist = playlist_of(4);
        assert_eq!(
            order_of(anchored_download_order(&playlist, Some(hash(1)))),
            vec![1, 2, 3, 4],
            "anchor at the front is plain playlist order"
        );
        assert_eq!(
            order_of(anchored_download_order(&playlist, Some(hash(4)))),
            vec![4, 3, 2, 1],
            "anchor at the end walks backward"
        );
    }

    #[test]
    fn no_anchor_or_unknown_anchor_is_playlist_order() {
        let playlist = playlist_of(3);
        assert_eq!(
            order_of(anchored_download_order(&playlist, None)),
            vec![1, 2, 3]
        );
        assert_eq!(
            order_of(anchored_download_order(&playlist, Some(hash(9)))),
            vec![1, 2, 3],
            "an anchor not on the playlist degrades to playlist order"
        );
        assert!(anchored_download_order(&[], Some(hash(1))).is_empty());
    }

    #[test]
    fn fresh_state_defaults_to_paused() {
        let view = CrdtState::new().view();
        assert_eq!(view.playback_intent, PlaybackIntent::Paused);
        assert!(!playback_active(&view, &[present("kim")]));
    }

    #[test]
    fn all_ready_and_intent_playing_plays() {
        let view = playing_state().view();
        let peers = [present("kim"), present("baughn")];
        assert!(playback_blockers(&view, &peers).is_empty());
        assert!(playback_active(&view, &peers));
    }

    #[test]
    fn intent_paused_blocks_even_when_everyone_is_ready() {
        let mut state = playing_state();
        state.set_playback_intent(SERVER, ts(3), PlaybackIntent::Paused);
        let view = state.view();
        assert!(playback_blockers(&view, &[present("kim")]).is_empty());
        assert!(!playback_active(&view, &[present("kim")]));
    }

    #[test]
    fn nothing_queued_means_nothing_plays() {
        let mut state = CrdtState::new();
        state.set_playback_intent(SERVER, ts(1), PlaybackIntent::Playing);
        assert!(!playback_active(&state.view(), &[present("kim")]));
    }

    #[test]
    fn manual_pause_blocks_with_attribution() {
        let mut state = playing_state();
        state.set_manual_override(SERVER, ts(3), UserId::new("kim"), Some(ManualState::Paused));
        let view = state.view();
        assert_eq!(
            user_state(&view, &UserId::new("kim")),
            DerivedUserState::Paused
        );
        assert_eq!(
            playback_blockers(&view, &[present("kim"), present("baughn")]),
            vec![Blocker {
                user: UserId::new("kim"),
                reason: BlockReason::Paused,
            }]
        );
        assert!(!playback_active(
            &view,
            &[present("kim"), present("baughn")]
        ));
    }

    #[test]
    fn away_does_not_block_and_carries_attribution() {
        let mut state = playing_state();
        state.set_manual_override(
            SERVER,
            ts(3),
            UserId::new("kim"),
            Some(ManualState::Away {
                set_by: UserId::new("baughn"),
            }),
        );
        let view = state.view();
        assert_eq!(
            user_state(&view, &UserId::new("kim")),
            DerivedUserState::Away {
                set_by: UserId::new("baughn")
            }
        );
        assert!(playback_active(&view, &[present("kim"), present("baughn")]));
    }

    #[test]
    fn not_watching_series_does_not_block() {
        let series = AniDbSeriesId(42);
        let mut state = playing_state();
        state.set_anidb_metadata(
            SERVER,
            ts(3),
            hash(1),
            Some(AniDbMetadata {
                source: MetadataSource::AniDb,
                series_name: "Frieren".into(),
                series_id: Some(series),
                episode_number: Some("1".into()),
            }),
        );
        let entry = link_series(&mut state, ts(3), series);
        state.set_series_preference(
            SERVER,
            ts(4),
            UserId::new("kim"),
            entry,
            SeriesWatchState::NotWatching,
            None,
        );
        // Kim is even Missing the file — irrelevant, she isn't watching.
        state.set_file_availability(
            SERVER,
            ts(5),
            UserId::new("kim"),
            hash(1),
            FileAvailability::Missing,
        );
        let view = state.view();
        assert_eq!(
            user_state(&view, &UserId::new("kim")),
            DerivedUserState::NotWatching
        );
        assert!(playback_active(&view, &[present("kim"), present("baughn")]));
    }

    #[test]
    fn manual_pause_overrides_not_watching() {
        let series = AniDbSeriesId(42);
        let mut state = playing_state();
        state.set_anidb_metadata(
            SERVER,
            ts(3),
            hash(1),
            Some(AniDbMetadata {
                source: MetadataSource::AniDb,
                series_name: "Frieren".into(),
                series_id: Some(series),
                episode_number: None,
            }),
        );
        let entry = link_series(&mut state, ts(3), series);
        state.set_series_preference(
            SERVER,
            ts(4),
            UserId::new("kim"),
            entry,
            SeriesWatchState::NotWatching,
            None,
        );
        state.set_manual_override(SERVER, ts(5), UserId::new("kim"), Some(ManualState::Paused));
        let view = state.view();
        // Display side: the manual Paused override wins for `user_state`.
        assert_eq!(
            user_state(&view, &UserId::new("kim")),
            DerivedUserState::Paused
        );
        // Gating side (the subtle precedence inversion): `playback_blockers`
        // short-circuits NotWatching to None *before* the manual-pause check,
        // so a *present* NotWatching user never gates playback even when also
        // manually Paused (design.md User States: "NotWatching … never gates
        // playback on it, present or absent"). This is the opposite of the
        // display side above, and was previously unasserted.
        assert!(
            playback_blockers(&view, &[present("kim")]).is_empty(),
            "a present NotWatching user must not block, even when manually Paused"
        );
        assert!(playback_active(&view, &[present("kim")]));
    }

    #[test]
    fn unreported_availability_permits() {
        // Nobody has written availability at all (pre-Phase-9 reality):
        // playback must not deadlock on absent data.
        let view = playing_state().view();
        assert!(file_permits(&view, &UserId::new("kim")));
        assert!(playback_active(&view, &[present("kim")]));
    }

    const SERIES: AniDbSeriesId = AniDbSeriesId(42);

    /// `playing_state` with now-playing hash(1) carrying AniDB metadata for
    /// [`SERIES`], then each `(user, pref)` written. Lets a test put a user
    /// at a specific commitment to the now-playing series.
    fn committed_state(prefs: &[(&str, SeriesWatchState)]) -> CrdtState {
        let mut state = playing_state();
        state.set_anidb_metadata(
            SERVER,
            ts(3),
            hash(1),
            Some(AniDbMetadata {
                source: MetadataSource::AniDb,
                series_name: "Frieren".into(),
                series_id: Some(SERIES),
                episode_number: Some("1".into()),
            }),
        );
        let entry = link_series(&mut state, ts(3), SERIES);
        for (i, (user, pref)) in prefs.iter().enumerate() {
            state.set_series_preference(
                SERVER,
                ts(10 + i as u64),
                UserId::new(*user),
                entry,
                *pref,
                None,
            );
        }
        state
    }

    /// The complete finite gating matrix promised by testing-strategy.md:
    /// role x presence x outage grace x commitment x manual override x
    /// file state. Keeping
    /// the truth table in one test makes omissions visible and replaces a
    /// collection of overlapping one-axis examples.
    #[test]
    fn gating_matrix_matches_the_playback_rules() {
        let roles = [Role::Interactive, Role::Seeder];
        let presences = [Presence::Present, Presence::Lost, Presence::Departed];
        // The server only sets a grace window on an absent peer; a stray
        // one on a present peer must be inert.
        let graces = [None, Some(1_000)];
        let preferences = [
            None,
            Some(SeriesWatchState::Watching),
            Some(SeriesWatchState::Maybe),
            Some(SeriesWatchState::NotWatching),
        ];
        let manuals = [
            None,
            Some(ManualState::Paused),
            Some(ManualState::Away {
                set_by: UserId::new("setter"),
            }),
        ];
        let availabilities = [
            (None, None),
            (Some(FileAvailability::Ready), None),
            (
                Some(FileAvailability::Missing),
                Some(BlockReason::FileMissing),
            ),
            // The downloading split is the *holder's* judgment (only it
            // knows its chunk bitmap and player position): Downloading
            // always blocks, DownloadingPlayable never does — regardless
            // of the display-only progress figure.
            (
                Some(FileAvailability::Downloading {
                    progress_bps: 9_900,
                }),
                Some(BlockReason::Downloading),
            ),
            (
                Some(FileAvailability::DownloadingPlayable { progress_bps: 500 }),
                None,
            ),
        ];

        for role in roles {
            for presence in presences.into_iter().flat_map(|p| graces.map(|g| (p, g))) {
                let (presence, grace_until) = presence;
                for preference in preferences {
                    for manual in &manuals {
                        for (availability, file_reason) in availabilities {
                            let prefs: Vec<_> =
                                preference.into_iter().map(|pref| ("kim", pref)).collect();
                            let mut state = committed_state(&prefs);
                            if let Some(manual) = manual {
                                state.set_manual_override(
                                    SERVER,
                                    ts(20),
                                    UserId::new("kim"),
                                    Some(manual.clone()),
                                );
                            }
                            if let Some(availability) = availability {
                                state.set_file_availability(
                                    SERVER,
                                    ts(21),
                                    UserId::new("kim"),
                                    hash(1),
                                    availability,
                                );
                            }

                            let effective = preference.unwrap_or(SeriesWatchState::Maybe);
                            let expected = if role == Role::Seeder
                                || (presence != Presence::Present && grace_until.is_some())
                                || matches!(manual, Some(ManualState::Away { .. }))
                                || effective == SeriesWatchState::NotWatching
                            {
                                None
                            } else {
                                match (effective, presence) {
                                    (
                                        SeriesWatchState::Maybe,
                                        Presence::Lost | Presence::Departed,
                                    ) => None,
                                    (
                                        SeriesWatchState::Watching,
                                        Presence::Lost | Presence::Departed,
                                    ) => Some(BlockReason::CommittedAbsent),
                                    (_, Presence::Present) => {
                                        if matches!(manual, Some(ManualState::Paused)) {
                                            Some(BlockReason::Paused)
                                        } else {
                                            file_reason
                                        }
                                    }
                                    (SeriesWatchState::NotWatching, _) => None,
                                }
                            };

                            let kim = PeerInfo {
                                grace_until,
                                ..peer("kim", role, presence)
                            };
                            let blockers = playback_blockers(&state.view(), &[kim]);
                            let actual = blockers.first().map(|blocker| blocker.reason);
                            assert_eq!(
                                actual, expected,
                                "role={role:?}, presence={presence:?}, grace={grace_until:?}, preference={preference:?}, manual={manual:?}, availability={availability:?}"
                            );
                            assert!(blockers.len() <= 1);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn committed_user_in_outage_grace_does_not_block() {
        // The point of the window: a committed (Watching) user whose
        // connection drops mid-play no longer stops the video at once.
        let state = committed_state(&[("kim", SeriesWatchState::Watching)]);
        let view = state.view();
        for presence in [Presence::Lost, Presence::Departed] {
            assert!(playback_active(
                &view,
                &[present("ben"), in_grace("kim", presence, 5)]
            ));
            // Without the window the committed-absent block is back.
            assert_eq!(
                playback_blockers(&view, &[peer("kim", Role::Interactive, presence)])
                    .first()
                    .map(|b| b.reason),
                Some(BlockReason::CommittedAbsent)
            );
        }
    }

    #[test]
    fn rejoin_laggard_is_the_furthest_behind_loaded_peer_within_the_window() {
        use crate::types::PlaybackPosition;
        let mut state = playing_state();
        let mut t = 10;
        let mut put =
            |state: &mut CrdtState, who: &str, avail: FileAvailability, file: u8, at: u64| {
                t += 1;
                state.set_file_availability(SERVER, ts(t), UserId::new(who), hash(1), avail);
                state.set_playback_position(
                    SERVER,
                    ts(t),
                    UserId::new(who),
                    PlaybackPosition {
                        position_millis: at,
                        timestamp: ts(t),
                        file: hash(file),
                    },
                );
            };
        let ready = FileAvailability::Ready;
        put(&mut state, "front", ready, 1, 500_000);
        put(&mut state, "kim", ready, 1, 470_000);
        put(
            &mut state,
            "dl",
            FileAvailability::DownloadingPlayable {
                progress_bps: 4_000,
            },
            1,
            460_000,
        );
        // Not candidates: beyond the window behind the front (stale), on
        // another file's tag, missing the file, absent, a seeder.
        put(&mut state, "stale", ready, 1, 100_000);
        put(&mut state, "prev", ready, 2, 1_000);
        put(&mut state, "missing", FileAvailability::Missing, 1, 2_000);
        put(&mut state, "gone", ready, 1, 3_000);
        put(&mut state, "nas", ready, 1, 4_000);
        let peers = [
            present("front"),
            present("kim"),
            present("dl"),
            present("stale"),
            present("prev"),
            present("missing"),
            peer("gone", Role::Interactive, Presence::Lost),
            peer("nas", Role::Seeder, Presence::Present),
        ];
        let view = state.view();
        let (user, pos) = rejoin_laggard(&view, &peers).unwrap();
        assert_eq!((user, pos.position_millis), (UserId::new("dl"), 460_000));
        // Exactly the window behind the front still counts.
        put(&mut state, "edge", ready, 1, 500_000 - OUTAGE_GRACE_MILLIS);
        let mut with_edge = peers.to_vec();
        with_edge.push(present("edge"));
        let (user, _) = rejoin_laggard(&state.view(), &with_edge).unwrap();
        assert_eq!(user, UserId::new("edge"));
        // Nobody loaded: no laggard.
        assert_eq!(rejoin_laggard(&view, &[present("prev")]), None);
    }

    #[test]
    fn outage_grace_is_the_soonest_ending_absent_window() {
        assert_eq!(outage_grace(&[present("ben")]), None);
        let peers = [
            present("ben"),
            in_grace("kim", Presence::Lost, 9_000),
            in_grace("nero", Presence::Departed, 7_000),
            // Inert: a present peer's or a seeder's stray grace.
            PeerInfo {
                grace_until: Some(1),
                ..present("amy")
            },
            PeerInfo {
                grace_until: Some(2),
                ..peer("nas", Role::Seeder, Presence::Lost)
            },
        ];
        assert_eq!(
            outage_grace(&peers),
            Some(OutageGrace {
                user: UserId::new("nero"),
                until: 7_000
            })
        );
    }

    /// Unlinked mirror of [`committed_state`]: the same commitments, but
    /// the series has no AniDB id at all — the file's fallback-derived
    /// name resolves to an unlinked List entry through `local_aliases`
    /// (design.md, Series Identity: linking is enrichment only, never a
    /// prerequisite for commitment or gating).
    fn committed_state_unlinked(prefs: &[(&str, SeriesWatchState)]) -> CrdtState {
        let mut state = playing_state();
        state.set_anidb_metadata(
            SERVER,
            ts(3),
            hash(1),
            Some(AniDbMetadata {
                source: MetadataSource::FilenameDerived,
                series_name: "Obscure Doujin Show".into(),
                series_id: None,
                episode_number: None,
            }),
        );
        let id = ListEntryId(0xDE55);
        state.put_list_entry(
            SERVER,
            ts(3),
            id,
            SeriesListEntry {
                name: "The Obscure Show".into(),
                nero_name: None,
                genre: None,
                notes: Vec::new(),
                recommender: None,
                status: ListStatus::Active,
                status_note: None,
                source: None,
                watchers: Default::default(),
                anidb_series_id: None,
                local_aliases: ["Obscure Doujin Show".into()].into_iter().collect(),
                manual_files: Default::default(),
                anidb_unavailable: false,
            },
        );
        for (i, (user, pref)) in prefs.iter().enumerate() {
            state.set_series_preference(
                SERVER,
                ts(10 + i as u64),
                UserId::new(*user),
                id,
                *pref,
                None,
            );
        }
        state
    }

    #[test]
    fn user_state_defaults_to_maybe() {
        // No preference, no metadata — the opportunistic default.
        let view = playing_state().view();
        assert_eq!(
            user_state(&view, &UserId::new("kim")),
            DerivedUserState::Maybe
        );
    }

    #[test]
    fn absent_committed_user_blocks() {
        // A committed (Watching) user gates across absence — identically
        // whether the series is AniDB-linked or an unlinked List entry
        // (plan.md Phase 19 milestone: commitment keys on the entry,
        // never its link).
        let watching = [("baughn", SeriesWatchState::Watching)];
        for (label, state) in [
            ("linked", committed_state(&watching)),
            ("unlinked", committed_state_unlinked(&watching)),
        ] {
            let view = state.view();
            for presence in [Presence::Lost, Presence::Departed] {
                let peers = [present("kim"), peer("baughn", Role::Interactive, presence)];
                assert_eq!(
                    playback_blockers(&view, &peers),
                    vec![Blocker {
                        user: UserId::new("baughn"),
                        reason: BlockReason::CommittedAbsent,
                    }],
                    "committed absent ({presence:?}, {label}) must block"
                );
                assert!(!playback_active(&view, &peers));
            }
        }
    }

    /// The rest of the linked/unlinked parity promised by plan.md Phase
    /// 19: on an unlinked entry, NotWatching never blocks (even with a
    /// Missing file), a present committed user still gates on file
    /// state, and the derived user states match the linked ones.
    #[test]
    fn unlinked_entry_gates_like_a_linked_one() {
        // NotWatching + Missing file: never blocks.
        let mut state = committed_state_unlinked(&[("kim", SeriesWatchState::NotWatching)]);
        state.set_file_availability(
            SERVER,
            ts(20),
            UserId::new("kim"),
            hash(1),
            FileAvailability::Missing,
        );
        let view = state.view();
        assert_eq!(
            user_state(&view, &UserId::new("kim")),
            DerivedUserState::NotWatching
        );
        assert!(playback_active(&view, &[present("kim"), present("baughn")]));

        // Present committed user with a Missing file: blocks on the file.
        let mut state = committed_state_unlinked(&[("baughn", SeriesWatchState::Watching)]);
        assert_eq!(
            user_state(&state.view(), &UserId::new("baughn")),
            DerivedUserState::Ready
        );
        state.set_file_availability(
            SERVER,
            ts(20),
            UserId::new("baughn"),
            hash(1),
            FileAvailability::Missing,
        );
        assert_eq!(
            playback_blockers(&state.view(), &[present("baughn")]),
            vec![Blocker {
                user: UserId::new("baughn"),
                reason: BlockReason::FileMissing,
            }],
        );
    }

    #[test]
    fn acknowledging_a_committed_absent_user_unblocks_the_current_file() {
        let mut state = committed_state(&[("baughn", SeriesWatchState::Watching)]);
        let peers = [
            present("kim"),
            peer("baughn", Role::Interactive, Presence::Departed),
        ];
        assert!(!playback_active(&state.view(), &peers));

        state.acknowledge_absent(hash(1), UserId::new("baughn"));
        let view = state.view();
        assert!(playback_blockers(&view, &peers).is_empty());
        assert!(playback_active(&view, &peers));
    }

    #[test]
    fn acknowledge_is_scoped_to_the_now_playing_file() {
        // An acknowledge for a *different* file does not unblock now-playing.
        let mut state = committed_state(&[("baughn", SeriesWatchState::Watching)]);
        state.acknowledge_absent(hash(2), UserId::new("baughn"));
        let peers = [
            present("kim"),
            peer("baughn", Role::Interactive, Presence::Departed),
        ];
        assert_eq!(
            playback_blockers(&state.view(), &peers),
            vec![Blocker {
                user: UserId::new("baughn"),
                reason: BlockReason::CommittedAbsent,
            }]
        );
    }

    #[test]
    fn away_excuses_a_committed_absent_user() {
        // The per-user escape: marking the committed-absent user Away also
        // clears the block (does not block at any presence).
        let mut state = committed_state(&[("baughn", SeriesWatchState::Watching)]);
        state.set_manual_override(
            SERVER,
            ts(20),
            UserId::new("baughn"),
            Some(ManualState::Away {
                set_by: UserId::new("kim"),
            }),
        );
        let peers = [
            present("kim"),
            peer("baughn", Role::Interactive, Presence::Departed),
        ];
        assert!(playback_active(&state.view(), &peers));
    }

    #[test]
    fn departed_user_is_removed_from_gating() {
        // A departed user who was Paused no longer blocks — the intent
        // latch (forced Paused when the peer first became Lost) is what
        // keeps playback stopped, not their ordinary gating entry. The
        // later timeout promotion to Departed does not write it again.
        let mut state = playing_state();
        state.set_manual_override(SERVER, ts(3), UserId::new("kim"), Some(ManualState::Paused));
        let view = state.view();
        let peers = [
            present("baughn"),
            peer("kim", Role::Interactive, Presence::Departed),
        ];
        assert!(playback_blockers(&view, &peers).is_empty());
        assert!(playback_active(&view, &peers));
    }

    #[test]
    fn users_absent_from_the_peer_list_are_ignored() {
        // CRDT state for a user with no peer entry (long gone): no gate.
        let mut state = playing_state();
        state.set_manual_override(
            SERVER,
            ts(3),
            UserId::new("ghost"),
            Some(ManualState::Paused),
        );
        assert!(playback_active(&state.view(), &[present("kim")]));
    }

    const DAY_MILLIS: u64 = 24 * 60 * 60 * 1000;

    fn known(name: &str, last_seen: u64) -> KnownUser {
        KnownUser {
            username: UserId::new(name),
            last_seen,
        }
    }

    #[test]
    fn known_offline_committed_user_still_blocks() {
        // Regression (2026-07-18): a committed user who hadn't connected
        // since a server restart had no peer entry — only a known_offline
        // row — and gating ignored them entirely, so an unpause played
        // past their commitment. Merged in, they must block like any
        // committed-absent peer.
        let state = committed_state(&[("baughn", SeriesWatchState::Watching)]);
        let now = 10 * DAY_MILLIS;
        let peers = merge_known_offline(
            &[present("kim")],
            &[known("baughn", now - 3 * DAY_MILLIS)],
            now,
        );
        let view = state.view();
        assert_eq!(
            playback_blockers(&view, &peers),
            vec![Blocker {
                user: UserId::new("baughn"),
                reason: BlockReason::CommittedAbsent,
            }]
        );
        assert!(!playback_active(&view, &peers));
    }

    #[test]
    fn known_offline_gating_ages_out_after_a_week() {
        let state = committed_state(&[("baughn", SeriesWatchState::Watching)]);
        let now = 10 * DAY_MILLIS + KNOWN_OFFLINE_GATING_HORIZON_MILLIS;
        let peers = merge_known_offline(
            &[present("kim")],
            &[known("baughn", 10 * DAY_MILLIS - 1)],
            now,
        );
        assert!(peers.iter().all(|p| p.username != UserId::new("baughn")));
        assert!(playback_active(&state.view(), &peers));
    }

    #[test]
    fn known_offline_never_shadows_a_real_peer_entry() {
        // The server's known_offline also lists Lost/Departed peers (they
        // still hold a registry entry); the real entry must win.
        let real = peer("baughn", Role::Interactive, Presence::Lost);
        let peers = merge_known_offline(
            std::slice::from_ref(&real),
            &[known("baughn", DAY_MILLIS)],
            DAY_MILLIS,
        );
        assert_eq!(peers, vec![real]);
    }

    #[test]
    fn known_offline_maybe_user_does_not_block() {
        // No preference for the now-playing series: the synthesized
        // Departed entry derives Maybe, and an absent Maybe never blocks.
        let state = committed_state(&[]);
        let peers = merge_known_offline(
            &[present("kim")],
            &[known("baughn", DAY_MILLIS)],
            DAY_MILLIS,
        );
        assert!(
            peers
                .iter()
                .any(|p| p.username == UserId::new("baughn") && p.presence == Presence::Departed)
        );
        assert!(playback_active(&state.view(), &peers));
    }

    mod saved_position_props {
        use super::*;
        use crate::playlist::NewPlaylistEntry;
        use crate::types::PlaybackPosition;
        use proptest::prelude::*;
        use std::num::NonZeroU64;

        /// One candidate user: role, presence, availability for the file,
        /// whether their sample is tagged with the file, and its position.
        #[derive(Clone, Debug)]
        struct Candidate {
            seeder: bool,
            presence: Presence,
            availability: Option<FileAvailability>,
            tagged: bool,
            millis: u64,
        }

        /// Half the candidates are loaded outright, so samples of several
        /// loaded users (where the median differs from the max) are common.
        fn arb_candidate() -> impl Strategy<Value = Candidate> {
            prop_oneof![
                (0u64..2_000_000).prop_map(|millis| Candidate {
                    seeder: false,
                    presence: Presence::Present,
                    availability: Some(FileAvailability::Ready),
                    tagged: true,
                    millis,
                }),
                arb_any_candidate(),
            ]
        }

        fn arb_any_candidate() -> impl Strategy<Value = Candidate> {
            (
                any::<bool>(),
                prop_oneof![
                    Just(Presence::Present),
                    Just(Presence::Lost),
                    Just(Presence::Departed)
                ],
                prop_oneof![
                    Just(None),
                    Just(Some(FileAvailability::Ready)),
                    Just(Some(FileAvailability::Missing)),
                    Just(Some(FileAvailability::DownloadingPlayable {
                        progress_bps: 5000
                    })),
                ],
                any::<bool>(),
                0u64..2_000_000,
            )
                .prop_map(|(seeder, presence, availability, tagged, millis)| {
                    Candidate {
                        seeder,
                        presence,
                        availability,
                        tagged,
                        millis,
                    }
                })
        }

        fn build(
            candidates: &[Candidate],
            duration: Option<u64>,
        ) -> (StateView, Vec<PeerInfo>, Ed2kHash) {
            let file = hash(1);
            let mut state = CrdtState::new();
            state.push_playlist_entry(
                SERVER,
                ts(1),
                NewPlaylistEntry {
                    hash: file,
                    added_by: UserId::new("adder"),
                    filename: "ep.mkv".into(),
                    size_bytes: 1,
                    duration_millis: duration.and_then(NonZeroU64::new),
                },
            );
            let mut peers = Vec::new();
            for (i, c) in candidates.iter().enumerate() {
                let name = format!("u{i}");
                let user = UserId::new(&name);
                let role = if c.seeder {
                    Role::Seeder
                } else {
                    Role::Interactive
                };
                peers.push(peer(&name, role, c.presence));
                if let Some(a) = c.availability {
                    state.set_file_availability(
                        ActorId(i as u128 + 10),
                        ts(2),
                        user.clone(),
                        file,
                        a,
                    );
                }
                state.set_playback_position(
                    ActorId(i as u128 + 10),
                    ts(3),
                    user,
                    PlaybackPosition {
                        position_millis: c.millis,
                        timestamp: ts(3),
                        file: if c.tagged { file } else { hash(2) },
                    },
                );
            }
            (state.view(), peers, file)
        }

        fn loaded(c: &Candidate) -> bool {
            !c.seeder
                && c.presence == Presence::Present
                && c.tagged
                && matches!(
                    c.availability,
                    Some(FileAvailability::Ready | FileAvailability::DownloadingPlayable { .. })
                )
        }

        /// The textbook median of a non-empty sample.
        fn reference_median(mut xs: Vec<u64>) -> u64 {
            xs.sort();
            let n = xs.len();
            if n % 2 == 1 {
                xs[n / 2]
            } else {
                (xs[n / 2 - 1] + xs[n / 2]) / 2
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(crate::test_support::proptest_cases(256)))]

            /// Only loaded users count; the result is their median, or 0
            /// at or past the watched fraction; nobody loaded is `None`.
            #[test]
            fn saved_position_is_the_loaded_median_or_zero_when_watched(
                candidates in proptest::collection::vec(arb_candidate(), 0..9),
                duration in proptest::option::of(1u64..2_000_000),
            ) {
                let (view, peers, file) = build(&candidates, duration);
                let got = saved_position(&view, &peers, file);
                let sample: Vec<u64> =
                    candidates.iter().filter(|c| loaded(c)).map(|c| c.millis).collect();
                if sample.is_empty() {
                    prop_assert_eq!(got, None);
                } else {
                    let median = reference_median(sample);
                    let watched = duration
                        .is_some_and(|d| median as f64 >= WATCHED_FRACTION * d as f64);
                    prop_assert_eq!(got, Some(if watched { 0 } else { median }));
                }
            }
        }
    }
}
