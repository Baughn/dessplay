//! Pure season-tree ordering, episode/specials/sequel walking,
//! deterministic multi-variant selection, and playlist file projection.
//!
//! Shared by the client UI (`EpisodeBrowser`, `PlaylistPane`), session
//! download/prefetch planning, the seeder, and the rendezvous server's
//! authoritative EOF transition — one implementation so none can drift.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use crate::episode_parse;
use crate::franchise::{self, Franchise};
use crate::state::StateView;
use crate::types::{
    AniDbSeriesId, Ed2kHash, EpisodeKey, NowPlaying, PlaylistEntryId, PlaylistEntryKind,
    RelationKind, SeriesCursor, SeriesPlaylistId,
};

// ---- Episode sorting (shared with EpisodeBrowser) --------------------

/// One token of a natural-order parse: numeric runs compare as numbers,
/// text runs case-insensitively. Deriving `Ord` puts `Num` before `Text`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum NatToken {
    Num(u64),
    Text(String),
}

/// Split a string into natural-order tokens so "ep 2" sorts before "ep 10".
fn natural_tokens(s: &str) -> Vec<NatToken> {
    let mut tokens = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut n: u64 = 0;
            while let Some(&d) = chars.peek() {
                let Some(digit) = d.to_digit(10) else { break };
                n = n.saturating_mul(10).saturating_add(u64::from(digit));
                chars.next();
            }
            tokens.push(NatToken::Num(n));
        } else {
            let mut text = String::new();
            while let Some(&t) = chars.peek() {
                if t.is_ascii_digit() {
                    break;
                }
                text.extend(t.to_lowercase());
                chars.next();
            }
            tokens.push(NatToken::Text(text));
        }
    }
    tokens
}

/// Sort key for ordering episodes within a season. Compared field by field
/// in declaration order (derived `Ord`).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct EpisodeSortKey {
    /// `false` (a number was parsed) sorts before `true`.
    unnumbered: bool,
    /// Regular=0, special "S"=1, credit "C"=2, trailer "T"=3, parody/promo
    /// "P"=4, anything else=5.
    category: u8,
    /// The numeric part of the episode number.
    number: u64,
    /// Natural-order parse of the display label; final tiebreak, and the
    /// sole ordering for unnumbered episodes.
    fallback: Vec<NatToken>,
}

/// Sort key for ordering episodes within a season.
///
/// Topological by AniDB episode number when known: regular episodes
/// (numeric, no prefix) first in numeric order, then specials (`S`),
/// credits (`C`), trailers (`T`), parodies/promos (`P`), then anything
/// else — each group in numeric order. Unnumbered episodes sort after
/// numbered ones by a natural-order parse of the display label.
pub fn episode_sort_key(episode_number: Option<&str>, label: &str) -> EpisodeSortKey {
    let fallback = natural_tokens(label);
    match episode_parse::parse_anidb_epno(episode_number) {
        Some((category, number)) => EpisodeSortKey {
            unnumbered: false,
            category,
            number,
            fallback,
        },
        None => EpisodeSortKey {
            unnumbered: true,
            category: 0,
            number: 0,
            fallback,
        },
    }
}

// ---- Season tree (shared with EpisodeBrowser & migration) ------------

/// The episode browser's season order for a franchise (proposal
/// 2026-08-28): the main line in prequel-chain order, with each side
/// branch — a member attached to a main-line season by a non-chain
/// structural edge (`SideStory` / `Summary` / `AlternativeVersion`, or
/// the reverse `ParentStory` / `FullStory`) — indented one level directly
/// under the season it attaches to. A branch that is itself a chain stays
/// together in its own chain order. Members AniDB chains as
/// `Sequel`/`Prequel` — OVAs included — are main line. Only
/// `franchise.series` (members with known files) are placed.
///
/// Returns `(series, depth)` with depth `0` for the main line, `1` for a
/// branch. Deterministic: chains order by their root's year then id, then
/// season ordinal; branches under one parent by ordinal then id.
pub fn season_tree(view: &StateView, franchise: &Franchise) -> Vec<(AniDbSeriesId, u8)> {
    let members: BTreeSet<AniDbSeriesId> = franchise.series.iter().copied().collect();
    let chain_root = |series: AniDbSeriesId| {
        let mut seen = BTreeSet::from([series]);
        let mut current = series;
        while let Some(relations) = view.series_relations.get(&current) {
            let Some(prequel) = relations
                .relations
                .iter()
                .filter(|r| r.kind == RelationKind::Prequel)
                .map(|r| r.target)
                .min()
            else {
                break;
            };
            if !seen.insert(prequel) {
                break;
            }
            current = prequel;
        }
        current
    };
    let attach_parent = |root: AniDbSeriesId| -> Option<AniDbSeriesId> {
        let up = view
            .series_relations
            .get(&root)
            .into_iter()
            .flat_map(|r| r.relations.iter())
            .filter(|r| matches!(r.kind, RelationKind::ParentStory | RelationKind::FullStory))
            .map(|r| r.target);
        let down = members.iter().copied().filter(|member| {
            view.series_relations.get(member).is_some_and(|r| {
                r.relations.iter().any(|r| {
                    r.target == root
                        && matches!(
                            r.kind,
                            RelationKind::SideStory
                                | RelationKind::Summary
                                | RelationKind::AlternativeVersion
                        )
                })
            })
        });
        up.chain(down)
            .filter(|parent| *parent != root && members.contains(parent))
            .min()
    };
    let year = |series: AniDbSeriesId| {
        view.series_relations
            .get(&series)
            .and_then(|r| r.year)
            .unwrap_or(u16::MAX)
    };

    let mut main: Vec<(u16, AniDbSeriesId, u32, AniDbSeriesId)> = Vec::new();
    let mut branches: BTreeMap<AniDbSeriesId, Vec<(u32, AniDbSeriesId)>> = BTreeMap::new();
    for member in &members {
        let root = chain_root(*member);
        let ordinal = franchise::season_ordinal(view, *member);
        match attach_parent(root) {
            Some(parent) if parent != *member => {
                branches.entry(parent).or_default().push((ordinal, *member));
            }
            _ => main.push((year(root), root, ordinal, *member)),
        }
    }
    let main_ids: BTreeSet<AniDbSeriesId> = main.iter().map(|(.., id)| *id).collect();
    for (parent, children) in std::mem::take(&mut branches) {
        if main_ids.contains(&parent) {
            branches.insert(parent, children);
        } else {
            for (ordinal, member) in children {
                main.push((
                    year(chain_root(member)),
                    chain_root(member),
                    ordinal,
                    member,
                ));
            }
        }
    }
    main.sort();
    let mut out = Vec::with_capacity(members.len());
    for (.., member) in main {
        out.push((member, 0));
        if let Some(mut children) = branches.remove(&member) {
            children.sort();
            out.extend(children.into_iter().map(|(_, child)| (child, 1)));
        }
    }
    out
}

// ---- Catalog episode index & memoized cache --------------------------

/// One cataloged file known to belong to an episode in a season.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CatalogFileRef {
    /// The file's ed2k root hash.
    pub hash: Ed2kHash,
    /// Original filename from `file_catalog`.
    pub filename: String,
    /// Size in bytes from `file_catalog`.
    pub size_bytes: u64,
}

/// Season → episode → candidate files index built from `anidb_metadata`
/// and `file_catalog`. Built once per catalog/metadata change via
/// [`CatalogEpisodeIndexCache`] so 10Hz playback-position ticks resolve
/// active series in O(active_series × N) without scanning the full
/// catalog.
#[derive(Clone, Default, Debug)]
pub struct CatalogEpisodeIndex {
    by_season: BTreeMap<AniDbSeriesId, BTreeMap<EpisodeKey, Vec<CatalogFileRef>>>,
    by_hash: BTreeMap<Ed2kHash, CatalogFileRef>,
}

impl CatalogEpisodeIndex {
    /// Build a fresh index from `view`'s `anidb_metadata` and
    /// `file_catalog`. Only files present in `file_catalog` enter the
    /// index (downstream download/playback requires `filename` and
    /// `size_bytes`).
    pub fn build(view: &StateView) -> Self {
        let mut by_season: BTreeMap<AniDbSeriesId, BTreeMap<EpisodeKey, Vec<CatalogFileRef>>> =
            BTreeMap::new();
        let mut by_hash: BTreeMap<Ed2kHash, CatalogFileRef> = BTreeMap::new();

        for (hash, cat) in &view.file_catalog {
            let file_ref = CatalogFileRef {
                hash: *hash,
                filename: cat.filename.clone(),
                size_bytes: cat.size_bytes,
            };
            by_hash.insert(*hash, file_ref.clone());

            let Some(Some(meta)) = view.anidb_metadata.get(hash) else {
                continue;
            };
            let Some(season) = meta.series_id else {
                continue;
            };
            let Some(ep_key) = EpisodeKey::from_anidb_epno(meta.episode_number.as_deref()) else {
                continue;
            };
            by_season
                .entry(season)
                .or_default()
                .entry(ep_key)
                .or_default()
                .push(file_ref);
        }

        // Canonicalize per-episode candidate order by (filename, hash).
        for episodes in by_season.values_mut() {
            for candidates in episodes.values_mut() {
                candidates.sort_by(|a, b| {
                    a.filename
                        .cmp(&b.filename)
                        .then_with(|| a.hash.cmp(&b.hash))
                });
            }
        }

        Self { by_season, by_hash }
    }

    /// All indexed episodes for `season`, if any.
    pub fn season_episodes(
        &self,
        season: AniDbSeriesId,
    ) -> Option<&BTreeMap<EpisodeKey, Vec<CatalogFileRef>>> {
        self.by_season.get(&season)
    }

    /// Candidate files for `(season, ep)` (empty slice if none exist).
    pub fn candidates(&self, season: AniDbSeriesId, ep: EpisodeKey) -> &[CatalogFileRef] {
        self.by_season
            .get(&season)
            .and_then(|eps| eps.get(&ep))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Look up a cataloged file by hash.
    pub fn file(&self, hash: Ed2kHash) -> Option<&CatalogFileRef> {
        self.by_hash.get(&hash)
    }

    /// The first `S` special (`category == 1`) present in `season`, if any.
    pub fn first_special(&self, season: AniDbSeriesId) -> Option<EpisodeKey> {
        self.by_season
            .get(&season)?
            .keys()
            .copied()
            .find(|k| k.is_special())
    }

    /// The next `S` special in `season` strictly after `current`, if any.
    pub fn next_special_after(&self, season: AniDbSeriesId, current: u64) -> Option<EpisodeKey> {
        self.by_season
            .get(&season)?
            .keys()
            .copied()
            .find(|k| k.is_special() && k.number > current)
    }

    /// Whether `season` holds any regular episode strictly above `current`.
    pub fn has_regular_above(&self, season: AniDbSeriesId, current: u64) -> bool {
        self.by_season
            .get(&season)
            .is_some_and(|eps| eps.keys().any(|k| k.is_regular() && k.number > current))
    }
}

/// Fingerprint the maps [`CatalogEpisodeIndex::build`] and the sequel
/// walker read — `anidb_metadata`, `file_catalog`, and `series_relations`.
/// Uses `FxHasher` (matching [`franchise::metadata_relations_fingerprint`])
/// so 10Hz position ticks reuse the cached index without scanning.
pub fn catalog_episode_fingerprint(view: &StateView) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    franchise::metadata_relations_fingerprint(view).hash(&mut hasher);
    for (hash, entry) in &view.file_catalog {
        hash.hash(&mut hasher);
        entry.hash(&mut hasher);
    }
    hasher.finish()
}

/// Memoizes [`CatalogEpisodeIndex`] across `StateView` snapshots.
#[derive(Default)]
pub struct CatalogEpisodeIndexCache {
    key: Option<u64>,
    index: CatalogEpisodeIndex,
    #[cfg(any(test, feature = "test-support"))]
    recomputes: usize,
}

impl CatalogEpisodeIndexCache {
    /// Create an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the current index, rebuilding only when `anidb_metadata`,
    /// `file_catalog`, or `series_relations` changed.
    pub fn get(&mut self, view: &StateView) -> &CatalogEpisodeIndex {
        let key = catalog_episode_fingerprint(view);
        if self.key != Some(key) {
            self.key = Some(key);
            #[cfg(any(test, feature = "test-support"))]
            {
                self.recomputes += 1;
            }
            self.index = CatalogEpisodeIndex::build(view);
        }
        &self.index
    }

    /// Number of full rebuilds performed (for perf regression tests).
    #[cfg(any(test, feature = "test-support"))]
    pub fn recomputes(&self) -> usize {
        self.recomputes
    }
}

// ---- Episode / specials / sequel walker & variant picker -------------

/// The direct `Sequel` season after `season` along AniDB's main line,
/// skipping anything in `visited` (cycle guard).
///
/// Checks both outgoing `RelationKind::Sequel` edges on `season` and the
/// symmetric reverse backstop (another season naming `season` as its
/// `Prequel`, for when `season`'s own relations row predates the sequel).
/// Never follows `SideStory`, `Summary`, `AlternativeVersion`,
/// `ParentStory`, `FullStory`, or non-structural edges.
///
/// Multiple sequels break ties deterministically by earliest air year
/// (unknown last), then lowest `AniDbSeriesId`.
pub fn direct_sequel(
    view: &StateView,
    season: AniDbSeriesId,
    visited: &BTreeSet<AniDbSeriesId>,
) -> Option<AniDbSeriesId> {
    let mut candidates: BTreeSet<AniDbSeriesId> = BTreeSet::new();
    if let Some(relations) = view.series_relations.get(&season) {
        for rel in &relations.relations {
            if rel.kind == RelationKind::Sequel
                && rel.target != season
                && !visited.contains(&rel.target)
            {
                candidates.insert(rel.target);
            }
        }
    }
    for (&other, relations) in &view.series_relations {
        if other == season || visited.contains(&other) {
            continue;
        }
        if relations
            .relations
            .iter()
            .any(|rel| rel.kind == RelationKind::Prequel && rel.target == season)
        {
            candidates.insert(other);
        }
    }
    candidates.into_iter().min_by_key(|target| {
        (
            view.series_relations
                .get(target)
                .and_then(|r| r.year)
                .unwrap_or(u16::MAX),
            target.0,
        )
    })
}

/// Compute the next `(season, episode)` after `(season, ep)` along the
/// auto-advance path:
/// `Regular eps → season's S specials → direct Sequel's Regular 1 → ...`
///
/// - Skips `C`/`T`/`P`/Other and `SideStory`/`Summary` branches.
/// - Returns `None` if `ep` itself is `C`/`T`/`P`/Other (manual pick;
///   never auto-advances into further extras).
/// - Never silently skips a missing regular episode: when the regular run
///   isn't finished yet, returns `(season, Regular (k + 1))` even if
///   unreleased/unindexed so the cursor parks waiting for it.
pub fn next_episode_cursor(
    view: &StateView,
    index: &CatalogEpisodeIndex,
    season: AniDbSeriesId,
    ep: EpisodeKey,
) -> Option<(AniDbSeriesId, EpisodeKey)> {
    let visited = BTreeSet::from([season]);
    next_episode_cursor_guarded(view, index, season, ep, &visited)
}

fn next_episode_cursor_guarded(
    view: &StateView,
    index: &CatalogEpisodeIndex,
    season: AniDbSeriesId,
    ep: EpisodeKey,
    visited: &BTreeSet<AniDbSeriesId>,
) -> Option<(AniDbSeriesId, EpisodeKey)> {
    if ep.is_regular() {
        let next_reg = EpisodeKey::regular(ep.number.saturating_add(1));
        // If ep k+1 is already in the catalog, always take it (even if
        // AniDB's episode_count was stale/low).
        if !index.candidates(season, next_reg).is_empty() {
            return Some((season, next_reg));
        }
        let total = view
            .series_relations
            .get(&season)
            .and_then(|r| r.episode_count)
            .map(u64::from);
        let regular_done = match total {
            Some(n) => ep.number >= n,
            // Ongoing / unknown total count: never jump prematurely to
            // specials or an announced sequel; wait for ep k+1.
            None => false,
        };
        if !regular_done {
            return Some((season, next_reg));
        }
        if let Some(first_s) = index.first_special(season) {
            return Some((season, first_s));
        }
        if let Some(sq) = direct_sequel(view, season, visited) {
            return Some((sq, EpisodeKey::regular(1)));
        }
        // Known regular run is finished, no cataloged specials, no sequel.
        return None;
    }

    if ep.is_special() {
        if let Some(next_s) = index.next_special_after(season, ep.number) {
            return Some((season, next_s));
        }
        if let Some(sq) = direct_sequel(view, season, visited) {
            return Some((sq, EpisodeKey::regular(1)));
        }
        return None;
    }

    // Credits / Trailers / Parodies / Other: manual pick only.
    None
}

/// Deterministically pick the best file variant for an episode from
/// `candidates` using only synced `StateView` data: minimum Levenshtein
/// distance to `ref_filename` (if provided), tie-broken by filename then
/// `Ed2kHash`.
pub fn pick_variant<'a>(
    candidates: &'a [CatalogFileRef],
    ref_filename: Option<&str>,
) -> Option<&'a CatalogFileRef> {
    candidates.iter().min_by(|a, b| {
        let da = ref_filename
            .map(|r| strsim::levenshtein(&a.filename, r))
            .unwrap_or(0);
        let db = ref_filename
            .map(|r| strsim::levenshtein(&b.filename, r))
            .unwrap_or(0);
        da.cmp(&db)
            .then_with(|| a.filename.cmp(&b.filename))
            .then_with(|| a.hash.cmp(&b.hash))
    })
}

/// Advance `cursor` by one episode (called by the server on EOF and by
/// one-time migration for all-watched series).
///
/// - For regular / `S` special cursors, computes the next
///   `(season, episode)` via [`next_episode_cursor`], resolves and pins
///   `selected_file` if present in `index` (matching `reference_filename`
///   via Levenshtein), or parks with `selected_file: None` while keeping
///   `reference_filename` so future arrivals still match the group's
///   release group.
/// - For `C`/`T`/`P`/Other or unnumbered (`episode: None`) cursors,
///   clears `episode` and `selected_file` (parked) rather than stepping
///   into credits/trailers or re-resolving the finished extra.
pub fn advance_series_cursor(
    view: &StateView,
    index: &CatalogEpisodeIndex,
    cursor: &SeriesCursor,
) -> SeriesCursor {
    let ref_filename = cursor
        .selected_file
        .and_then(|h| view.filename_of(h).map(str::to_owned))
        .or_else(|| cursor.reference_filename.clone());

    let Some(ep) = cursor.episode else {
        return SeriesCursor {
            season: cursor.season,
            episode: None,
            selected_file: None,
            reference_filename: ref_filename,
        };
    };

    let Some((next_season, next_ep)) = next_episode_cursor(view, index, cursor.season, ep) else {
        return SeriesCursor {
            season: cursor.season,
            episode: None,
            selected_file: None,
            reference_filename: ref_filename,
        };
    };

    let chosen = pick_variant(
        index.candidates(next_season, next_ep),
        ref_filename.as_deref(),
    );
    SeriesCursor {
        season: next_season,
        episode: Some(next_ep),
        selected_file: chosen.map(|c| c.hash),
        reference_filename: chosen.map(|c| c.filename.clone()).or(ref_filename),
    }
}

// ---- Playlist projection & next-playable helper ----------------------

/// One concrete file projected from a playlist entry (either a standalone
/// `File` entry or one of the `N` episodes of a `Series` entry).
///
/// Downstream download/prefetch/eviction/seeder logic consumes this flat
/// list directly.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ResolvedPlaylistFile {
    /// Owning playlist entry (`File(hash)` or `Series(id)`).
    pub entry_id: PlaylistEntryId,
    /// Concrete file hash.
    pub hash: Ed2kHash,
    /// Display / match filename.
    pub filename: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Known duration (from `file_duration`, standalone entry, or catalog).
    pub duration_millis: Option<NonZeroU64>,
    /// 0-based slot within the owning entry (`0` for `File` entries and
    /// series head episodes, `1..N` for queued follow-up episodes).
    pub slot_index: usize,
}

/// Resolve a single `Series(id)` entry into its `0..=N` concrete files
/// for tonight's window.
///
/// - `N == 0` or missing cursor → empty.
/// - Slot 0 honours `cursor.selected_file` if resolvable, else resolves
///   `(cursor.season, cursor.episode)` via [`pick_variant`].
/// - Slots `1..N` walk [`next_episode_cursor`] chaining each slot's
///   filename into [`pick_variant`], stopping at the first missing or
///   unreleased episode (never skipping a gap).
pub fn resolve_series_entry(
    view: &StateView,
    index: &CatalogEpisodeIndex,
    id: SeriesPlaylistId,
) -> Vec<ResolvedPlaylistFile> {
    let count = usize::from(view.series_count_of(id));
    if count == 0 {
        return Vec::new();
    }
    let Some(cursor) = view.series_cursor_of(id) else {
        return Vec::new();
    };

    // Slot 0: pinned file first, else resolve (season, episode).
    let slot0: Option<CatalogFileRef> = cursor
        .selected_file
        .and_then(|hash| {
            index.file(hash).cloned().or_else(|| {
                view.file_info(hash).map(|info| CatalogFileRef {
                    hash,
                    filename: info.filename,
                    size_bytes: info.size_bytes,
                })
            })
        })
        .or_else(|| {
            let ep = cursor.episode?;
            pick_variant(
                index.candidates(cursor.season, ep),
                cursor.reference_filename.as_deref(),
            )
            .cloned()
        });

    let Some(first) = slot0 else {
        return Vec::new();
    };

    let entry_id = PlaylistEntryId::Series(id);
    let mut out = Vec::with_capacity(count);
    let mut prev_filename = first.filename.clone();
    let mut seen_hashes = BTreeSet::from([first.hash]);
    out.push(ResolvedPlaylistFile {
        entry_id,
        hash: first.hash,
        filename: first.filename,
        size_bytes: first.size_bytes,
        duration_millis: view.duration_of(first.hash),
        slot_index: 0,
    });

    let Some(mut cur_ep) = cursor.episode else {
        return out;
    };
    if !cur_ep.is_auto_advanceable() {
        return out;
    }

    let mut cur_season = cursor.season;
    let mut visited_seasons = BTreeSet::from([cur_season]);
    let mut seen_keys = BTreeSet::from([(cur_season, cur_ep)]);

    for slot_index in 1..count {
        let Some((next_season, next_ep)) =
            next_episode_cursor_guarded(view, index, cur_season, cur_ep, &visited_seasons)
        else {
            break;
        };
        if !seen_keys.insert((next_season, next_ep)) {
            break;
        }
        let Some(chosen) =
            pick_variant(index.candidates(next_season, next_ep), Some(&prev_filename))
        else {
            break;
        };
        if !seen_hashes.insert(chosen.hash) {
            break;
        }
        out.push(ResolvedPlaylistFile {
            entry_id,
            hash: chosen.hash,
            filename: chosen.filename.clone(),
            size_bytes: chosen.size_bytes,
            duration_millis: view.duration_of(chosen.hash),
            slot_index,
        });
        if next_season != cur_season {
            visited_seasons.insert(next_season);
        }
        cur_season = next_season;
        cur_ep = next_ep;
        prev_filename = chosen.filename.clone();
    }

    out
}

/// Project the whole playlist into tonight's flat list of concrete files
/// in display order (`File` entries → 1 item; `Series` entries → `0..=N`
/// items). Pure and deterministic across all replicas.
pub fn resolve_playlist_files(
    view: &StateView,
    index: &CatalogEpisodeIndex,
) -> Vec<ResolvedPlaylistFile> {
    let mut out = Vec::with_capacity(view.playlist.len());
    for entry in &view.playlist {
        match (entry.id, &entry.state.kind) {
            (
                PlaylistEntryId::File(hash),
                PlaylistEntryKind::File {
                    filename,
                    size_bytes,
                    ..
                },
            ) => {
                out.push(ResolvedPlaylistFile {
                    entry_id: entry.id,
                    hash,
                    filename: filename.clone(),
                    size_bytes: *size_bytes,
                    duration_millis: view.duration_of(hash),
                    slot_index: 0,
                });
            }
            (PlaylistEntryId::Series(id), PlaylistEntryKind::Series { .. }) => {
                out.extend(resolve_series_entry(view, index, id));
            }
            _ => {}
        }
    }
    out
}

/// Convenience wrapper for one-shot callers (EOF handler, tests) that do
/// not hold a [`CatalogEpisodeIndexCache`].
pub fn resolve_playlist_files_uncached(view: &StateView) -> Vec<ResolvedPlaylistFile> {
    let index = CatalogEpisodeIndex::build(view);
    resolve_playlist_files(view, &index)
}

/// The next playable playlist entry strictly after `after_entry`:
/// - `File(hash)` is always playable.
/// - `Series(id)` is playable iff `count >= 1` and its head episode
///   resolves to a concrete file (skips `N == 0` and parked series).
///
/// Returns `None` if `after_entry` is absent or nothing playable follows.
pub fn next_playable_after(
    view: &StateView,
    index: &CatalogEpisodeIndex,
    after_entry: PlaylistEntryId,
) -> Option<NowPlaying> {
    let pos = view.playlist.iter().position(|e| e.id == after_entry)?;
    for entry in &view.playlist[pos + 1..] {
        match entry.id {
            PlaylistEntryId::File(hash) => {
                return Some(NowPlaying::file(hash));
            }
            PlaylistEntryId::Series(id) => {
                if let Some(first) = resolve_series_entry(view, index, id).first() {
                    return Some(NowPlaying::series(id, first.hash));
                }
            }
        }
    }
    None
}

/// If a live `Series` entry in `view.playlist` already belongs to
/// `season`'s franchise component (using [`franchise::reachable_component`]
/// plus a one-hop reverse backstop), return its [`SeriesPlaylistId`].
pub fn find_existing_series_for_franchise(
    view: &StateView,
    season: AniDbSeriesId,
) -> Option<SeriesPlaylistId> {
    let component = franchise::reachable_component(view, season);
    for entry in &view.playlist {
        let PlaylistEntryId::Series(id) = entry.id else {
            continue;
        };
        let entry_season = view
            .series_cursor_of(id)
            .map(|c| c.season)
            .or(match entry.state.kind {
                PlaylistEntryKind::Series { anchor_series } => Some(anchor_series),
                PlaylistEntryKind::File { .. } => None,
            });
        let Some(entry_season) = entry_season else {
            continue;
        };
        if component.contains(&entry_season) {
            return Some(id);
        }
        // Symmetric one-hop backstop when `season`'s own relations row
        // hasn't landed yet.
        if franchise::reachable_component(view, entry_season).contains(&season) {
            return Some(id);
        }
    }
    None
}
