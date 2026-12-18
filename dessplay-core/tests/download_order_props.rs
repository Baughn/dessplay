//! Properties of `derive::anchored_download_order`: it permutes the
//! playlist, puts the anchor first, keeps after-anchor entries in
//! playlist order ahead of everything behind the anchor, and walks the
//! behind-anchor tail nearest-first.

use dessplay_core::CrdtState;
use dessplay_core::derive::{anchored_download_order, anchored_download_order_for_entry};
use dessplay_core::playlist::NewPlaylistEntry;
use dessplay_core::series_order::{ResolvedPlaylistFile, resolve_playlist_files_uncached};
use dessplay_core::types::{
    ActorId, Ed2kHash, PlaylistEntryId, SeriesPlaylistId, SharedTimestamp, UserId,
};
use proptest::prelude::*;

fn playlist_of(n: u8) -> Vec<ResolvedPlaylistFile> {
    let mut state = CrdtState::new();
    for i in 1..=n {
        state.push_playlist_entry(
            ActorId::SERVER,
            SharedTimestamp(i as u64),
            NewPlaylistEntry {
                hash: Ed2kHash([i; 16]),
                added_by: UserId::new("prop"),
                filename: format!("ep{i}.mkv"),
                size_bytes: 1,
                duration_millis: None,
            },
        );
    }
    resolve_playlist_files_uncached(&state.view())
}

proptest! {
    #[test]
    fn anchored_order_is_a_permutation_ranked_around_the_anchor(
        n in 0u8..30,
        // Deliberately allowed to exceed the playlist (unknown anchor) —
        // that case must degrade to plain playlist order.
        anchor in proptest::option::of(1u8..40),
    ) {
        let playlist = playlist_of(n);
        let order = anchored_download_order(&playlist, anchor.map(|a| Ed2kHash([a; 16])));

        // Permutation: same entries, nothing dropped or invented.
        let mut got: Vec<Ed2kHash> = order.iter().map(|e| e.hash).collect();
        let mut want: Vec<Ed2kHash> = playlist.iter().map(|e| e.hash).collect();
        got.sort();
        want.sort();
        prop_assert_eq!(&got, &want);

        let anchor_index = anchor
            .filter(|&a| a >= 1 && a <= n)
            .map(|a| (a - 1) as usize);
        match anchor_index {
            None => {
                // No (or unknown) anchor: plain playlist order.
                let got: Vec<Ed2kHash> = order.iter().map(|e| e.hash).collect();
                let want: Vec<Ed2kHash> = playlist.iter().map(|e| e.hash).collect();
                prop_assert_eq!(got, want);
            }
            Some(i) => {
                // Anchor first; then after-anchor in playlist order
                // (monotone by distance); then before-anchor reversed
                // (nearest-first). Concretely the whole ranking is
                // [i..n) ++ rev([0..i)), which encodes all three claims.
                let want: Vec<Ed2kHash> = playlist[i..]
                    .iter()
                    .chain(playlist[..i].iter().rev())
                    .map(|e| e.hash)
                    .collect();
                let got: Vec<Ed2kHash> = order.iter().map(|e| e.hash).collect();
                prop_assert_eq!(got, want);
            }
        }
    }
}

#[test]
fn anchored_order_deduplicates_shared_hashes_and_prefers_matching_entry() {
    let h = |i: u8| Ed2kHash([i; 16]);
    let s1 = PlaylistEntryId::Series(SeriesPlaylistId(1));
    let f2 = PlaylistEntryId::File(h(2));
    let f3 = PlaylistEntryId::File(h(3));
    let make = |entry_id, hash, slot_index| ResolvedPlaylistFile {
        entry_id,
        hash,
        filename: format!("ep{}.mkv", hash.0[0]),
        size_bytes: 1,
        duration_millis: None,
        slot_index,
    };
    // h(2) appears both inside s1 (at index 1) and as standalone f2 (at index 3).
    let files = vec![
        make(s1, h(1), 0),
        make(s1, h(2), 1),
        make(f3, h(3), 0),
        make(f2, h(2), 0),
    ];

    // Anchoring on (f2, h(2)) starts at index 3, then walks backwards [3, 2, 1(dup), 0].
    let by_entry = anchored_download_order_for_entry(&files, Some(f2), Some(h(2)));
    let hashes: Vec<u8> = by_entry.iter().map(|e| e.hash.0[0]).collect();
    assert_eq!(hashes, vec![2, 3, 1]);
    assert_eq!(by_entry[0].entry_id, f2);

    // Anchoring on (s1, h(2)) starts at index 1, then [1, 2, 3(dup), 0].
    let by_series = anchored_download_order_for_entry(&files, Some(s1), Some(h(2)));
    let hashes: Vec<u8> = by_series.iter().map(|e| e.hash.0[0]).collect();
    assert_eq!(hashes, vec![2, 3, 1]);
    assert_eq!(by_series[0].entry_id, s1);
}
