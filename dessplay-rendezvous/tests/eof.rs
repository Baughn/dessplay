//! Phase 5: the server-owned EOF -> next-file transition.

mod common;

use std::time::Duration;

use common::*;
use dessplay::actors::sync::Mutation;
use dessplay_core::types::{
    AniDbMetadata, AniDbSeriesId, ManualState, MetadataSource, PlaybackIntent, SeekAuthority,
    SeriesWatchState, UserId,
};

/// Two clients, a two-entry playlist, entry 1 playing.
async fn session(
    harness: &Harness,
) -> (
    dessplay::client::ClientHandle,
    dessplay::client::ClientHandle,
) {
    let kim = harness.client("kim", 1);
    let baughn = harness.client("baughn", 2);
    mutate(&kim, Mutation::PushPlaylist { new: entry(1) }).await;
    mutate(&kim, Mutation::PushPlaylist { new: entry(2) }).await;
    mutate(
        &kim,
        Mutation::SetNowPlaying {
            now_playing: Some(dessplay_core::types::NowPlaying::file(hash(1))),
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetPlaybackIntent {
            intent: PlaybackIntent::Playing,
        },
    )
    .await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps
            .iter()
            .all(|s| s.view.playlist.len() == 2 && s.playing())
    })
    .await;
    (kim, baughn)
}

/// EOF: watched flag, advance, pause, server authority — and duplicate
/// reports are no-ops.
#[tokio::test(start_paused = true)]
async fn eof_advances_pauses_and_is_idempotent() {
    let harness = Harness::new(0x5EED);
    let (kim, baughn) = session(&harness).await;

    report_eof(&kim, hash(1)).await;
    let snaps = eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps.iter().all(|s| {
            s.view.watched.get(&hash(1)) == Some(&true)
                && s.view.now_playing == Some(hash(2))
                && s.view.playback_intent == PlaybackIntent::Paused
                && s.view.seek_authority == Some(SeekAuthority::Server)
        })
    })
    .await;
    // The finished file stays on the playlist (history), unwatched next
    // entry untouched.
    assert_eq!(snaps[0].view.playlist.len(), 2);
    assert_eq!(snaps[0].view.watched.get(&hash(2)), None);

    // Duplicate reports from both clients: now-playing no longer
    // matches, so nothing changes.
    report_eof(&baughn, hash(1)).await;
    report_eof(&kim, hash(1)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let snap = snapshot_of(&baughn).await;
    assert_eq!(snap.view.now_playing, Some(hash(2)));
    assert_eq!(snap.view.watched.get(&hash(2)), None);

    // EOF on the last entry: now-playing clears.
    report_eof(&kim, hash(2)).await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps
            .iter()
            .all(|s| s.view.now_playing.is_none() && s.view.watched.get(&hash(2)) == Some(&true))
    })
    .await;
}

/// Reports from seeders and from users not watching the series are
/// ignored; a watching user's report still works afterwards.
#[tokio::test(start_paused = true)]
async fn eof_ignores_non_watching_reporters() {
    let harness = Harness::new(0x5EED);
    let (kim, baughn) = session(&harness).await;
    let nas = harness.seeder("nas", 3);

    // Kim marks the series NotWatching (metadata links the file, and a
    // linked List entry gives the preference somewhere to resolve to --
    // design.md, Series Identity).
    let series = AniDbSeriesId(42);
    let entry = dessplay_core::types::ListEntryId(42);
    mutate(
        &kim,
        Mutation::SetAniDbMetadata {
            hash: hash(1),
            metadata: Some(AniDbMetadata {
                source: MetadataSource::AniDb,
                series_name: "Frieren".into(),
                series_id: Some(series),
                episode_number: Some("1".into()),
            }),
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::PutListEntry {
            id: entry,
            entry: dessplay_core::types::SeriesListEntry {
                name: "Frieren".into(),
                nero_name: None,
                genre: None,
                notes: Vec::new(),
                recommender: None,
                status: dessplay_core::types::ListStatus::Active,
                status_note: None,
                source: None,
                watchers: Default::default(),
                anidb_series_id: Some(series),
                local_aliases: Default::default(),
                manual_files: Default::default(),
                anidb_unavailable: false,
            },
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetSeriesPreference {
            user: UserId::new("kim"),
            entry,
            pref: SeriesWatchState::NotWatching,
            set_by: None,
        },
    )
    .await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps
            .iter()
            .all(|s| !s.view.series_preference.is_empty() && !s.view.anidb_metadata.is_empty())
    })
    .await;

    // A seeder report and a not-watching report: both ignored.
    report_eof(&nas, hash(1)).await;
    report_eof(&kim, hash(1)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let snap = snapshot_of(&baughn).await;
    assert_eq!(
        snap.view.now_playing,
        Some(hash(1)),
        "ignored reporters advanced the file"
    );
    assert_eq!(snap.view.watched.get(&hash(1)), None);

    // Baughn (present, watching) reports: the transition runs.
    report_eof(&baughn, hash(1)).await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps.iter().all(|s| s.view.now_playing == Some(hash(2)))
    })
    .await;
}

/// A present but manually-Paused reporter does not advance the group: the
/// EOF transition admits only a present *watching* reporter — Ready
/// (committed) or Maybe — per docs/design.md, Playback Rules. A Maybe
/// reporter still advances afterwards. (Pre-fix `handle_eof` also accepted
/// Paused, so baughn's report below advanced the file.)
#[tokio::test(start_paused = true)]
async fn eof_ignores_a_manually_paused_reporter() {
    let harness = Harness::new(0x5EED);
    let (kim, baughn) = session(&harness).await;

    // baughn manually pauses -> derived state Paused.
    mutate(
        &baughn,
        Mutation::SetManualOverride {
            user: UserId::new("baughn"),
            state: Some(ManualState::Paused),
        },
    )
    .await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps.iter().all(|s| {
            s.view.manual_override.get(&UserId::new("baughn")) == Some(&Some(ManualState::Paused))
        })
    })
    .await;

    // baughn (Paused) reports EOF: ignored, the file does not advance.
    report_eof(&baughn, hash(1)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let snap = snapshot_of(&kim).await;
    assert_eq!(
        snap.view.now_playing,
        Some(hash(1)),
        "a manually-paused reporter must not advance now-playing"
    );
    assert_eq!(snap.view.watched.get(&hash(1)), None);

    // kim (present, Maybe) reports: the transition runs.
    report_eof(&kim, hash(1)).await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps.iter().all(|s| s.view.now_playing == Some(hash(2)))
    })
    .await;
}

/// A client changing now-playing by hand hands seek authority to the
/// server (one position source during the transition).
#[tokio::test(start_paused = true)]
async fn now_playing_change_gives_server_authority() {
    let harness = Harness::new(0x5EED);
    let (kim, baughn) = session(&harness).await;

    // Kim grabs authority, then baughn switches files.
    mutate(
        &kim,
        Mutation::SetSeekAuthority {
            authority: user_seek_authority("kim", 1),
        },
    )
    .await;
    eventually(&[&baughn], Duration::from_secs(30), |snaps| {
        matches!(&snaps[0].view.seek_authority, Some(SeekAuthority::User(seek)) if seek.user == UserId::new("kim"))
    })
    .await;

    mutate(
        &baughn,
        Mutation::SetNowPlaying {
            now_playing: Some(dessplay_core::types::NowPlaying::file(hash(2))),
        },
    )
    .await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps.iter().all(|s| {
            s.view.now_playing == Some(hash(2))
                && s.view.seek_authority == Some(SeekAuthority::Server)
        })
    })
    .await;
}

/// Seed a cataloged AniDB file so series projection & EOF walker can resolve it.
async fn seed_catalog_ep(
    client: &dessplay::client::ClientHandle,
    file_id: u8,
    series: u32,
    series_name: &str,
    epno: &str,
    filename: &str,
) {
    let file = hash(file_id);
    mutate(
        client,
        Mutation::SetFileCatalog {
            hash: file,
            entry: dessplay_core::types::FileCatalogEntry {
                filename: filename.into(),
                size_bytes: 1_000 * file_id as u64,
                duration_millis: std::num::NonZeroU64::new(1_440_000),
            },
        },
    )
    .await;
    mutate(
        client,
        Mutation::SetAniDbMetadata {
            hash: file,
            metadata: Some(AniDbMetadata {
                source: MetadataSource::AniDb,
                series_name: series_name.into(),
                series_id: Some(AniDbSeriesId(series)),
                episode_number: Some(epno.into()),
            }),
        },
    )
    .await;
}

/// Series EOF with N >= 2: ticks N down (N -> N - 1), advances cursor &
/// pins next `selected_file`, keeps `now_playing` on the same series,
/// marks watched, pauses, sets Server authority, advances List `next_ep`,
/// and ignores duplicate peer `EofReached` reports.
#[tokio::test(start_paused = true)]
async fn series_eof_n_ge_2_advances_within_series_and_is_idempotent() {
    use dessplay_core::types::{
        EpisodeKey, ListEntryId, ListStatus, NextEpState, NowPlaying, PlaylistEntryId,
        SeriesCursor, SeriesListEntry, SeriesPlaylistId,
    };

    let harness = Harness::new(0xE0F1);
    let kim = harness.client("kim", 1);
    let baughn = harness.client("baughn", 2);

    seed_catalog_ep(
        &kim,
        1,
        100,
        "Frieren",
        "1",
        "[SubsPlease] Frieren - 01.mkv",
    )
    .await;
    seed_catalog_ep(
        &kim,
        2,
        100,
        "Frieren",
        "2",
        "[SubsPlease] Frieren - 02.mkv",
    )
    .await;
    seed_catalog_ep(&kim, 3, 100, "Frieren", "2", "[Judas] Frieren - 02.mkv").await;

    // Link a List entry with next_ep = "1" to verify List auto-advance too.
    let list_id = ListEntryId(100);
    mutate(
        &kim,
        Mutation::PutListEntry {
            id: list_id,
            entry: SeriesListEntry {
                name: "Frieren".into(),
                nero_name: None,
                genre: None,
                notes: Vec::new(),
                recommender: None,
                status: ListStatus::Active,
                status_note: None,
                source: None,
                watchers: Default::default(),
                anidb_series_id: Some(AniDbSeriesId(100)),
                local_aliases: Default::default(),
                manual_files: Default::default(),
                anidb_unavailable: false,
            },
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetNextEp {
            id: list_id,
            next_ep: NextEpState {
                next_ep: Some("1".into()),
                available: true,
            },
        },
    )
    .await;

    let sid = SeriesPlaylistId(100);
    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: None,
            id: sid,
            cursor: SeriesCursor {
                season: AniDbSeriesId(100),
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(hash(1)),
                reference_filename: Some("[SubsPlease] Frieren - 01.mkv".into()),
            },
            count: 2,
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetNowPlaying {
            now_playing: Some(NowPlaying::series(sid, hash(1))),
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetPlaybackIntent {
            intent: PlaybackIntent::Playing,
        },
    )
    .await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps.iter().all(|s| {
            s.playing()
                && s.view.file_catalog.len() == 3
                && s.view.anidb_metadata.len() == 3
                && s.view.list_next_ep.contains_key(&list_id)
        })
    })
    .await;

    // Concurrent EOF reports from both peers.
    report_eof(&kim, hash(1)).await;
    report_eof(&baughn, hash(1)).await;

    let snaps = eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps.iter().all(|s| {
            s.view.watched.get(&hash(1)) == Some(&true)
                && s.view.now_playing == Some(hash(2))
                && s.view.now_playing_entry == Some(PlaylistEntryId::Series(sid))
                && s.view.playback_intent == PlaybackIntent::Paused
                && s.view.seek_authority == Some(SeekAuthority::Server)
                && s.view.series_count_of(sid) == 1
        })
    })
    .await;

    // Must pick SubsPlease ep 2 (hash 2) by Levenshtein over Judas (hash 3)
    // and advance List next_ep 1 -> 2.
    let cursor = snaps[0].view.series_cursor_of(sid).unwrap();
    assert_eq!(cursor.episode, Some(EpisodeKey::regular(2)));
    assert_eq!(cursor.selected_file, Some(hash(2)));
    assert_eq!(
        snaps[0]
            .view
            .list_next_ep
            .get(&list_id)
            .and_then(|n| n.next_ep.as_deref()),
        Some("2")
    );

    // Late duplicate report for hash(1) must be a no-op.
    report_eof(&kim, hash(1)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let snap = snapshot_of(&baughn).await;
    assert_eq!(snap.view.now_playing, Some(hash(2)));
    assert_eq!(snap.view.series_count_of(sid), 1);
    assert_eq!(snap.view.watched.get(&hash(2)), None);
}

/// Series EOF with N == 1 (stays 1) and N == 0 (stays 0) advances cursor
/// and jumps `now_playing` to `next_playable_after`, skipping `N == 0`
/// series and parked/unavailable series, and clearing `now_playing = None`
/// when the last playable entry finishes.
#[tokio::test(start_paused = true)]
async fn series_eof_n_eq_1_and_0_skip_unplayable_and_clear_at_end() {
    use dessplay_core::types::{
        EpisodeKey, NowPlaying, PlaylistEntryId, SeriesCursor, SeriesPlaylistId,
    };

    let harness = Harness::new(0xE0F2);
    let kim = harness.client("kim", 1);

    seed_catalog_ep(&kim, 1, 10, "ShowA", "1", "ShowA - 01.mkv").await;
    seed_catalog_ep(&kim, 2, 10, "ShowA", "2", "ShowA - 02.mkv").await;
    seed_catalog_ep(&kim, 3, 20, "ShowZero", "1", "ShowZero - 01.mkv").await;
    seed_catalog_ep(&kim, 4, 40, "ShowD", "1", "ShowD - 01.mkv").await;
    seed_catalog_ep(&kim, 5, 40, "ShowD", "2", "ShowD - 02.mkv").await;

    let s_a = SeriesPlaylistId(10);
    let s_zero = SeriesPlaylistId(20);
    let s_parked = SeriesPlaylistId(30); // no cataloged files
    let s_d = SeriesPlaylistId(40);

    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: None,
            id: s_a,
            cursor: SeriesCursor {
                season: AniDbSeriesId(10),
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(hash(1)),
                reference_filename: Some("ShowA - 01.mkv".into()),
            },
            count: 1,
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: Some(PlaylistEntryId::Series(s_a)),
            id: s_zero,
            cursor: SeriesCursor {
                season: AniDbSeriesId(20),
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(hash(3)),
                reference_filename: None,
            },
            count: 0,
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: Some(PlaylistEntryId::Series(s_zero)),
            id: s_parked,
            cursor: SeriesCursor {
                season: AniDbSeriesId(30),
                episode: Some(EpisodeKey::regular(1)),
                selected_file: None,
                reference_filename: None,
            },
            count: 1,
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: Some(PlaylistEntryId::Series(s_parked)),
            id: s_d,
            cursor: SeriesCursor {
                season: AniDbSeriesId(40),
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(hash(4)),
                reference_filename: Some("ShowD - 01.mkv".into()),
            },
            count: 1,
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetNowPlaying {
            now_playing: Some(NowPlaying::series(s_a, hash(1))),
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetPlaybackIntent {
            intent: PlaybackIntent::Playing,
        },
    )
    .await;
    eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.playlist.len() == 4
            && snaps[0].view.file_catalog.len() == 5
            && snaps[0].playing()
    })
    .await;

    // EOF on ShowA (N=1): advances ShowA to ep 2 keeping N=1, skips s_zero
    // (N=0) and s_parked (0 cataloged files), lands on ShowD ep 1 (hash 4).
    report_eof(&kim, hash(1)).await;
    let snaps = eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.now_playing == Some(hash(4))
            && snaps[0].view.now_playing_entry == Some(PlaylistEntryId::Series(s_d))
            && snaps[0].view.series_cursor_of(s_a).and_then(|c| c.episode)
                == Some(EpisodeKey::regular(2))
    })
    .await;
    assert_eq!(snaps[0].view.series_count_of(s_a), 1, "N=1 stays 1 on EOF");

    // Decrement ShowD to N=0 while it is playing, then hit EOF:
    // ShowD advances to ep 2 keeping N=0, and being the last entry clears
    // now_playing to None.
    mutate(&kim, Mutation::SetSeriesCount { id: s_d, count: 0 }).await;
    eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.series_count_of(s_d) == 0
    })
    .await;

    report_eof(&kim, hash(4)).await;
    let snaps = eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.now_playing.is_none()
            && snaps[0].view.watched.get(&hash(4)) == Some(&true)
            && snaps[0].view.series_cursor_of(s_d).and_then(|c| c.episode)
                == Some(EpisodeKey::regular(2))
    })
    .await;
    assert_eq!(snaps[0].view.series_count_of(s_d), 0, "N=0 stays 0 on EOF");
}

/// Series EOF with N >= 2 when ep+1 is missing/unreleased: parks cursor at
/// ep+1 (`selected_file = None`), ticks N down, moves `now_playing` off the
/// finished file to the next playable entry, and stays idempotent on
/// duplicate peer EOF reports.
#[tokio::test(start_paused = true)]
async fn series_eof_n_ge_2_with_missing_next_ep_moves_off_file_idempotently() {
    use dessplay_core::types::{
        EpisodeKey, NowPlaying, PlaylistEntryId, SeriesCursor, SeriesPlaylistId,
    };

    let harness = Harness::new(0xE0F3);
    let kim = harness.client("kim", 1);
    let baughn = harness.client("baughn", 2);

    // Only ep 1 is cataloged; ep 2 is missing/unreleased.
    seed_catalog_ep(&kim, 1, 50, "Ongoing", "1", "Ongoing - 01.mkv").await;
    let sid = SeriesPlaylistId(50);
    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: None,
            id: sid,
            cursor: SeriesCursor {
                season: AniDbSeriesId(50),
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(hash(1)),
                reference_filename: Some("Ongoing - 01.mkv".into()),
            },
            count: 3,
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::AddPlaylistAfter {
            anchor: Some(PlaylistEntryId::Series(sid)),
            new: entry(9),
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetNowPlaying {
            now_playing: Some(NowPlaying::series(sid, hash(1))),
        },
    )
    .await;
    eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps
            .iter()
            .all(|s| s.view.playlist.len() == 2 && s.view.now_playing == Some(hash(1)))
    })
    .await;

    report_eof(&kim, hash(1)).await;
    report_eof(&baughn, hash(1)).await;

    let snaps = eventually(&[&kim, &baughn], Duration::from_secs(30), |snaps| {
        snaps.iter().all(|s| {
            s.view.now_playing == Some(hash(9))
                && s.view.now_playing_entry == Some(PlaylistEntryId::File(hash(9)))
                && s.view.series_count_of(sid) == 2
        })
    })
    .await;
    let cursor = snaps[0].view.series_cursor_of(sid).unwrap();
    assert_eq!(cursor.episode, Some(EpisodeKey::regular(2)));
    assert_eq!(cursor.selected_file, None);

    // Duplicate EOF must not decrement N again.
    report_eof(&baughn, hash(1)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(snapshot_of(&kim).await.view.series_count_of(sid), 2);
}

/// Specials (`S`) & direct `Sequel` rollover across EOF:
/// S1 ep 2 (last regular) -> S1 S1 -> S2 ep 1, skipping `C1` and `SideStory`.
#[tokio::test(start_paused = true)]
async fn series_eof_rolls_through_specials_to_sequel_skipping_credits_and_sidestory() {
    use dessplay_core::types::{
        EpisodeKey, NowPlaying, RelationKind, SeriesCursor, SeriesPlaylistId, SeriesRelation,
        SeriesRelations,
    };

    let harness = Harness::new(0xE0F4);
    let kim = harness.client("kim", 1);

    // S1 (2 eps): Sequel -> S2 (202), SideStory -> Side (203).
    mutate(
        &kim,
        Mutation::SetSeriesRelations {
            series: AniDbSeriesId(201),
            relations: SeriesRelations {
                title: "Show S1".into(),
                year: Some(2020),
                episode_count: Some(2),
                relations: [
                    SeriesRelation {
                        kind: RelationKind::Sequel,
                        target: AniDbSeriesId(202),
                    },
                    SeriesRelation {
                        kind: RelationKind::SideStory,
                        target: AniDbSeriesId(203),
                    },
                ]
                .into_iter()
                .collect(),
                short_titles: vec![],
            },
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetSeriesRelations {
            series: AniDbSeriesId(202),
            relations: SeriesRelations {
                title: "Show S2".into(),
                year: Some(2022),
                episode_count: Some(12),
                relations: [SeriesRelation {
                    kind: RelationKind::Prequel,
                    target: AniDbSeriesId(201),
                }]
                .into_iter()
                .collect(),
                short_titles: vec![],
            },
        },
    )
    .await;

    seed_catalog_ep(&kim, 1, 201, "Show S1", "2", "Show - 02.mkv").await;
    seed_catalog_ep(&kim, 2, 201, "Show S1", "S1", "Show - S1.mkv").await;
    seed_catalog_ep(&kim, 3, 201, "Show S1", "C1", "Show - OP1.mkv").await;
    seed_catalog_ep(&kim, 4, 203, "Show Side", "1", "Show Side - 01.mkv").await;
    seed_catalog_ep(&kim, 5, 202, "Show S2", "1", "Show S2 - 01.mkv").await;

    let sid = SeriesPlaylistId(201);
    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: None,
            id: sid,
            cursor: SeriesCursor {
                season: AniDbSeriesId(201),
                episode: Some(EpisodeKey::regular(2)),
                selected_file: Some(hash(1)),
                reference_filename: Some("Show - 02.mkv".into()),
            },
            count: 3,
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetNowPlaying {
            now_playing: Some(NowPlaying::series(sid, hash(1))),
        },
    )
    .await;
    eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.file_catalog.len() == 5
            && snaps[0].view.series_relations.len() == 2
            && snaps[0].view.now_playing == Some(hash(1))
    })
    .await;

    // EOF on S1 ep 2 -> S1 S1 (hash 2), N: 3 -> 2.
    report_eof(&kim, hash(1)).await;
    eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.now_playing == Some(hash(2)) && snaps[0].view.series_count_of(sid) == 2
    })
    .await;

    // EOF on S1 S1 -> skips C1 and SideStory, crosses to S2 ep 1 (hash 5), N: 2 -> 1.
    report_eof(&kim, hash(2)).await;
    let snaps = eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.now_playing == Some(hash(5)) && snaps[0].view.series_count_of(sid) == 1
    })
    .await;
    let cursor = snaps[0].view.series_cursor_of(sid).unwrap();
    assert_eq!(cursor.season, AniDbSeriesId(202));
    assert_eq!(cursor.episode, Some(EpisodeKey::regular(1)));
}

/// Removing the currently-playing series entry via `d` leaves playback
/// intact; EOF marks the file watched and clears `now_playing = None`.
#[tokio::test(start_paused = true)]
async fn series_eof_after_removal_marks_watched_and_clears_now_playing() {
    use dessplay_core::types::{
        EpisodeKey, NowPlaying, PlaylistEntryId, SeriesCursor, SeriesPlaylistId,
    };

    let harness = Harness::new(0xE0F5);
    let kim = harness.client("kim", 1);

    seed_catalog_ep(&kim, 1, 70, "Removed", "1", "Removed - 01.mkv").await;
    let sid = SeriesPlaylistId(70);
    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: None,
            id: sid,
            cursor: SeriesCursor {
                season: AniDbSeriesId(70),
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(hash(1)),
                reference_filename: None,
            },
            count: 1,
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::AddPlaylistAfter {
            anchor: Some(PlaylistEntryId::Series(sid)),
            new: entry(9),
        },
    )
    .await;
    mutate(
        &kim,
        Mutation::SetNowPlaying {
            now_playing: Some(NowPlaying::series(sid, hash(1))),
        },
    )
    .await;
    eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.playlist.len() == 2 && snaps[0].view.now_playing == Some(hash(1))
    })
    .await;

    mutate(
        &kim,
        Mutation::RemovePlaylist {
            id: PlaylistEntryId::Series(sid),
        },
    )
    .await;
    eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.playlist.len() == 1
    })
    .await;

    report_eof(&kim, hash(1)).await;
    eventually(&[&kim], Duration::from_secs(30), |snaps| {
        snaps[0].view.now_playing.is_none() && snaps[0].view.watched.get(&hash(1)) == Some(&true)
    })
    .await;
}
