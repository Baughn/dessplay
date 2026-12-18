//! Unit and property tests for playlist series entries:
//! - AniDB season/specials/sequel walking (`next_episode_cursor`, `advance_series_cursor`)
//! - Deterministic multi-variant resolution & playlist projection (`resolve_playlist_files`,
//!   `CatalogEpisodeIndexCache`, `pick_variant`)
//! - `next_playable_after` across mixed File/Series/N=0/parked playlists
//! - Split-map CRDT non-clobbering under concurrent move + cursor advance + count +/- + duration
//! - One-time server migration (`collapse_files_to_series`) invariants and idempotency

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dessplay_core::playlist::{
    NewPlaylistEntry, collapse_files_to_series, derive_migrated_series_id,
};
use dessplay_core::series_order::{
    CatalogEpisodeIndex, CatalogEpisodeIndexCache, advance_series_cursor,
    find_existing_series_for_franchise, next_episode_cursor, next_playable_after, pick_variant,
    resolve_playlist_files, resolve_playlist_files_uncached, resolve_series_entry,
};
use dessplay_core::test_support::proptest_cases;
use dessplay_core::types::{
    ActorId, AniDbMetadata, AniDbSeriesId, Ed2kHash, EpisodeKey, FileCatalogEntry, MetadataSource,
    NowPlaying, PlaylistEntryId, RelationKind, SeriesCursor, SeriesPlaylistId, SeriesRelation,
    SeriesRelations, SharedTimestamp, UserId,
};
use dessplay_core::{CrdtOp, CrdtState};
use proptest::prelude::*;

const SERVER: ActorId = ActorId::SERVER;
const A1: ActorId = ActorId(1);
const A2: ActorId = ActorId(2);
const A3: ActorId = ActorId(3);

fn ts(t: u64) -> SharedTimestamp {
    SharedTimestamp(t)
}

fn hash(i: u16) -> Ed2kHash {
    let mut b = [0u8; 16];
    b[0..2].copy_from_slice(&i.to_be_bytes());
    Ed2kHash(b)
}

fn add_catalog_episode(
    state: &mut CrdtState,
    t: &mut u64,
    h: Ed2kHash,
    series: AniDbSeriesId,
    epno: &str,
    filename: &str,
    size_bytes: u64,
) {
    *t += 1;
    state.set_file_catalog(
        SERVER,
        ts(*t),
        h,
        FileCatalogEntry {
            filename: filename.into(),
            size_bytes,
            duration_millis: NonZeroU64::new(1_440_000),
        },
    );
    *t += 1;
    state.set_anidb_metadata(
        SERVER,
        ts(*t),
        h,
        Some(AniDbMetadata {
            source: MetadataSource::AniDb,
            series_name: format!("Show {}", series.0),
            series_id: Some(series),
            episode_number: Some(epno.into()),
        }),
    );
}

fn set_season(
    state: &mut CrdtState,
    t: &mut u64,
    id: AniDbSeriesId,
    episode_count: Option<u32>,
    relations: &[(RelationKind, AniDbSeriesId)],
) {
    *t += 1;
    state.set_series_relations(
        SERVER,
        ts(*t),
        id,
        SeriesRelations {
            title: format!("Season {}", id.0),
            year: Some(2020u16.saturating_add(id.0 as u16)),
            episode_count,
            relations: relations
                .iter()
                .map(|&(kind, target)| SeriesRelation { kind, target })
                .collect(),
            short_titles: vec![],
        },
    );
}

// ===========================================================================
// 1. Episode / specials / sequel walking
// ===========================================================================

#[test]
fn walker_follows_regular_then_specials_then_direct_sequel() {
    let mut state = CrdtState::new();
    let mut t = 1;
    let s1 = AniDbSeriesId(100);
    let s2 = AniDbSeriesId(200);
    let side = AniDbSeriesId(300);

    set_season(
        &mut state,
        &mut t,
        s1,
        Some(2),
        &[(RelationKind::SideStory, side), (RelationKind::Sequel, s2)],
    );
    set_season(
        &mut state,
        &mut t,
        s2,
        Some(2),
        &[(RelationKind::Prequel, s1)],
    );
    set_season(
        &mut state,
        &mut t,
        side,
        Some(1),
        &[(RelationKind::ParentStory, s1)],
    );

    // S1 has ep 1, ep 2, S1, S3 (note gap S2), C1, T1, P1.
    add_catalog_episode(&mut state, &mut t, hash(1), s1, "1", "Show - 01.mkv", 100);
    add_catalog_episode(&mut state, &mut t, hash(2), s1, "2", "Show - 02.mkv", 100);
    add_catalog_episode(&mut state, &mut t, hash(3), s1, "S1", "Show - S1.mkv", 100);
    add_catalog_episode(&mut state, &mut t, hash(4), s1, "S3", "Show - S3.mkv", 100);
    add_catalog_episode(&mut state, &mut t, hash(5), s1, "C1", "Show - OP1.mkv", 100);
    add_catalog_episode(&mut state, &mut t, hash(6), s1, "T1", "Show - PV1.mkv", 100);
    add_catalog_episode(
        &mut state,
        &mut t,
        hash(7),
        s1,
        "P1",
        "Show - Parody.mkv",
        100,
    );
    // S2 has ep 1, ep 2, S1.
    add_catalog_episode(
        &mut state,
        &mut t,
        hash(8),
        s2,
        "1",
        "Show S2 - 01.mkv",
        100,
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        hash(9),
        s2,
        "2",
        "Show S2 - 02.mkv",
        100,
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        hash(10),
        s2,
        "S1",
        "Show S2 - S1.mkv",
        100,
    );
    // Side story has ep 1 — must NEVER be stepped into.
    add_catalog_episode(
        &mut state,
        &mut t,
        hash(11),
        side,
        "1",
        "Side - 01.mkv",
        100,
    );

    let view = state.view();
    let index = CatalogEpisodeIndex::build(&view);

    let mut visited = vec![(s1, EpisodeKey::regular(1))];
    while let Some(&(cur_s, cur_ep)) = visited.last() {
        let Some(next) = next_episode_cursor(&view, &index, cur_s, cur_ep) else {
            break;
        };
        visited.push(next);
    }

    assert_eq!(
        visited,
        vec![
            (s1, EpisodeKey::regular(1)),
            (s1, EpisodeKey::regular(2)),
            (s1, EpisodeKey::special(1)),
            (s1, EpisodeKey::special(3)),
            (s2, EpisodeKey::regular(1)),
            (s2, EpisodeKey::regular(2)),
            (s2, EpisodeKey::special(1)),
        ]
    );
}

#[test]
fn walker_with_unknown_episode_count_waits_on_next_regular_instead_of_jumping() {
    let mut state = CrdtState::new();
    let mut t = 1;
    let s1 = AniDbSeriesId(10);
    let s2 = AniDbSeriesId(20);
    // Ongoing show: episode_count is None.
    set_season(&mut state, &mut t, s1, None, &[(RelationKind::Sequel, s2)]);
    set_season(
        &mut state,
        &mut t,
        s2,
        Some(12),
        &[(RelationKind::Prequel, s1)],
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        hash(1),
        s1,
        "1",
        "Ongoing - 01.mkv",
        100,
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        hash(2),
        s1,
        "S1",
        "Ongoing - S1.mkv",
        100,
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        hash(3),
        s2,
        "1",
        "Ongoing S2 - 01.mkv",
        100,
    );

    let view = state.view();
    let index = CatalogEpisodeIndex::build(&view);

    // After ep 1, next must be ep 2 (NOT S1 and NOT S2 ep 1!).
    assert_eq!(
        next_episode_cursor(&view, &index, s1, EpisodeKey::regular(1)),
        Some((s1, EpisodeKey::regular(2)))
    );
    // And advance_series_cursor parks selected_file=None at ep 2, keeping reference_filename.
    let advanced = advance_series_cursor(
        &view,
        &index,
        &SeriesCursor {
            season: s1,
            episode: Some(EpisodeKey::regular(1)),
            selected_file: Some(hash(1)),
            reference_filename: None,
        },
    );
    assert_eq!(advanced.season, s1);
    assert_eq!(advanced.episode, Some(EpisodeKey::regular(2)));
    assert_eq!(advanced.selected_file, None);
    assert_eq!(
        advanced.reference_filename.as_deref(),
        Some("Ongoing - 01.mkv")
    );
}

#[test]
fn advance_series_cursor_parks_on_credits_trailers_and_unnumbered() {
    let mut state = CrdtState::new();
    let mut t = 1;
    let s1 = AniDbSeriesId(10);
    set_season(&mut state, &mut t, s1, Some(12), &[]);
    add_catalog_episode(&mut state, &mut t, hash(1), s1, "C1", "Show - OP1.mkv", 100);

    let view = state.view();
    let index = CatalogEpisodeIndex::build(&view);

    for ep in [
        EpisodeKey::from_anidb_epno(Some("C1")),
        EpisodeKey::from_anidb_epno(Some("T1")),
        EpisodeKey::from_anidb_epno(Some("P1")),
        None,
    ] {
        let cur = SeriesCursor {
            season: s1,
            episode: ep,
            selected_file: Some(hash(1)),
            reference_filename: Some("Show - 01.mkv".into()),
        };
        let next = advance_series_cursor(&view, &index, &cur);
        assert_eq!(next.season, s1);
        assert_eq!(next.episode, None);
        assert_eq!(next.selected_file, None);
        assert_eq!(next.reference_filename.as_deref(), Some("Show - OP1.mkv"));
    }
}

#[derive(Clone, Debug)]
struct GraphSeason {
    episode_count: Option<u32>,
    relations: Vec<(RelationKind, usize)>,
    epnos: Vec<String>,
}

fn arb_relation_kind() -> impl Strategy<Value = RelationKind> {
    prop_oneof![
        Just(RelationKind::Sequel),
        Just(RelationKind::Prequel),
        Just(RelationKind::SideStory),
        Just(RelationKind::ParentStory),
        Just(RelationKind::Summary),
        Just(RelationKind::FullStory),
        Just(RelationKind::AlternativeSetting),
        Just(RelationKind::AlternativeVersion),
        Just(RelationKind::SameSetting),
        Just(RelationKind::Character),
        Just(RelationKind::Other(99)),
    ]
}

fn arb_epno() -> impl Strategy<Value = String> {
    prop_oneof![
        (1u8..=6).prop_map(|n| format!("{n}")),
        (1u8..=3).prop_map(|n| format!("S{n}")),
        (1u8..=2).prop_map(|n| format!("C{n}")),
        (1u8..=2).prop_map(|n| format!("T{n}")),
        (1u8..=2).prop_map(|n| format!("P{n}")),
    ]
}

fn arb_graph() -> impl Strategy<Value = Vec<GraphSeason>> {
    let n_seasons = 1usize..=5;
    n_seasons.prop_flat_map(|n| {
        proptest::collection::vec(
            (
                prop_oneof![Just(None), (1u32..=5).prop_map(Some)],
                proptest::collection::vec((arb_relation_kind(), 0..n), 0..4),
                proptest::collection::vec(arb_epno(), 0..8),
            )
                .prop_map(|(episode_count, relations, epnos)| GraphSeason {
                    episode_count,
                    relations,
                    epnos,
                }),
            n..=n,
        )
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(proptest_cases(256)))]

    /// Over arbitrary AniDB graphs (including cycles, self-loops, SideStory/
    /// Summary branches, C/T/P extras, and missing episode_count), stepping
    /// `next_episode_cursor` and `resolve_series_entry` always terminates,
    /// never repeats `(season, episode)` in a finite walk, never steps into
    /// C/T/P/Other categories, and never transitions along non-sequel edges.
    #[test]
    fn walker_over_random_anidb_graphs_is_safe_and_cycle_free(
        seasons in arb_graph(),
        start_idx in 0usize..5,
        start_ep in 1u64..=4,
        count in 0u16..=8,
    ) {
        let mut state = CrdtState::new();
        let mut t = 1u64;
        let mut next_h = 1u16;

        let aids: Vec<AniDbSeriesId> = (0..seasons.len())
            .map(|i| AniDbSeriesId(100 + i as u32))
            .collect();

        // Build allowed direct-sequel edges (forward Sequel or inverse Prequel, excluding self).
        let mut allowed_sequel_edges: BTreeSet<(AniDbSeriesId, AniDbSeriesId)> = BTreeSet::new();
        for (i, s) in seasons.iter().enumerate() {
            let from = aids[i];
            let rels: Vec<(RelationKind, AniDbSeriesId)> = s
                .relations
                .iter()
                .map(|&(k, target)| (k, aids[target]))
                .collect();
            for &(k, target) in &rels {
                if target == from {
                    continue;
                }
                if k == RelationKind::Sequel {
                    allowed_sequel_edges.insert((from, target));
                } else if k == RelationKind::Prequel {
                    allowed_sequel_edges.insert((target, from));
                }
            }
            set_season(&mut state, &mut t, from, s.episode_count, &rels);
            for epno in &s.epnos {
                add_catalog_episode(
                    &mut state,
                    &mut t,
                    hash(next_h),
                    from,
                    epno,
                    &format!("s{}_{epno}_{next_h}.mkv", from.0),
                    100 + u64::from(next_h),
                );
                next_h += 1;
            }
        }

        let start_season = aids[start_idx % aids.len()];
        let sp_id = SeriesPlaylistId(1);
        state.add_series_after(
            SERVER,
            || {
                t += 1;
                ts(t)
            },
            None,
            sp_id,
            UserId::new("kim"),
            SeriesCursor {
                season: start_season,
                episode: Some(EpisodeKey::regular(start_ep)),
                selected_file: None,
                reference_filename: None,
            },
            count,
        );

        let view = state.view();
        let index = CatalogEpisodeIndex::build(&view);

        // 1) Bounded walk checking single-step invariants.
        let mut cur_s = start_season;
        let mut cur_ep = EpisodeKey::regular(start_ep);
        let mut visited_seasons = BTreeSet::from([cur_s]);
        for _ in 0..32 {
            let Some((next_s, next_ep)) = next_episode_cursor(&view, &index, cur_s, cur_ep) else {
                break;
            };
            // Never visits C/T/P/Other (category > 1).
            prop_assert!(
                next_ep.category <= 1,
                "walker emitted non-regular/non-special category: {next_ep:?}"
            );
            if next_s != cur_s {
                // Must be a genuine direct sequel edge and must land on regular ep 1.
                prop_assert!(
                    allowed_sequel_edges.contains(&(cur_s, next_s)),
                    "illegal season jump {cur_s:?} -> {next_s:?}"
                );
                prop_assert_eq!(next_ep, EpisodeKey::regular(1));
                if !visited_seasons.insert(next_s) {
                    // A genuine cycle in the random graph (e.g. A->B->A);
                    // resolve_series_entry guards visited_seasons so verify that below.
                    break;
                }
            } else {
                // Strictly advancing within the same season.
                prop_assert!(
                    next_ep > cur_ep,
                    "cursor failed to strictly advance within {cur_s:?}: {cur_ep:?} -> {next_ep:?}"
                );
            }
            cur_s = next_s;
            cur_ep = next_ep;
        }

        // 2) resolve_series_entry always terminates, emits <= count files, and never
        //    duplicates any (season, episode) or file hash.
        let resolved = resolve_series_entry(&view, &index, sp_id);
        prop_assert!(resolved.len() <= usize::from(count));
        let mut seen_hashes = BTreeSet::new();
        for (slot, rf) in resolved.iter().enumerate() {
            prop_assert_eq!(rf.slot_index, slot);
            prop_assert_eq!(rf.entry_id, PlaylistEntryId::Series(sp_id));
            prop_assert!(seen_hashes.insert(rf.hash), "duplicate file in resolved window");
        }
    }
}

// ===========================================================================
// 2. Variant resolution, pinning, Levenshtein chaining, gap-stopping, cache
// ===========================================================================

#[test]
fn pinned_slot0_stays_pinned_and_chains_release_group_across_window() {
    let mut state = CrdtState::new();
    let mut t = 1u64;
    let s1 = AniDbSeriesId(500);
    set_season(&mut state, &mut t, s1, Some(12), &[]);

    // Two competing release groups for eps 1, 2, 3.
    let sub_ep1 = hash(1);
    let judas_ep1 = hash(2);
    let sub_ep2 = hash(3);
    let judas_ep2 = hash(4);
    let sub_ep3 = hash(5);
    let judas_ep3 = hash(6);

    add_catalog_episode(
        &mut state,
        &mut t,
        sub_ep1,
        s1,
        "1",
        "[SubsPlease] Frieren - 01 (1080p).mkv",
        1_400,
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        sub_ep2,
        s1,
        "2",
        "[SubsPlease] Frieren - 02 (1080p).mkv",
        1_400,
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        judas_ep2,
        s1,
        "2",
        "[Judas] Frieren - 02 (HEVC).mkv",
        500,
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        sub_ep3,
        s1,
        "3",
        "[SubsPlease] Frieren - 03 (1080p).mkv",
        1_400,
    );
    add_catalog_episode(
        &mut state,
        &mut t,
        judas_ep3,
        s1,
        "3",
        "[Judas] Frieren - 03 (HEVC).mkv",
        500,
    );

    let sp = SeriesPlaylistId(42);
    state.add_series_after(
        SERVER,
        || {
            t += 1;
            ts(t)
        },
        None,
        sp,
        UserId::new("kim"),
        SeriesCursor {
            season: s1,
            episode: Some(EpisodeKey::regular(1)),
            selected_file: Some(sub_ep1),
            reference_filename: None,
        },
        3,
    );

    // Later, an alphabetically-earlier encode arrives for ep 1.
    add_catalog_episode(
        &mut state,
        &mut t,
        judas_ep1,
        s1,
        "1",
        "[Judas] Frieren - 01 (HEVC).mkv",
        500,
    );

    let view = state.view();
    let mut cache = CatalogEpisodeIndexCache::new();
    let resolved = resolve_playlist_files(&view, cache.get(&view));
    let hashes: Vec<Ed2kHash> = resolved.iter().map(|r| r.hash).collect();

    // Slot 0 MUST stay pinned to sub_ep1 (not flipped to judas_ep1!),
    // and slots 1 & 2 MUST chain the [SubsPlease] release group via Levenshtein.
    assert_eq!(hashes, vec![sub_ep1, sub_ep2, sub_ep3]);
    assert_eq!(resolved, resolve_playlist_files_uncached(&view));
    assert_eq!(cache.recomputes(), 1);

    // A 10Hz playback position tick must NOT invalidate the catalog cache.
    t += 1;
    state.set_playback_position(
        A1,
        ts(t),
        UserId::new("kim"),
        dessplay_core::types::PlaybackPosition {
            position_millis: 42_000,
            timestamp: ts(t),
            file: sub_ep1,
        },
    );
    let view_tick = state.view();
    let resolved_tick = resolve_playlist_files(&view_tick, cache.get(&view_tick));
    assert_eq!(resolved_tick, resolved);
    assert_eq!(
        cache.recomputes(),
        1,
        "position tick must not rebuild index"
    );

    // Cache hit returns identical projection, and mutating catalog invalidates it.
    let sub_ep4 = hash(7);
    add_catalog_episode(
        &mut state,
        &mut t,
        sub_ep4,
        s1,
        "4",
        "[SubsPlease] Frieren - 04 (1080p).mkv",
        1_400,
    );
    t += 1;
    state.set_series_count(SERVER, ts(t), sp, 4);
    let view2 = state.view();
    let resolved2 = resolve_playlist_files(&view2, cache.get(&view2));
    assert_eq!(cache.recomputes(), 2, "catalog mutation must rebuild index");
    assert_eq!(
        resolved2.iter().map(|r| r.hash).collect::<Vec<_>>(),
        vec![sub_ep1, sub_ep2, sub_ep3, sub_ep4]
    );
    assert_eq!(resolved2, resolve_playlist_files_uncached(&view2));
}

#[test]
fn resolve_series_entry_stops_at_missing_episode_gap_and_respects_count_defaults() {
    let mut state = CrdtState::new();
    let mut t = 1u64;
    let s1 = AniDbSeriesId(77);
    set_season(&mut state, &mut t, s1, Some(12), &[]);
    // Ep 1 and ep 3 exist; ep 2 is missing.
    add_catalog_episode(&mut state, &mut t, hash(1), s1, "1", "Gap - 01.mkv", 100);
    add_catalog_episode(&mut state, &mut t, hash(3), s1, "3", "Gap - 03.mkv", 100);

    let sp = SeriesPlaylistId(7);
    // Write structural entry and cursor, WITHOUT writing series_count:
    // default count must be 1.
    t += 1;
    state.set_series_cursor(
        SERVER,
        ts(t),
        sp,
        SeriesCursor {
            season: s1,
            episode: Some(EpisodeKey::regular(1)),
            selected_file: None,
            reference_filename: None,
        },
    );
    t += 1;
    state.push_series_entry(SERVER, ts(t), sp, UserId::new("kim"), s1);

    let view = state.view();
    assert_eq!(view.series_count_of(sp), 1);
    let idx = CatalogEpisodeIndex::build(&view);
    let res1 = resolve_series_entry(&view, &idx, sp);
    assert_eq!(res1.len(), 1);
    assert_eq!(res1[0].hash, hash(1));

    // Raise N to 3: must STILL stop at ep 1 (never jump over missing ep 2 to ep 3!).
    t += 1;
    state.set_series_count(SERVER, ts(t), sp, 3);
    let view = state.view();
    let idx = CatalogEpisodeIndex::build(&view);
    let res3 = resolve_series_entry(&view, &idx, sp);
    assert_eq!(res3.len(), 1);
    assert_eq!(res3[0].hash, hash(1));

    // Drop N to 0: resolves to empty.
    t += 1;
    state.set_series_count(SERVER, ts(t), sp, 0);
    let view = state.view();
    let idx = CatalogEpisodeIndex::build(&view);
    assert!(resolve_series_entry(&view, &idx, sp).is_empty());
}

#[test]
fn pick_variant_tiebreaks_deterministically_by_filename_then_hash() {
    use dessplay_core::series_order::CatalogFileRef;
    let c1 = CatalogFileRef {
        hash: hash(2),
        filename: "Show - 02 [BBB].mkv".into(),
        size_bytes: 100,
    };
    let c2 = CatalogFileRef {
        hash: hash(1),
        filename: "Show - 02 [BBB].mkv".into(),
        size_bytes: 100,
    };
    let c3 = CatalogFileRef {
        hash: hash(3),
        filename: "Show - 02 [AAA].mkv".into(),
        size_bytes: 100,
    };
    // No reference filename: filename tiebreak picks [AAA].
    assert_eq!(
        pick_variant(&[c1.clone(), c2.clone(), c3.clone()], None)
            .unwrap()
            .hash,
        hash(3)
    );
    // Identical filenames: Ed2kHash tiebreak picks hash(1) < hash(2), regardless of slice order.
    assert_eq!(
        pick_variant(&[c1.clone(), c2.clone()], Some("Show - 01 [BBB].mkv"))
            .unwrap()
            .hash,
        hash(1)
    );
    assert_eq!(
        pick_variant(&[c2, c1], Some("Show - 01 [BBB].mkv"))
            .unwrap()
            .hash,
        hash(1)
    );
}

// ===========================================================================
// 3. next_playable_after
// ===========================================================================

#[test]
fn next_playable_after_skips_zero_count_and_parked_series_and_stops_at_end() {
    let mut state = CrdtState::new();
    let mut t = 1u64;
    let s_a = AniDbSeriesId(1);
    let s_b = AniDbSeriesId(2);
    let s_c = AniDbSeriesId(3);
    let s_d = AniDbSeriesId(4);
    for s in [s_a, s_b, s_c, s_d] {
        set_season(&mut state, &mut t, s, Some(12), &[]);
    }
    add_catalog_episode(&mut state, &mut t, hash(1), s_a, "1", "A - 01.mkv", 100);
    add_catalog_episode(&mut state, &mut t, hash(2), s_b, "1", "B - 01.mkv", 100);
    // s_c has NO files in catalog (parked)
    add_catalog_episode(&mut state, &mut t, hash(4), s_d, "1", "D - 01.mkv", 100);

    let sp_a = SeriesPlaylistId(1);
    let sp_b = SeriesPlaylistId(2);
    let sp_c = SeriesPlaylistId(3);
    let sp_d = SeriesPlaylistId(4);
    let standalone = hash(99);

    let add_s =
        |state: &mut CrdtState, t: &mut u64, sp: SeriesPlaylistId, s: AniDbSeriesId, count: u16| {
            state.add_series_after(
                SERVER,
                || {
                    *t += 1;
                    ts(*t)
                },
                state.playlist_entries().last().map(|e| e.id).as_ref(),
                sp,
                UserId::new("kim"),
                SeriesCursor {
                    season: s,
                    episode: Some(EpisodeKey::regular(1)),
                    selected_file: None,
                    reference_filename: None,
                },
                count,
            );
        };

    // Playlist order: Series A (N=1) -> Series B (N=0) -> Series C (parked, N=1) -> File(99) -> Series D (N=1)
    add_s(&mut state, &mut t, sp_a, s_a, 1);
    add_s(&mut state, &mut t, sp_b, s_b, 0);
    add_s(&mut state, &mut t, sp_c, s_c, 1);
    t += 1;
    state.push_playlist_entry(
        SERVER,
        ts(t),
        NewPlaylistEntry {
            hash: standalone,
            added_by: UserId::new("kim"),
            filename: "Standalone.mkv".into(),
            size_bytes: 500,
            duration_millis: None,
        },
    );
    add_s(&mut state, &mut t, sp_d, s_d, 1);

    let view = state.view();
    let idx = CatalogEpisodeIndex::build(&view);

    // After Series A -> skips B (N=0) and C (parked) -> lands on File(99).
    assert_eq!(
        next_playable_after(&view, &idx, PlaylistEntryId::Series(sp_a)),
        Some(NowPlaying::file(standalone))
    );
    // After File(99) -> lands on Series D ep 1.
    assert_eq!(
        next_playable_after(&view, &idx, PlaylistEntryId::File(standalone)),
        Some(NowPlaying::series(sp_d, hash(4)))
    );
    // After Series D (last) -> None (never wraps around).
    assert_eq!(
        next_playable_after(&view, &idx, PlaylistEntryId::Series(sp_d)),
        None
    );

    // Also test find_existing_series_for_franchise.
    assert_eq!(find_existing_series_for_franchise(&view, s_b), Some(sp_b));
    assert_eq!(
        find_existing_series_for_franchise(&view, AniDbSeriesId(999)),
        None
    );
}

// ===========================================================================
// 4. Split-map non-clobbering & CRDT convergence
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(proptest_cases(128)))]

    /// Concurrent edits to different aspects of the SAME series entry
    /// (client 1 reorders it via move, server advances `series_cursor` on EOF,
    /// client 2 adjusts `series_count` via `+/-`, client 3 writes
    /// `file_duration`) MUST NEVER clobber one another, and all replicas must
    /// converge identically regardless of delivery order — including equal
    /// timestamps!
    #[test]
    fn split_maps_never_clobber_under_concurrent_edits(
        t_move in 10u64..15,
        t_cursor in 10u64..15,
        t_count in 10u64..15,
        t_dur in 10u64..15,
        new_count in 0u16..=5,
        perm in 0usize..24,
    ) {
        let s1 = AniDbSeriesId(10);
        let sp = SeriesPlaylistId(1);
        let anchor_file = hash(100);
        let ep1 = hash(1);
        let ep2 = hash(2);

        // Shared initial state: [Series(sp) at ep1 N=1, File(anchor_file)].
        let mut base = CrdtState::new();
        let mut t = 1u64;
        set_season(&mut base, &mut t, s1, Some(12), &[]);
        add_catalog_episode(&mut base, &mut t, ep1, s1, "1", "Show - 01.mkv", 100);
        add_catalog_episode(&mut base, &mut t, ep2, s1, "2", "Show - 02.mkv", 100);
        base.add_series_after(
            SERVER,
            || {
                t += 1;
                ts(t)
            },
            None,
            sp,
            UserId::new("kim"),
            SeriesCursor {
                season: s1,
                episode: Some(EpisodeKey::regular(1)),
                selected_file: Some(ep1),
                reference_filename: Some("Show - 01.mkv".into()),
            },
            1,
        );
        t += 1;
        base.push_playlist_entry(
            SERVER,
            ts(t),
            NewPlaylistEntry {
                hash: anchor_file,
                added_by: UserId::new("kim"),
                filename: "Other.mkv".into(),
                size_bytes: 100,
                duration_millis: None,
            },
        );

        // Four replicas make concurrent edits starting from `base`.
        let mut r_move = base.clone();
        let op_move = r_move
            .move_playlist_entry_after(
                A1,
                ts(t_move),
                PlaylistEntryId::Series(sp),
                Some(&PlaylistEntryId::File(anchor_file)),
            )
            .unwrap();

        let mut r_server = base.clone();
        let new_cursor = SeriesCursor {
            season: s1,
            episode: Some(EpisodeKey::regular(2)),
            selected_file: Some(ep2),
            reference_filename: Some("Show - 02.mkv".into()),
        };
        let op_cursor = r_server.set_series_cursor(SERVER, ts(t_cursor), sp, new_cursor.clone());

        let mut r_count = base.clone();
        let op_count = r_count.set_series_count(A2, ts(t_count), sp, new_count);

        let mut r_dur = base.clone();
        let dur = NonZeroU64::new(1_500_000).unwrap();
        let op_dur = r_dur.set_file_duration(A3, ts(t_dur), ep2, dur);

        // Build all 4 ops and apply in two different permutations (chosen by `perm`).
        let ops: [CrdtOp; 4] = [op_move, op_cursor, op_count, op_dur];
        let perms: [[usize; 4]; 24] = [
            [0, 1, 2, 3], [0, 1, 3, 2], [0, 2, 1, 3], [0, 2, 3, 1], [0, 3, 1, 2], [0, 3, 2, 1],
            [1, 0, 2, 3], [1, 0, 3, 2], [1, 2, 0, 3], [1, 2, 3, 0], [1, 3, 0, 2], [1, 3, 2, 0],
            [2, 0, 1, 3], [2, 0, 3, 1], [2, 1, 0, 3], [2, 1, 3, 0], [2, 3, 0, 1], [2, 3, 1, 0],
            [3, 0, 1, 2], [3, 0, 2, 1], [3, 1, 0, 2], [3, 1, 2, 0], [3, 2, 0, 1], [3, 2, 1, 0],
        ];
        let order_a = perms[perm % 24];
        let order_b = perms[(perm + 13) % 24];

        let mut rep_a = base.clone();
        for &i in &order_a {
            rep_a.apply(ops[i].clone());
        }
        let mut rep_b = base.clone();
        for &i in &order_b {
            rep_b.apply(ops[i].clone());
        }

        // Also check CvRDT merge convergence.
        let mut merged = r_move;
        merged.merge(r_server);
        merged.merge(r_count);
        merged.merge(r_dur);

        let view_a = rep_a.view();
        let view_b = rep_b.view();
        let view_m = merged.view();

        prop_assert_eq!(&view_a, &view_b);
        prop_assert_eq!(&view_a, &view_m);

        // ALL FOUR concurrent edits survived:
        // 1) Series moved after anchor_file
        let ids: Vec<PlaylistEntryId> = view_a.playlist.iter().map(|e| e.id).collect();
        prop_assert_eq!(ids, vec![PlaylistEntryId::File(anchor_file), PlaylistEntryId::Series(sp)]);
        // 2) Cursor advanced to ep2
        prop_assert_eq!(view_a.series_cursor_of(sp), Some(&new_cursor));
        // 3) Count updated to new_count
        prop_assert_eq!(view_a.series_count_of(sp), new_count);
        // 4) Duration recorded for ep2
        prop_assert_eq!(view_a.duration_of(ep2), Some(dur));
        // 5) Projected playlist files match on every replica
        prop_assert_eq!(
            resolve_playlist_files_uncached(&view_a),
            resolve_playlist_files_uncached(&view_b)
        );
    }
}

// ===========================================================================
// 5. One-time server migration: collapse_files_to_series
// ===========================================================================

#[test]
fn collapse_files_to_series_handles_multi_season_unlinked_all_watched_and_now_playing() {
    let mut state = CrdtState::new();
    let mut t = 1u64;

    // Franchise 1: S1 (2 eps) -> S2 (12 eps)
    let f1_s1 = AniDbSeriesId(10);
    let f1_s2 = AniDbSeriesId(20);
    set_season(
        &mut state,
        &mut t,
        f1_s1,
        Some(2),
        &[(RelationKind::Sequel, f1_s2)],
    );
    set_season(
        &mut state,
        &mut t,
        f1_s2,
        Some(12),
        &[(RelationKind::Prequel, f1_s1)],
    );

    // Franchise 2: all-watched show (12 eps)
    let f2 = AniDbSeriesId(30);
    set_season(&mut state, &mut t, f2, Some(12), &[]);

    let push_file = |state: &mut CrdtState,
                     t: &mut u64,
                     h: Ed2kHash,
                     name: &str,
                     dur: Option<u64>,
                     aid: Option<(AniDbSeriesId, &str)>,
                     watched: bool| {
        *t += 1;
        state.push_playlist_entry(
            A1,
            ts(*t),
            NewPlaylistEntry {
                hash: h,
                added_by: UserId::new("kim"),
                filename: name.into(),
                size_bytes: 1_000,
                duration_millis: dur.and_then(NonZeroU64::new),
            },
        );
        if let Some((series, epno)) = aid {
            *t += 1;
            state.set_anidb_metadata(
                SERVER,
                ts(*t),
                h,
                Some(AniDbMetadata {
                    source: MetadataSource::AniDb,
                    series_name: format!("Show {}", series.0),
                    series_id: Some(series),
                    episode_number: Some(epno.into()),
                }),
            );
        }
        if watched {
            *t += 1;
            state.set_watched(A1, ts(*t), h, true);
        }
    };

    // Playlist layout before migration:
    // 0: f1 S1 ep1 (watched)
    // 1: unlinked standalone file (unwatched)
    // 2: f1 S1 ep2 (unwatched)  <-- now_playing!
    // 3: f2 ep1 (watched)
    // 4: f2 ep2 (watched)
    // 5: f1 S2 ep1 (unwatched)
    push_file(
        &mut state,
        &mut t,
        hash(1),
        "F1 - 01.mkv",
        Some(1_400_000),
        Some((f1_s1, "1")),
        true,
    );
    push_file(
        &mut state,
        &mut t,
        hash(2),
        "Unlinked.mkv",
        Some(900_000),
        None,
        false,
    );
    push_file(
        &mut state,
        &mut t,
        hash(3),
        "F1 - 02.mkv",
        Some(1_410_000),
        Some((f1_s1, "2")),
        false,
    );
    push_file(
        &mut state,
        &mut t,
        hash(4),
        "F2 - 01.mkv",
        Some(1_420_000),
        Some((f2, "1")),
        true,
    );
    push_file(
        &mut state,
        &mut t,
        hash(5),
        "F2 - 02.mkv",
        Some(1_430_000),
        Some((f2, "2")),
        true,
    );
    push_file(
        &mut state,
        &mut t,
        hash(6),
        "F1 S2 - 01.mkv",
        Some(1_440_000),
        Some((f1_s2, "1")),
        false,
    );

    t += 1;
    state.set_now_playing(SERVER, ts(t), Some(NowPlaying::file(hash(3))));

    let watched_before = state.view().watched.clone();
    let mut stamp = || {
        t += 1;
        ts(t)
    };
    let ops = collapse_files_to_series(&mut state, SERVER, &mut stamp);
    assert!(!ops.is_empty());

    let view = state.view();
    let f1_id = derive_migrated_series_id(f1_s1);
    let f2_id = derive_migrated_series_id(f2);

    // Order must be: [Unlinked(hash(2)), Series(f1_id) at old idx 2, Series(f2_id) at old idx 4]
    let ids: Vec<PlaylistEntryId> = view.playlist.iter().map(|e| e.id).collect();
    assert_eq!(
        ids,
        vec![
            PlaylistEntryId::File(hash(2)),
            PlaylistEntryId::Series(f1_id),
            PlaylistEntryId::Series(f2_id),
        ]
    );

    // Franchise 1: cursor at S1 ep 2 (now_playing), N = 2 (S1 ep 2 + S2 ep 1).
    let f1_cur = view.series_cursor_of(f1_id).unwrap();
    assert_eq!(f1_cur.season, f1_s1);
    assert_eq!(f1_cur.episode, Some(EpisodeKey::regular(2)));
    assert_eq!(f1_cur.selected_file, Some(hash(3)));
    assert_eq!(view.series_count_of(f1_id), 2);

    // now_playing preserved and rewritten to NowPlaying::series(f1_id, hash(3)).
    assert_eq!(
        view.now_playing_pair(),
        Some(NowPlaying::series(f1_id, hash(3)))
    );

    // Franchise 2 (all watched): parked at next episode (ep 3) with N = 0!
    let f2_cur = view.series_cursor_of(f2_id).unwrap();
    assert_eq!(f2_cur.season, f2);
    assert_eq!(f2_cur.episode, Some(EpisodeKey::regular(3)));
    assert_eq!(f2_cur.selected_file, None);
    assert_eq!(view.series_count_of(f2_id), 0);

    // Watched flags preserved verbatim.
    assert_eq!(view.watched, watched_before);

    // File catalog and durations backfilled for every collapsed file.
    for (h, expected_dur) in [
        (hash(1), 1_400_000),
        (hash(3), 1_410_000),
        (hash(4), 1_420_000),
        (hash(5), 1_430_000),
        (hash(6), 1_440_000),
    ] {
        assert!(
            view.file_catalog.contains_key(&h),
            "missing catalog for {h:?}"
        );
        assert_eq!(view.duration_of(h), NonZeroU64::new(expected_dur));
    }

    // Running collapse_files_to_series a second time is a no-op!
    let ops2 = collapse_files_to_series(&mut state, SERVER, &mut stamp);
    assert!(ops2.is_empty(), "migration must be idempotent");
}

#[derive(Clone, Debug)]
struct LegacyRowSpec {
    /// None = unlinked; Some((season_idx 0..4, ep 1..=6))
    link: Option<(u8, u8)>,
    watched: bool,
    has_duration: bool,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(proptest_cases(128)))]

    /// Over arbitrary legacy playlists (mixed linked franchises, unlinked
    /// files, watched flags, durations, optional now_playing):
    /// - unlinked files remain standalone in identical relative order;
    /// - every AniDB-linked franchise collapses to exactly one Series entry;
    /// - watched flags are preserved verbatim;
    /// - collapsed files' catalog & duration are preserved;
    /// - now_playing hash is preserved and points to a live entry;
    /// - running collapse a second time emits 0 ops.
    #[test]
    fn collapse_files_to_series_invariants_and_idempotency(
        rows in proptest::collection::vec(
            (
                proptest::option::of((0u8..4, 1u8..=6)),
                any::<bool>(),
                any::<bool>(),
            )
                .prop_map(|(link, watched, has_duration)| LegacyRowSpec {
                    link,
                    watched,
                    has_duration,
                }),
            0..14,
        ),
        now_playing_idx in proptest::option::of(0usize..14),
    ) {
        let mut state = CrdtState::new();
        let mut t = 1u64;

        // Wire two franchises: (10 -> 11) and (20 -> 21).
        let seasons = [
            AniDbSeriesId(10),
            AniDbSeriesId(11),
            AniDbSeriesId(20),
            AniDbSeriesId(21),
        ];
        set_season(&mut state, &mut t, seasons[0], Some(6), &[(RelationKind::Sequel, seasons[1])]);
        set_season(&mut state, &mut t, seasons[1], Some(6), &[(RelationKind::Prequel, seasons[0])]);
        set_season(&mut state, &mut t, seasons[2], Some(6), &[(RelationKind::Sequel, seasons[3])]);
        set_season(&mut state, &mut t, seasons[3], Some(6), &[(RelationKind::Prequel, seasons[2])]);

        let mut expected_unlinked = Vec::new();
        let mut expected_franchise_roots = BTreeSet::new();
        let mut expected_durations = BTreeMap::new();

        for (i, row) in rows.iter().enumerate() {
            let h = hash(i as u16 + 1);
            let dur = row.has_duration.then(|| NonZeroU64::new(1_000_000 + i as u64).unwrap());
            t += 1;
            state.push_playlist_entry(
                A1,
                ts(t),
                NewPlaylistEntry {
                    hash: h,
                    added_by: UserId::new("kim"),
                    filename: format!("row_{i}.mkv"),
                    size_bytes: 500 + i as u64,
                    duration_millis: dur,
                },
            );
            if let Some(d) = dur {
                expected_durations.insert(h, d);
            }
            if let Some((s_idx, ep)) = row.link {
                let aid = seasons[s_idx as usize];
                let root = if s_idx < 2 { seasons[0] } else { seasons[2] };
                expected_franchise_roots.insert(root);
                t += 1;
                state.set_anidb_metadata(
                    SERVER,
                    ts(t),
                    h,
                    Some(AniDbMetadata {
                        source: MetadataSource::AniDb,
                        series_name: format!("Show {}", aid.0),
                        series_id: Some(aid),
                        episode_number: Some(ep.to_string()),
                    }),
                );
            } else {
                expected_unlinked.push(h);
            }
            if row.watched {
                t += 1;
                state.set_watched(A1, ts(t), h, true);
            }
        }

        let np_hash = now_playing_idx
            .filter(|&idx| idx < rows.len())
            .map(|idx| hash(idx as u16 + 1));
        if let Some(h) = np_hash {
            t += 1;
            state.set_now_playing(SERVER, ts(t), Some(NowPlaying::file(h)));
        }

        let watched_before = state.view().watched.clone();
        let mut stamp = || {
            t += 1;
            ts(t)
        };
        let ops = collapse_files_to_series(&mut state, SERVER, &mut stamp);
        prop_assert_eq!(ops.is_empty(), expected_franchise_roots.is_empty());

        let view = state.view();

        // 1) Unlinked files remain standalone in identical relative order.
        let actual_unlinked: Vec<Ed2kHash> = view
            .playlist
            .iter()
            .filter_map(|e| e.hash())
            .collect();
        prop_assert_eq!(actual_unlinked, expected_unlinked);

        // 2) Every linked franchise has exactly one Series entry (and no duplicates).
        let actual_series: BTreeSet<SeriesPlaylistId> = view
            .playlist
            .iter()
            .filter_map(|e| e.series_id())
            .collect();
        let expected_series: BTreeSet<SeriesPlaylistId> = expected_franchise_roots
            .iter()
            .map(|&r| derive_migrated_series_id(r))
            .collect();
        prop_assert_eq!(&actual_series, &expected_series);

        // 3) Watched flags untouched.
        prop_assert_eq!(&view.watched, &watched_before);

        // 4) Every file's known duration and filename survived.
        for (h, d) in &expected_durations {
            prop_assert_eq!(view.duration_of(*h), Some(*d));
            prop_assert!(view.filename_of(*h).is_some());
        }

        // 5) now_playing hash preserved and its entry exists on the playlist.
        if let Some(h) = np_hash {
            let np = view.now_playing_pair().expect("now_playing must survive");
            prop_assert_eq!(np.file, h);
            prop_assert!(
                view.playlist.iter().any(|e| e.id == np.entry),
                "now_playing entry {:?} not on migrated playlist",
                np.entry
            );
        }

        // 6) Idempotency: second run emits 0 ops and leaves view identical.
        let ops2 = collapse_files_to_series(&mut state, SERVER, &mut stamp);
        prop_assert!(ops2.is_empty());
        prop_assert_eq!(state.view(), view);
    }
}
