//! Phase 9B-4: seeder auto-fetch. A headless seeder pulls every playlist
//! entry from whoever has it, becoming the durable seed — even with no
//! now-playing file and no player.

mod common;

use std::time::Duration;

use common::*;
use dessplay::actors::sync::Mutation;
use dessplay_core::types::{FileAvailability, UserId};

const BUDGET: Duration = Duration::from_secs(30);

#[tokio::test(start_paused = true)]
async fn a_seeder_auto_fetches_playlist_entries() {
    let harness = Harness::new(708);
    let kim = harness.player_client("kim", 1); // has the file
    let nas = harness.seeder_client("nas", 2); // has nothing yet
    let file = media_file(1);
    kim.install(&file);

    // Kim adds the file (no now-playing needed — the seeder fetches the
    // whole playlist, not just what's playing).
    mutate(
        &kim,
        Mutation::PushPlaylist {
            new: file_entry(&file, "kim"),
        },
    )
    .await;

    // The seeder resolves it missing, downloads it from kim through the
    // relay, and ends up Ready — now a source for everyone else.
    eventually(&[&nas], BUDGET, |snaps| {
        snaps.iter().all(|s| {
            s.view
                .file_availability
                .get(&(UserId::new("nas"), file.hash))
                == Some(&FileAvailability::Ready)
        })
    })
    .await;
}

/// Seeder follows the projected `Series` tonight window (`resolved_files`):
/// `N = 0` fetches nothing, `N = 1` fetches only ep 1, and bumping to
/// `N = 2` starts fetching ep 2.
#[tokio::test(start_paused = true)]
async fn seeder_fetches_only_projected_series_episodes() {
    use dessplay_core::types::{
        AniDbMetadata, AniDbSeriesId, EpisodeKey, FileCatalogEntry, MetadataSource, SeriesCursor,
        SeriesPlaylistId,
    };

    let harness = Harness::new(709);
    let kim = harness.player_client("kim", 1);
    let nas = harness.seeder_client("nas", 2);
    let ep1 = media_file(1);
    let ep2 = media_file(2);
    kim.install(&ep1);
    kim.install(&ep2);

    // Seed catalog + AniDB metadata for both episodes.
    for (f, ep) in [(&ep1, "1"), (&ep2, "2")] {
        mutate(
            &kim,
            Mutation::SetFileCatalog {
                hash: f.hash,
                entry: FileCatalogEntry {
                    filename: f.filename.clone(),
                    size_bytes: f.contents.len() as u64,
                    duration_millis: None,
                },
            },
        )
        .await;
        mutate(
            &kim,
            Mutation::SetAniDbMetadata {
                hash: f.hash,
                metadata: Some(AniDbMetadata {
                    source: MetadataSource::AniDb,
                    series_name: "SeededShow".into(),
                    series_id: Some(AniDbSeriesId(501)),
                    episode_number: Some(ep.into()),
                }),
            },
        )
        .await;
    }

    // Add series with N = 0: seeder must NOT fetch either episode.
    let sid = SeriesPlaylistId(501);
    mutate(
        &kim,
        Mutation::AddSeriesAfter {
            anchor: None,
            id: sid,
            cursor: SeriesCursor {
                season: AniDbSeriesId(501),
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(ep1.hash),
                reference_filename: Some(ep1.filename.clone()),
            },
            count: 0,
        },
    )
    .await;
    eventually(&[&nas], BUDGET, |snaps| {
        snaps[0].view.playlist.len() == 1 && snaps[0].view.file_catalog.len() == 2
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let snap = snapshot_of(&nas).await;
    assert_eq!(
        snap.view
            .file_availability
            .get(&(UserId::new("nas"), ep1.hash)),
        None,
        "N=0 series must not be fetched by seeder"
    );

    // Bump to N = 1: seeder fetches ep 1 (from kim), still not ep 2.
    mutate(&kim, Mutation::SetSeriesCount { id: sid, count: 1 }).await;
    eventually(&[&nas], BUDGET, |snaps| {
        snaps[0]
            .view
            .file_availability
            .get(&(UserId::new("nas"), ep1.hash))
            == Some(&FileAvailability::Ready)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        snapshot_of(&nas)
            .await
            .view
            .file_availability
            .get(&(UserId::new("nas"), ep2.hash)),
        None,
        "N=1 must not fetch ep 2"
    );

    // Bump to N = 2: seeder fetches ep 2 too.
    mutate(&kim, Mutation::SetSeriesCount { id: sid, count: 2 }).await;
    eventually(&[&nas], BUDGET, |snaps| {
        snaps[0]
            .view
            .file_availability
            .get(&(UserId::new("nas"), ep2.hash))
            == Some(&FileAvailability::Ready)
    })
    .await;
}
