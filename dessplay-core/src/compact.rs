//! State compaction: rebuilding a [`CrdtState`] from its resolved view
//! under a single actor.
//!
//! This is the server's daily maintenance pass (docs/sync-state.md,
//! Compaction), kept here as a pure function so it can be property
//! tested: it must preserve the resolved view *exactly*, except for the
//! documented reductions (chat trimmed, lookup set cleared, playlist
//! positions rebalanced, tombstones purged).
//!
//! Rebuilding under one actor is also what keeps per-session actor
//! clocks from accumulating forever (see `ActorId::session`): the
//! fresh state's maps know only the rebuilding actor.

use std::collections::BTreeSet;

use crate::playlist::NewPlaylistEntry;
use crate::state::{CrdtState, StateView};
use crate::types::{
    ActorId, PlaylistEntryId, PlaylistEntryKind, SeriesPlaylistId, SharedTimestamp,
};

/// Rebuild `view` as a fresh state authored entirely by `actor`.
///
/// `stamp` supplies write timestamps; it must be monotonic and its
/// first value must exceed every timestamp in the source state (the
/// Lamport floor), or later writes from live clients could lose LWW
/// races against resurrected old values.
///
/// Reductions, by design:
/// - playlist tombstones are gone (the view never contained them) and
///   positions are rebalanced to small flat identifiers; live `Series`
///   entries with `series_count == 0` are retained (parked/paused shows
///   keep their slot);
/// - orphaned `series_cursor` and `series_count` entries for removed
///   `SeriesPlaylistId`s (not present in `view.playlist`) are dropped;
/// - watched flags resolving `false` are dropped (an absent entry
///   already resolves as unwatched everywhere); `true` flags are kept
///   for **all** files, on the playlist or not — they are the group's
///   durable watch record, and The List's unwatched-file detection
///   reads them. (Until 2026-08-17 off-playlist flags were dropped
///   wholesale, which resurrected every long-finished episode as
///   "unwatched" the day after it left the playlist.);
/// - chat keeps only the trailing `chat_keep` messages (archive the
///   full log first);
/// - the lookup-request set empties (clients re-request what still
///   matters);
/// - the acknowledged-absent set empties (per-file, session-scoped — a
///   stale acknowledgement should never outlive the day);
/// - the marquee register empties (a transient line should never
///   outlive the day either).
pub fn rebuild(
    view: &StateView,
    actor: ActorId,
    chat_keep: usize,
    mut stamp: impl FnMut() -> SharedTimestamp,
) -> CrdtState {
    let mut fresh = CrdtState::new();

    let mut live_series = BTreeSet::<SeriesPlaylistId>::new();
    for entry in &view.playlist {
        match (&entry.id, &entry.state.kind) {
            (
                PlaylistEntryId::File(hash),
                PlaylistEntryKind::File {
                    filename,
                    size_bytes,
                    duration_millis,
                },
            ) => {
                fresh.push_playlist_entry(
                    actor,
                    stamp(),
                    NewPlaylistEntry {
                        hash: *hash,
                        added_by: entry.state.added_by.clone(),
                        filename: filename.clone(),
                        size_bytes: *size_bytes,
                        duration_millis: *duration_millis,
                    },
                );
            }
            (PlaylistEntryId::Series(series_id), PlaylistEntryKind::Series { anchor_series }) => {
                live_series.insert(*series_id);
                fresh.push_series_entry(
                    actor,
                    stamp(),
                    *series_id,
                    entry.state.added_by.clone(),
                    *anchor_series,
                );
            }
            // Mismatched (id, kind) cannot be produced by the public API,
            // but preserve the exact key and payload if one ever arrives.
            (id, kind) => {
                let anchor = fresh.playlist_entries().last().map(|e| e.id);
                if let PlaylistEntryId::Series(series_id) = id {
                    live_series.insert(*series_id);
                }
                let position = fresh.position_after(anchor.as_ref(), id, actor);
                fresh.set_playlist_entry(
                    actor,
                    stamp(),
                    *id,
                    crate::types::PlaylistEntryState {
                        position,
                        added_by: entry.state.added_by.clone(),
                        kind: kind.clone(),
                    },
                );
            }
        }
    }
    for (id, cursor) in &view.series_cursor {
        if live_series.contains(id) {
            fresh.set_series_cursor(actor, stamp(), *id, cursor.clone());
        }
    }
    for (id, count) in &view.series_count {
        if live_series.contains(id) {
            fresh.set_series_count(actor, stamp(), *id, *count);
        }
    }
    for (hash, duration) in &view.file_duration {
        fresh.set_file_duration(actor, stamp(), *hash, *duration);
    }
    for (hash, watched) in &view.watched {
        if *watched {
            fresh.set_watched(actor, stamp(), *hash, true);
        }
    }
    fresh.set_now_playing(actor, stamp(), view.now_playing_pair());
    if let Some(authority) = &view.seek_authority {
        fresh.set_seek_authority(actor, stamp(), authority.clone());
    }
    fresh.set_playback_intent(actor, stamp(), view.playback_intent);
    for ((user, series), pref) in &view.series_preference {
        fresh.set_series_preference(
            actor,
            stamp(),
            user.clone(),
            *series,
            pref.state,
            pref.set_by.clone(),
        );
    }
    for (user, value) in &view.manual_override {
        fresh.set_manual_override(actor, stamp(), user.clone(), value.clone());
    }
    for ((user, file), availability) in &view.file_availability {
        fresh.set_file_availability(actor, stamp(), user.clone(), *file, *availability);
    }
    for (hash, metadata) in &view.anidb_metadata {
        fresh.set_anidb_metadata(actor, stamp(), *hash, metadata.clone());
    }
    for (series, relations) in &view.series_relations {
        fresh.set_series_relations(actor, stamp(), *series, relations.clone());
    }
    for (hash, entry) in &view.file_catalog {
        fresh.set_file_catalog(actor, stamp(), *hash, entry.clone());
    }
    for (id, entry) in &view.list_entries {
        fresh.put_list_entry(actor, stamp(), *id, entry.clone());
    }
    for (id, next_ep) in &view.list_next_ep {
        fresh.set_next_ep(actor, stamp(), *id, next_ep.clone());
    }
    for message in view.chat.iter().rev().take(chat_keep).rev() {
        fresh.append_chat(message.clone());
    }
    for (user, position) in &view.playback_position {
        fresh.set_playback_position(actor, stamp(), user.clone(), *position);
    }
    // A saved position of 0 resumes exactly like no saved position.
    for (file, millis) in &view.saved_position {
        if *millis > 0 {
            fresh.set_saved_position(actor, stamp(), *file, *millis);
        }
    }
    for (user, manifest) in &view.factory_depot {
        fresh.set_factory_depot(actor, stamp(), user.clone(), manifest.clone());
    }

    fresh
}
