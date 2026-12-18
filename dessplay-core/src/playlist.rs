//! Playlist ordering on top of `crdts::Identifier` dense positions, plus
//! the one-time server migration collapsing legacy standalone files into
//! series entries.
//!
//! Entries live in the playlist map keyed by [`PlaylistEntryId`] (either
//! a standalone [`Ed2kHash`] file or a [`SeriesPlaylistId`] series entry);
//! display order is the LWW-resolved entries sorted by `(position, id)`.
//! Adding and moving compute a fresh `Identifier` between the relevant
//! neighbors. The underlying rationals are kept from growing without bound
//! by the server's daily compaction, which rebuilds the playlist from its
//! resolved order with flat `0, 1, 2, ...` identifiers
//! (see [`crate::compact::rebuild`]).

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use crdts::Identifier;

use crate::franchise;
use crate::series_order::{self, CatalogEpisodeIndex};
use crate::state::{CrdtOp, CrdtState};
use crate::types::{
    ActorId, AniDbSeriesId, Ed2kHash, EpisodeKey, FileCatalogEntry, NowPlaying, PlaylistEntryId,
    PlaylistEntryKind, PlaylistEntryState, SeriesCursor, SeriesPlaylistId, SharedTimestamp, UserId,
};

/// A resolved playlist entry (either a standalone file or a series entry).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlaylistEntry {
    /// The entry's stable key (`File(hash)` or `Series(id)`).
    pub id: PlaylistEntryId,
    /// The LWW-winning structural entry state.
    pub state: PlaylistEntryState,
}

impl PlaylistEntry {
    /// The file hash, if this is a standalone `File` entry.
    pub fn hash(&self) -> Option<Ed2kHash> {
        self.id.as_file()
    }

    /// The series playlist id, if this is a `Series` entry.
    pub fn series_id(&self) -> Option<SeriesPlaylistId> {
        self.id.as_series()
    }
}

/// Everything the adder knows about a new standalone file entry except its
/// position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPlaylistEntry {
    /// The file's id.
    pub hash: Ed2kHash,
    /// Who is adding it.
    pub added_by: UserId,
    /// Original filename.
    pub filename: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Duration if known (never zero — see [`PlaylistEntryKind::File`]).
    pub duration_millis: Option<NonZeroU64>,
}

impl CrdtState {
    /// The playlist in display order: LWW winners sorted by `(position,
    /// id)`.
    pub fn playlist_entries(&self) -> Vec<PlaylistEntry> {
        let mut entries: Vec<PlaylistEntry> = self
            .playlist
            .iter_entries()
            .filter_map(|(id, reg)| {
                // Outer None: never written. Inner None: tombstoned.
                crate::lww::resolve_value(reg)
                    .flatten()
                    .map(|state| PlaylistEntry { id: *id, state })
            })
            .collect();
        entries.sort_by(|a, b| {
            a.state
                .position
                .cmp(&b.state.position)
                .then_with(|| a.id.cmp(&b.id))
        });
        entries
    }

    /// Add a standalone file after `anchor` (`None` = at the front).
    /// Appending means passing the last entry's id. If `anchor` is absent
    /// from the playlist, the entry lands at the end.
    pub fn add_playlist_entry_after(
        &mut self,
        actor: ActorId,
        ts: SharedTimestamp,
        anchor: Option<&PlaylistEntryId>,
        new: NewPlaylistEntry,
    ) -> CrdtOp {
        let id = PlaylistEntryId::File(new.hash);
        let position = self.position_after(anchor, &id, actor);
        let entry = PlaylistEntryState {
            position,
            added_by: new.added_by,
            kind: PlaylistEntryKind::File {
                filename: new.filename,
                size_bytes: new.size_bytes,
                duration_millis: new.duration_millis,
            },
        };
        self.set_playlist_entry(actor, ts, id, entry)
    }

    /// Append a standalone file at the end of the playlist.
    pub fn push_playlist_entry(
        &mut self,
        actor: ActorId,
        ts: SharedTimestamp,
        new: NewPlaylistEntry,
    ) -> CrdtOp {
        let anchor = self.playlist_entries().last().map(|entry| entry.id);
        self.add_playlist_entry_after(actor, ts, anchor.as_ref(), new)
    }

    /// Add a series structural entry after `anchor` (`None` = at the
    /// front). Callers should write `series_cursor` and `series_count`
    /// first (or use [`Self::add_series_after`]).
    pub fn add_series_entry_after(
        &mut self,
        actor: ActorId,
        ts: SharedTimestamp,
        anchor: Option<&PlaylistEntryId>,
        id: SeriesPlaylistId,
        added_by: UserId,
        anchor_series: AniDbSeriesId,
    ) -> CrdtOp {
        let entry_id = PlaylistEntryId::Series(id);
        let position = self.position_after(anchor, &entry_id, actor);
        let entry = PlaylistEntryState {
            position,
            added_by,
            kind: PlaylistEntryKind::Series { anchor_series },
        };
        self.set_playlist_entry(actor, ts, entry_id, entry)
    }

    /// Append a series structural entry at the end of the playlist.
    pub fn push_series_entry(
        &mut self,
        actor: ActorId,
        ts: SharedTimestamp,
        id: SeriesPlaylistId,
        added_by: UserId,
        anchor_series: AniDbSeriesId,
    ) -> CrdtOp {
        let anchor = self.playlist_entries().last().map(|entry| entry.id);
        self.add_series_entry_after(actor, ts, anchor.as_ref(), id, added_by, anchor_series)
    }

    /// Add a complete series entry (cursor, count, then structural row in
    /// FIFO order so peers see cursor and count before the row appears).
    #[allow(clippy::too_many_arguments)]
    pub fn add_series_after(
        &mut self,
        actor: ActorId,
        mut stamp: impl FnMut() -> SharedTimestamp,
        anchor: Option<&PlaylistEntryId>,
        id: SeriesPlaylistId,
        added_by: UserId,
        cursor: SeriesCursor,
        count: u16,
    ) -> [CrdtOp; 3] {
        let anchor_series = cursor.season;
        let op_cursor = self.set_series_cursor(actor, stamp(), id, cursor);
        let op_count = self.set_series_count(actor, stamp(), id, count);
        let op_row =
            self.add_series_entry_after(actor, stamp(), anchor, id, added_by, anchor_series);
        [op_cursor, op_count, op_row]
    }

    /// Move an existing entry (file or series) to sit after `anchor`
    /// (`None` = to the front). Returns `None` if the entry doesn't exist
    /// or `anchor` is the entry itself.
    pub fn move_playlist_entry_after(
        &mut self,
        actor: ActorId,
        ts: SharedTimestamp,
        id: PlaylistEntryId,
        anchor: Option<&PlaylistEntryId>,
    ) -> Option<CrdtOp> {
        if anchor == Some(&id) {
            return None;
        }
        let mut state = self
            .playlist_entries()
            .into_iter()
            .find(|entry| entry.id == id)?
            .state;
        state.position = self.position_after(anchor, &id, actor);
        Some(self.set_playlist_entry(actor, ts, id, state))
    }

    /// Reassign fresh, small identifiers to every entry, preserving
    /// order. Run by the server at compaction.
    pub fn rebalance_playlist(&mut self, actor: ActorId, ts: SharedTimestamp) -> Vec<CrdtOp> {
        let entries = self.playlist_entries();
        let mut ops = Vec::with_capacity(entries.len());
        let mut prev: Option<Identifier<ActorId>> = None;
        for mut entry in entries {
            // between(prev, None) yields a single-level identifier one
            // above prev, so the sequence is 0, 1, 2, ...
            let fresh = Identifier::between(prev.as_ref(), None, actor);
            prev = Some(fresh.clone());
            entry.state.position = fresh;
            ops.push(self.set_playlist_entry(actor, ts, entry.id, entry.state));
        }
        ops
    }

    /// Compute a position after `anchor`, before whatever currently
    /// follows it — ignoring `moving` (the entry being repositioned).
    /// `anchor: None` means the front; a missing anchor means the end.
    pub(crate) fn position_after(
        &self,
        anchor: Option<&PlaylistEntryId>,
        moving: &PlaylistEntryId,
        actor: ActorId,
    ) -> Identifier<ActorId> {
        let entries: Vec<PlaylistEntry> = self
            .playlist_entries()
            .into_iter()
            .filter(|entry| entry.id != *moving)
            .collect();

        let anchor_index = match anchor {
            None => None,
            Some(id) => match entries.iter().position(|entry| entry.id == *id) {
                Some(index) => Some(index),
                // Anchor vanished (concurrent remove): append at the end.
                None => entries.len().checked_sub(1),
            },
        };

        let low = anchor_index.and_then(|i| entries.get(i));
        let high = match anchor_index {
            None => entries.first(),
            Some(i) => entries.get(i + 1),
        };
        Identifier::between(
            low.map(|entry| &entry.state.position),
            high.map(|entry| &entry.state.position),
            actor,
        )
    }
}

// ---- One-time server migration: collapse legacy files -> Series ------

/// Deterministically derive a [`SeriesPlaylistId`] for a franchise root
/// during the one-time server collapse migration.
pub fn derive_migrated_series_id(franchise_root: AniDbSeriesId) -> SeriesPlaylistId {
    use digest::Digest;
    let mut hasher = md4::Md4::new();
    hasher.update(b"dessplay:migrate:series-v16:");
    hasher.update(franchise_root.0.to_le_bytes());
    SeriesPlaylistId::from_bytes(hasher.finalize().into())
}

/// One-time server migration collapsing AniDB-linked standalone `File`
/// entries in `state.playlist` into franchise-level `Series` entries.
///
/// Rules:
/// - Unlinked / metadata-less files stay untouched as `File(hash)`.
/// - Standalone files whose `anidb_metadata` carries `series_id: Some(aid)`
///   group by their franchise component root (`franchise::series_components`).
/// - Franchises that already have a live `Series` entry are skipped
///   (making the helper idempotent).
/// - Every collapsed file's `file_catalog` and `file_duration` are
///   backfilled if missing so tombstoning the legacy `File` rows never
///   loses filenames, sizes, or durations.
/// - All `CrdtState::watched` flags stay untouched.
/// - Per franchise group `G` (in original playlist order):
///   1. If `now_playing` is in `G`: place at `now_playing`'s position,
///      point cursor at `now_playing`, set `N` = distinct episodes at-or-
///      after `now_playing` that are unwatched (plus `now_playing`, `>= 1`),
///      and update `now_playing` to `NowPlaying::series(series_id, now_hash)`.
///   2. Else if `G` has any unwatched entry: place at the first unwatched
///      entry's position, point cursor at it, set `N` = count of distinct
///      unwatched episodes in `G` (`>= 1`).
///   3. Else (all entries in `G` were watched): place at the last entry's
///      position, find the furthest-progressed entry in `G` (preferring
///      auto-advanceable regular/`S` episodes, ranked by `(season_tree_rank,
///      EpisodeKey, playlist_idx)`), advance its cursor by one episode via
///      [`series_order::advance_series_cursor`], and set **`N = 0`** so
///      old watched shows don't trigger a surprise download storm.
pub fn collapse_files_to_series(
    state: &mut CrdtState,
    actor: ActorId,
    mut stamp: impl FnMut() -> SharedTimestamp,
) -> Vec<CrdtOp> {
    struct FileRow {
        playlist_idx: usize,
        hash: Ed2kHash,
        aid: AniDbSeriesId,
        ep_key: Option<EpisodeKey>,
        position: Identifier<ActorId>,
        added_by: UserId,
        filename: String,
        size_bytes: u64,
        duration_millis: Option<NonZeroU64>,
        watched: bool,
    }

    let initial_view = state.view();
    let components = franchise::series_components(&initial_view);
    let root_of = |aid: AniDbSeriesId| components.get(&aid).copied().unwrap_or(aid);

    // Franchises already represented by a live Series entry: skip them.
    let mut existing_roots: BTreeSet<AniDbSeriesId> = BTreeSet::new();
    for entry in &initial_view.playlist {
        if let PlaylistEntryId::Series(id) = entry.id {
            let aid =
                initial_view
                    .series_cursor_of(id)
                    .map(|c| c.season)
                    .or(match entry.state.kind {
                        PlaylistEntryKind::Series { anchor_series } => Some(anchor_series),
                        PlaylistEntryKind::File { .. } => None,
                    });
            if let Some(aid) = aid {
                existing_roots.insert(root_of(aid));
            }
        }
    }

    // Group AniDB-linked standalone File entries by franchise root.
    let mut groups: BTreeMap<AniDbSeriesId, Vec<FileRow>> = BTreeMap::new();
    for (playlist_idx, entry) in initial_view.playlist.iter().enumerate() {
        let (
            PlaylistEntryId::File(hash),
            PlaylistEntryKind::File {
                filename,
                size_bytes,
                duration_millis,
            },
        ) = (entry.id, &entry.state.kind)
        else {
            continue;
        };
        let Some(Some(meta)) = initial_view.anidb_metadata.get(&hash) else {
            continue;
        };
        let Some(aid) = meta.series_id else {
            continue;
        };
        let root = root_of(aid);
        if existing_roots.contains(&root) {
            continue;
        }
        groups.entry(root).or_default().push(FileRow {
            playlist_idx,
            hash,
            aid,
            ep_key: EpisodeKey::from_anidb_epno(meta.episode_number.as_deref()),
            position: entry.state.position.clone(),
            added_by: entry.state.added_by.clone(),
            filename: filename.clone(),
            size_bytes: *size_bytes,
            duration_millis: *duration_millis,
            watched: initial_view.watched.get(&hash).copied().unwrap_or(false),
        });
    }

    if groups.is_empty() {
        return Vec::new();
    }

    let mut ops = Vec::new();

    // First backfill missing file_catalog and file_duration rows for all
    // files about to be collapsed so the catalog index sees every one.
    for rows in groups.values() {
        for row in rows {
            if !initial_view.file_catalog.contains_key(&row.hash) {
                ops.push(state.set_file_catalog(
                    actor,
                    stamp(),
                    row.hash,
                    FileCatalogEntry {
                        filename: row.filename.clone(),
                        size_bytes: row.size_bytes,
                        duration_millis: row.duration_millis,
                    },
                ));
            }
            if let Some(dur) = row.duration_millis
                && !initial_view.file_duration.contains_key(&row.hash)
            {
                ops.push(state.set_file_duration(actor, stamp(), row.hash, dur));
            }
        }
    }

    let view = state.view();
    let index = CatalogEpisodeIndex::build(&view);
    let all_franchises = franchise::franchises(&view);
    let mut season_ranks: BTreeMap<AniDbSeriesId, usize> = BTreeMap::new();
    for f in &all_franchises {
        for (rank, (aid, _depth)) in series_order::season_tree(&view, f).into_iter().enumerate() {
            season_ranks.insert(aid, rank);
        }
    }

    let count_distinct = |iter: &[&FileRow]| -> u16 {
        let mut keys: BTreeSet<(AniDbSeriesId, Option<EpisodeKey>, Option<Ed2kHash>)> =
            BTreeSet::new();
        for row in iter {
            let unique_hash = row.ep_key.is_none().then_some(row.hash);
            keys.insert((row.aid, row.ep_key, unique_hash));
        }
        u16::try_from(keys.len()).unwrap_or(u16::MAX).max(1)
    };

    let now_playing_file = view
        .now_playing_pair()
        .filter(|np| matches!(np.entry, PlaylistEntryId::File(_)))
        .map(|np| np.file);

    for (root, rows) in groups {
        let series_id = derive_migrated_series_id(root);

        let now_idx_in_group =
            now_playing_file.and_then(|np_h| rows.iter().position(|r| r.hash == np_h));

        let (position, added_by, cursor, count, update_now_playing) =
            if let Some(idx) = now_idx_in_group {
                let anchor = &rows[idx];
                let queued: Vec<&FileRow> = rows[idx..]
                    .iter()
                    .enumerate()
                    .filter(|(offset, r)| *offset == 0 || !r.watched)
                    .map(|(_, r)| r)
                    .collect();
                let count = count_distinct(&queued);
                let cursor = SeriesCursor {
                    season: anchor.aid,
                    episode: anchor.ep_key,
                    selected_file: Some(anchor.hash),
                    reference_filename: Some(anchor.filename.clone()),
                };
                (
                    anchor.position.clone(),
                    anchor.added_by.clone(),
                    cursor,
                    count,
                    Some(anchor.hash),
                )
            } else if let Some(anchor) = rows.iter().find(|r| !r.watched) {
                let unwatched: Vec<&FileRow> = rows.iter().filter(|r| !r.watched).collect();
                let count = count_distinct(&unwatched);
                let cursor = SeriesCursor {
                    season: anchor.aid,
                    episode: anchor.ep_key,
                    selected_file: Some(anchor.hash),
                    reference_filename: Some(anchor.filename.clone()),
                };
                (
                    anchor.position.clone(),
                    anchor.added_by.clone(),
                    cursor,
                    count,
                    None,
                )
            } else {
                // Every entry in this franchise was watched.
                let Some(last_in_playlist) = rows.last() else {
                    continue;
                };
                let rank_of = |row: &FileRow| {
                    let s_rank = season_ranks
                        .get(&row.aid)
                        .copied()
                        .unwrap_or_else(|| franchise::season_ordinal(&view, row.aid) as usize);
                    let advanceable = row.ep_key.is_some_and(EpisodeKey::is_auto_advanceable);
                    (advanceable, s_rank, row.ep_key, row.playlist_idx)
                };
                let furthest = rows
                    .iter()
                    .max_by_key(|r| rank_of(r))
                    .unwrap_or(last_in_playlist);
                let base_cursor = SeriesCursor {
                    season: furthest.aid,
                    episode: furthest.ep_key,
                    selected_file: Some(furthest.hash),
                    reference_filename: Some(furthest.filename.clone()),
                };
                let next_cursor = series_order::advance_series_cursor(&view, &index, &base_cursor);
                (
                    last_in_playlist.position.clone(),
                    last_in_playlist.added_by.clone(),
                    next_cursor,
                    0u16,
                    None,
                )
            };

        let anchor_series = cursor.season;
        ops.push(state.set_series_cursor(actor, stamp(), series_id, cursor));
        ops.push(state.set_series_count(actor, stamp(), series_id, count));
        ops.push(state.set_playlist_entry(
            actor,
            stamp(),
            PlaylistEntryId::Series(series_id),
            PlaylistEntryState {
                position,
                added_by,
                kind: PlaylistEntryKind::Series { anchor_series },
            },
        ));
        if let Some(now_hash) = update_now_playing {
            ops.push(state.set_now_playing(
                actor,
                stamp(),
                Some(NowPlaying::series(series_id, now_hash)),
            ));
        }
        for row in rows {
            ops.push(state.remove_playlist_entry(actor, stamp(), PlaylistEntryId::File(row.hash)));
        }
    }

    ops
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    const ACTOR: ActorId = ActorId(1);

    fn ts(t: u64) -> SharedTimestamp {
        SharedTimestamp(t)
    }

    fn hash(i: u8) -> Ed2kHash {
        Ed2kHash([i; 16])
    }

    fn fid(i: u8) -> PlaylistEntryId {
        PlaylistEntryId::File(hash(i))
    }

    fn entry(i: u8) -> NewPlaylistEntry {
        NewPlaylistEntry {
            hash: hash(i),
            added_by: UserId::new("baughn"),
            filename: format!("ep{i}.mkv"),
            size_bytes: 1_000 * i as u64,
            duration_millis: NonZeroU64::new(1_440_000),
        }
    }

    fn order(state: &CrdtState) -> Vec<PlaylistEntryId> {
        state.playlist_entries().iter().map(|e| e.id).collect()
    }

    #[test]
    fn push_appends_in_order() {
        let mut state = CrdtState::new();
        let mut t = 0;
        for i in 1..=4 {
            t += 1;
            state.push_playlist_entry(ACTOR, ts(t), entry(i));
        }
        assert_eq!(order(&state), vec![fid(1), fid(2), fid(3), fid(4)]);
    }

    #[test]
    fn add_after_none_inserts_at_front() {
        let mut state = CrdtState::new();
        state.push_playlist_entry(ACTOR, ts(1), entry(1));
        state.push_playlist_entry(ACTOR, ts(2), entry(2));
        state.add_playlist_entry_after(ACTOR, ts(3), None, entry(3));
        assert_eq!(order(&state), vec![fid(3), fid(1), fid(2)]);
    }

    #[test]
    fn add_in_the_middle() {
        let mut state = CrdtState::new();
        state.push_playlist_entry(ACTOR, ts(1), entry(1));
        state.push_playlist_entry(ACTOR, ts(2), entry(2));
        state.add_playlist_entry_after(ACTOR, ts(3), Some(&fid(1)), entry(3));
        assert_eq!(order(&state), vec![fid(1), fid(3), fid(2)]);
    }

    #[test]
    fn add_after_missing_anchor_appends() {
        let mut state = CrdtState::new();
        state.push_playlist_entry(ACTOR, ts(1), entry(1));
        state.add_playlist_entry_after(ACTOR, ts(2), Some(&fid(9)), entry(2));
        assert_eq!(order(&state), vec![fid(1), fid(2)]);
    }

    #[test]
    fn move_to_front_and_middle() {
        let mut state = CrdtState::new();
        for i in 1..=3 {
            state.push_playlist_entry(ACTOR, ts(i as u64), entry(i));
        }
        state
            .move_playlist_entry_after(ACTOR, ts(4), fid(3), None)
            .unwrap();
        assert_eq!(order(&state), vec![fid(3), fid(1), fid(2)]);

        state
            .move_playlist_entry_after(ACTOR, ts(5), fid(3), Some(&fid(1)))
            .unwrap();
        assert_eq!(order(&state), vec![fid(1), fid(3), fid(2)]);
    }

    #[test]
    fn move_nonexistent_or_self_anchor_is_noop() {
        let mut state = CrdtState::new();
        state.push_playlist_entry(ACTOR, ts(1), entry(1));
        assert!(
            state
                .move_playlist_entry_after(ACTOR, ts(2), fid(9), None)
                .is_none()
        );
        assert!(
            state
                .move_playlist_entry_after(ACTOR, ts(2), fid(1), Some(&fid(1)))
                .is_none()
        );
    }

    #[test]
    fn remove_then_readd() {
        let mut state = CrdtState::new();
        state.push_playlist_entry(ACTOR, ts(1), entry(1));
        state.push_playlist_entry(ACTOR, ts(2), entry(2));
        state.remove_playlist_entry(ACTOR, ts(3), fid(1));
        assert_eq!(order(&state), vec![fid(2)]);
        state.push_playlist_entry(ACTOR, ts(3), entry(1));
        assert_eq!(order(&state), vec![fid(2), fid(1)]);
    }

    #[test]
    fn rebalance_preserves_order_with_flat_identifiers() {
        let mut state = CrdtState::new();
        for i in 1..=6 {
            state.add_playlist_entry_after(ACTOR, ts(i as u64), None, entry(i));
        }
        let before = order(&state);
        let ops = state.rebalance_playlist(ActorId::SERVER, ts(100));
        assert_eq!(ops.len(), 6);
        assert_eq!(order(&state), before);

        for entry in state.playlist_entries() {
            let rendered = format!("{}", entry.state.position);
            assert!(
                !rendered.contains(','),
                "expected single-level identifier, got {rendered}"
            );
        }

        let mut replica = CrdtState::new();
        replica.merge(state.clone());
        assert_eq!(order(&replica), before);
    }
}
