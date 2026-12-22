//! Seeder auto-fetch (Phase 9B): the headless transfer driver.
//!
//! A seeder has no player and never gates — it exists to hold and serve
//! files. This drives its `FileActor` from synced playlist state:
//! resolve every entry against the media roots (so existing copies,
//! including prior downloads in the cache-as-media-root, are served and
//! advertised), and **download everything still missing** from peers
//! that have it (design.md, Seeder Behavior). The `FileActor` serves
//! chunks and block hashes to leechers automatically.
//!
//! Unlike the interactive client's prefetch window, a seeder fetches the
//! *whole* playlist — it is the durable seed.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use dessplay_core::net::{PeerId, PeerInfo, PeerMessage, Presence};
use dessplay_core::series_order::{self, CatalogEpisodeIndexCache, ResolvedPlaylistFile};
use dessplay_core::state::StateView;
use dessplay_core::types::{Ed2kHash, FileAvailability, PlaylistEntryId, UserId};
use tokio::sync::mpsc;

use crate::actors::file::{
    DownloadFetch, FileCommand, FileConfig, FileOutput, Resolution, SCAN_SETTLE_DEFAULT,
    SCAN_TRANSFER_QUIET_DEFAULT, WantedDownload, run,
};
use crate::actors::network::NetworkCommand;
use crate::actors::sync::{Mutation, SyncCommand};

/// Drives a seeder's `FileActor` from playlist state.
pub struct SeederTransfer {
    me: UserId,
    file: mpsc::Sender<FileCommand>,
    sync: mpsc::Sender<SyncCommand>,
    network: mpsc::Sender<NetworkCommand>,
    /// Entries we've kicked a resolve for (once each).
    resolve_kicked: HashSet<Ed2kHash>,
    /// Resolution outcome per entry: `true` = have it (servable).
    have: HashMap<Ed2kHash, bool>,
    /// Library hashes we've already requested AniDB lookups for (the
    /// seeder contributes its library to the group's catalog; dedup so
    /// each hash is requested once per session).
    lookups_requested: HashSet<Ed2kHash>,
    /// Memoized season/episode catalog index for projecting series entries.
    index_cache: CatalogEpisodeIndexCache,
}

impl SeederTransfer {
    /// Spawn the file actor and build the driver. The returned receiver
    /// carries file-actor outputs; the caller polls it and feeds each to
    /// [`Self::on_file_output`] (kept separate from `self` so a select
    /// loop can hold it without aliasing the driver).
    pub fn new(
        me: UserId,
        file_config: FileConfig,
        sync: mpsc::Sender<SyncCommand>,
        network: mpsc::Sender<NetworkCommand>,
    ) -> (Self, mpsc::Receiver<FileOutput>) {
        let (file_tx, file_rx) = mpsc::channel(256);
        let (file_out_tx, file_outputs) = mpsc::channel(1024);
        tokio::spawn(run(file_config, file_rx, file_out_tx));
        let transfer = SeederTransfer {
            me,
            file: file_tx,
            sync,
            network,
            resolve_kicked: HashSet::new(),
            have: HashMap::new(),
            lookups_requested: HashSet::new(),
            index_cache: CatalogEpisodeIndexCache::new(),
        };
        (transfer, file_outputs)
    }

    /// React to a fresh playlist/peer view: resolve new entries, and
    /// (re)start downloads for everything still missing that a peer has.
    pub async fn on_state(&mut self, view: &StateView, peers: &[PeerInfo]) {
        let index = self.index_cache.get(view);
        let mut resolved = series_order::resolve_playlist_files(view, index);
        // Keep an actively playing file (even if its series was lowered to
        // N=0 or its entry was removed mid-episode) servable and fetchable.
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
        // Resolve each projected entry once, in playlist order, to learn
        // whether we already hold it (media roots incl. the cache); the file
        // actor caches the result.
        for entry in &resolved {
            let file = entry.hash;
            if self.resolve_kicked.insert(file) {
                let _ = self
                    .file
                    .send(FileCommand::Resolve {
                        file,
                        filename: entry.filename.clone(),
                    })
                    .await;
            }
        }
        // The want-set is every projected tonight entry, in [`download_order`]
        // (unwatched first, anchored at now-playing): under bandwidth
        // saturation the seeder must finish the next episode the group
        // needs before its watched back-catalog. The same ranking is the
        // chunk scheduler's cross-file fill order (shared per-source
        // budget). Declarative and re-sent every plan: an entry removed
        // from the playlist (or dropped when N decreases) cancels its
        // download, and a refresh with a smaller (even empty) source set
        // drops departed peers — the 2026-10-14 hot loop was a departed
        // sole source kept because an empty refresh was skipped.
        let wanted = download_order(&resolved, view)
            .into_iter()
            .map(|entry| {
                let file = entry.hash;
                // Peer sources only: the seeder deliberately runs no
                // torrent path (a torrentable file makes the seeder
                // redundant — design.md, BitTorrent Downloads).
                let fetch = (self.have.get(&file) == Some(&false)).then(|| DownloadFetch {
                    size_bytes: entry.size_bytes,
                    sources: self.sources(view, peers, file),
                    play_chunk: seeder_play_chunk(view, peers, file, entry.size_bytes),
                });
                WantedDownload { file, fetch }
            })
            .collect();
        // `now_playing: None`: the seeder plays nothing, so none of its
        // downloads has a playback deadline — endgame urgency still
        // applies, window-age urgency never does.
        let _ = self
            .file
            .send(FileCommand::SetDownloads {
                wanted,
                now_playing: None,
            })
            .await;
    }

    /// Route a file-actor output: relay messages, availability writes,
    /// and resolution outcomes (which mark what we can serve).
    pub async fn on_file_output(&mut self, output: FileOutput) {
        match output {
            FileOutput::Resolved { file, resolution } => match resolution {
                Resolution::Verified(_) => {
                    self.have.insert(file, true);
                    self.set_availability(file, FileAvailability::Ready).await;
                }
                Resolution::NotFound | Resolution::HashMismatch(_) => {
                    self.have.insert(file, false);
                    // on_state will start the download once a source is
                    // present; advertise Missing meanwhile.
                    self.set_availability(file, FileAvailability::Missing).await;
                }
            },
            FileOutput::SendPeer { to, message } => {
                let _ = self
                    .network
                    .send(NetworkCommand::SendPeer { to, message })
                    .await;
            }
            FileOutput::OpenTransfer { to, file } => {
                let _ = self
                    .network
                    .send(NetworkCommand::OpenTransferStream { to, file })
                    .await;
            }
            FileOutput::Availability { file, availability } => {
                self.set_availability(file, availability).await;
            }
            FileOutput::DownloadComplete { file, .. } => {
                self.have.insert(file, true);
                // The actor already emits Availability::Ready; nothing
                // more to do (no player to load into).
            }
            FileOutput::LibraryIndexed { files } => {
                // The seeder contributes its library to the group's
                // browsable catalog: request a lookup for each new hash
                // (the server dedups against existing metadata/queue and
                // records the file's identity).
                for f in files {
                    if self.lookups_requested.insert(f.hash) {
                        let _ = self
                            .sync
                            .send(SyncCommand::Mutate(Box::new(Mutation::RequestLookup {
                                info: dessplay_core::types::FileHashInfo {
                                    hash: f.hash,
                                    size: f.size,
                                    filename: f.filename,
                                    mtime: Some(f.mtime),
                                    series_hint: f.series_hint,
                                },
                            })))
                            .await;
                    }
                }
            }
            // Hashing/series/placeholder/archive/eviction/scan-progress
            // outputs don't drive a seeder's resolve-and-fetch flow.
            _ => {}
        }
    }

    /// A relayed peer message: hand to the file actor (serve/download).
    pub async fn on_peer(&self, from: PeerId, message: Box<PeerMessage>) {
        let _ = self
            .file
            .send(FileCommand::PeerMessage { from, message })
            .await;
    }

    /// A per-transfer data stream is live: hand it to the file actor
    /// (a seeder both serves and downloads over these).
    pub async fn on_transfer_stream(
        &self,
        peer: PeerId,
        file: Ed2kHash,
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
    /// the file actor clears its pending queue and retries on its tick
    /// (the answered-request contract).
    pub async fn on_transfer_stream_failed(&self, peer: PeerId, file: Ed2kHash) {
        let _ = self
            .file
            .send(FileCommand::TransferStreamFailed { peer, file })
            .await;
    }

    /// The control connection died, taking the transfer plane (and any
    /// unanswered stream opens) with it: fail the pending queues.
    pub async fn on_transfer_link_reset(&self) {
        let _ = self.file.send(FileCommand::TransferLinkReset).await;
    }

    /// Present peers (any role) advertising `file` Ready, excluding us.
    /// Other `Ready` seeders are preferred over interactive peers; seeders
    /// never pull from *partial* seeders (avoiding any two-seeder cycle).
    fn sources(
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
                p.username != self.me
                    && p.presence == Presence::Present
                    && view.file_availability.get(&(p.username.clone(), file))
                        == Some(&FileAvailability::Ready)
            })
            .map(|p| match p.role {
                Role::Seeder => DownloadSource::preferred_ready(p.username.clone()),
                Role::Interactive => DownloadSource::ready(p.username.clone()),
            })
            .collect()
    }

    async fn set_availability(&self, file: Ed2kHash, availability: FileAvailability) {
        let _ = self
            .sync
            .send(SyncCommand::Mutate(Box::new(
                Mutation::SetFileAvailability { file, availability },
            )))
            .await;
    }
}

/// Sequential-window anchor for a seeder: `0` for non-now-playing files,
/// or the group's earliest loaded position / saved resume position for
/// `now_playing`, so a mid-episode resume or seek pulls the exact 20%
/// window the group needs first.
fn seeder_play_chunk(view: &StateView, peers: &[PeerInfo], file: Ed2kHash, size_bytes: u64) -> u32 {
    if view.now_playing != Some(file) || size_bytes == 0 {
        return 0;
    }
    let Some(duration) = view.duration_of(file) else {
        return 0;
    };
    let pos_millis = dessplay_core::derive::loaded_positions(view, peers, file)
        .into_iter()
        .map(|(_, pos)| pos.position_millis)
        .min()
        .or_else(|| view.saved_position.get(&file).copied())
        .unwrap_or(0);
    if pos_millis == 0 {
        return 0;
    }
    let frac = (pos_millis as f64 / duration.get() as f64).clamp(0.0, 1.0);
    let byte = (frac * size_bytes as f64) as u64;
    (byte / dessplay_core::net::CHUNK_SIZE) as u32
}

/// The order a seeder starts downloads in — and the fill order it hands
/// the chunk scheduler: **unwatched entries first**, ranked around
/// now-playing by [`dessplay_core::derive::anchored_download_order`]
/// (nearest-after first — what the group needs next), then watched
/// back-catalog in the same anchored order (design.md, Seeder Behavior).
/// The *stable* sort on the group watched flag (`false` < `true`) keeps
/// the anchored order within each group; with nothing playing it
/// degrades to plain playlist order.
fn download_order<'a>(
    resolved: &'a [ResolvedPlaylistFile],
    view: &StateView,
) -> Vec<&'a ResolvedPlaylistFile> {
    let mut ordered = dessplay_core::derive::anchored_download_order_for_entry(
        resolved,
        view.now_playing_entry,
        view.now_playing,
    );
    ordered.sort_by_key(|entry| view.watched.get(&entry.hash).copied().unwrap_or(false));
    ordered
}

/// Build the seeder's [`FileConfig`]: retention is `infinite` and the
/// hash cache persists in `storage`. Prior downloads are re-discovered
/// at startup by the file actor's cache reconciliation (the cache is
/// hash-addressed and resolved by hash). It also scans its media roots
/// once a day, contributing its (large, stable) library to the group's
/// browsable catalog (design.md, Seeder Behavior).
///
/// `download` is supplied by the caller (rather than defaulted here) so
/// flags like `--pipeline-depth` reach the seeder, which downloads the
/// whole playlist and benefits from the same tuning interactive clients
/// get.
pub fn seeder_file_config(
    storage: crate::storage::Storage,
    media_roots: Vec<PathBuf>,
    cache_dir: PathBuf,
    clock: crate::actors::network::Clock,
    upload_limit: Option<u64>,
    download: crate::download::DownloadConfig,
) -> FileConfig {
    FileConfig {
        storage,
        media_roots,
        retention: crate::config::CacheRetention::Infinite,
        // A seeder records no watches, so auto-archive never fires;
        // "should this be archived?" stays a human decision (design.md).
        archive: crate::actors::file::ArchivePolicy::default(),
        cache_dir,
        clock,
        download,
        upload_limit,
        // A seeder's store is large and stable: walk daily, not minutely,
        // and rely on the directory watch to see new arrivals sooner.
        scan_interval: Some(std::time::Duration::from_secs(24 * 60 * 60)),
        scan_transfer_quiet: SCAN_TRANSFER_QUIET_DEFAULT,
        scan_settle: SCAN_SETTLE_DEFAULT,
        watch_media_roots: true,
        // No torrent path on a seeder: the Nyaa browse import is an
        // interactive-only feature, and a file nyaa can supply makes
        // the seeder redundant — its job is the rare, peer-only files.
        torrent: None,
        nyaa: None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// The seeder downloads the whole playlist, so `--pipeline-depth`
    /// must reach its download config — not be fixed at the default.
    /// (Regression: `seeder_file_config` ignored the flag and always
    /// built `DownloadConfig::default()`.)
    #[test]
    fn seeder_honors_pipeline_depth() {
        let storage = crate::storage::Storage::open_in_memory().unwrap();
        let clock: crate::actors::network::Clock = std::sync::Arc::new(|| 0);
        let download = crate::download::DownloadConfig {
            pipeline_depth: 32,
            ..Default::default()
        };
        let config = seeder_file_config(
            storage,
            vec![],
            PathBuf::from("/tmp/cache"),
            clock,
            None,
            download,
        );
        assert_eq!(config.download.pipeline_depth, 32);
    }

    /// The seeder must fetch unwatched entries before watched ones, in
    /// playlist order within each group (design.md, Seeder Behavior).
    /// Regression: `on_state` iterated plain playlist order, so watched
    /// back-catalog (which sits at earlier positions, since EOF leaves
    /// finished entries in place) could complete before the next episode.
    #[test]
    fn download_order_puts_unwatched_first_then_playlist_order() {
        use dessplay_core::playlist::NewPlaylistEntry;
        use dessplay_core::state::CrdtState;
        use dessplay_core::types::SharedTimestamp;

        const A: dessplay_core::types::ActorId = dessplay_core::types::ActorId(1);
        let hash = |i: u8| Ed2kHash([i; 16]);
        let entry = |i: u8| NewPlaylistEntry {
            hash: hash(i),
            added_by: UserId::new("baughn"),
            filename: format!("ep{i}.mkv"),
            size_bytes: 1000,
            duration_millis: None,
        };

        // Playlist order: 1, 2, 3, 4. Mark 1 and 3 watched.
        let mut state = CrdtState::new();
        for i in 1..=4 {
            state.push_playlist_entry(A, SharedTimestamp(i as u64), entry(i));
        }
        state.set_watched(A, SharedTimestamp(10), hash(1), true);
        state.set_watched(A, SharedTimestamp(11), hash(3), true);
        let view = state.view();

        // Sanity: the raw playlist is watched-history-first (1,2,3,4).
        let resolved = series_order::resolve_playlist_files_uncached(&view);
        let raw: Vec<u8> = resolved.iter().map(|e| e.hash.0[0]).collect();
        assert_eq!(raw, vec![1, 2, 3, 4]);

        // download_order: unwatched (2,4) first, then watched (1,3), each
        // preserving playlist order (no now-playing → anchored order
        // degrades to playlist order).
        let order: Vec<u8> = download_order(&resolved, &view)
            .iter()
            .map(|e| e.hash.0[0])
            .collect();
        assert_eq!(order, vec![2, 4, 1, 3]);
    }

    /// With something playing, the seeder's order anchors there: within
    /// each watched group, entries after now-playing come nearest-first,
    /// then entries behind it nearest-first (design.md, Seeder Behavior).
    #[test]
    fn download_order_anchors_at_now_playing() {
        use dessplay_core::playlist::NewPlaylistEntry;
        use dessplay_core::state::CrdtState;
        use dessplay_core::types::SharedTimestamp;

        const A: dessplay_core::types::ActorId = dessplay_core::types::ActorId(1);
        let hash = |i: u8| Ed2kHash([i; 16]);
        let entry = |i: u8| NewPlaylistEntry {
            hash: hash(i),
            added_by: UserId::new("baughn"),
            filename: format!("ep{i}.mkv"),
            size_bytes: 1000,
            duration_millis: None,
        };

        // Playlist 1..5, watched {1, 2}, now-playing 3.
        let mut state = CrdtState::new();
        for i in 1..=5 {
            state.push_playlist_entry(A, SharedTimestamp(i as u64), entry(i));
        }
        state.set_watched(A, SharedTimestamp(10), hash(1), true);
        state.set_watched(A, SharedTimestamp(11), hash(2), true);
        use dessplay_core::types::NowPlaying;
        state.set_now_playing(A, SharedTimestamp(12), Some(NowPlaying::file(hash(3))));
        let view = state.view();
        let resolved = series_order::resolve_playlist_files_uncached(&view);
        let order: Vec<u8> = download_order(&resolved, &view)
            .iter()
            .map(|e| e.hash.0[0])
            .collect();
        // Unwatched anchored [3,4,5], then watched behind-anchor
        // nearest-first [2,1].
        assert_eq!(order, vec![3, 4, 5, 2, 1]);

        // Now-playing advances into the middle: the unwatched group
        // re-anchors ([4,5,3]); the watched tail is unchanged.
        state.set_now_playing(A, SharedTimestamp(13), Some(NowPlaying::file(hash(4))));
        let view = state.view();
        let resolved = series_order::resolve_playlist_files_uncached(&view);
        let order: Vec<u8> = download_order(&resolved, &view)
            .iter()
            .map(|e| e.hash.0[0])
            .collect();
        assert_eq!(order, vec![4, 5, 3, 2, 1]);
    }

    #[tokio::test]
    async fn seeder_sources_prefers_ready_seeders_and_ignores_partial_seeders() {
        use crate::download::DownloadSource;
        use dessplay_core::net::Role;
        use dessplay_core::state::CrdtState;
        use dessplay_core::types::{ActorId, SharedTimestamp};

        let (sync_tx, _sync_rx) = mpsc::channel(8);
        let (net_tx, _net_rx) = mpsc::channel(8);
        let dir = tempfile::tempdir().unwrap();
        let cfg = seeder_file_config(
            crate::storage::Storage::open_in_memory().unwrap(),
            vec![dir.path().to_path_buf()],
            dir.path().to_path_buf(),
            std::sync::Arc::new(|| 0),
            None,
            crate::download::DownloadConfig::default(),
        );
        let (driver, _out) = SeederTransfer::new(UserId::new("tsugumi"), cfg, sync_tx, net_tx);

        let a = ActorId(1);
        let file = Ed2kHash([9; 16]);
        let mut state = CrdtState::new();
        state.set_file_availability(
            a,
            SharedTimestamp(1),
            UserId::new("backup-seed"),
            file,
            FileAvailability::Ready,
        );
        state.set_file_availability(
            a,
            SharedTimestamp(2),
            UserId::new("other-partial-seed"),
            file,
            FileAvailability::Downloading { progress_bps: 2500 },
        );
        state.set_file_availability(
            a,
            SharedTimestamp(3),
            UserId::new("dagger"),
            file,
            FileAvailability::Ready,
        );
        state.set_file_availability(
            a,
            SharedTimestamp(4),
            UserId::new("nero"),
            file,
            FileAvailability::Downloading { progress_bps: 5000 },
        );
        // oracle has Role::Seeder but writes no FileAvailability.
        let mk_peer = |name: &str, role: Role, presence: Presence| PeerInfo {
            username: UserId::new(name),
            role,
            presence,
            addresses: vec![],
            connected_since: 0,
            grace_until: None,
        };
        let peers = vec![
            mk_peer("tsugumi", Role::Seeder, Presence::Present),
            mk_peer("backup-seed", Role::Seeder, Presence::Present),
            mk_peer("other-partial-seed", Role::Seeder, Presence::Present),
            mk_peer("oracle", Role::Seeder, Presence::Present),
            mk_peer("dagger", Role::Interactive, Presence::Present),
            mk_peer("nero", Role::Interactive, Presence::Present),
            mk_peer("offline-seed", Role::Seeder, Presence::Lost),
        ];
        let view = state.view();
        let sources = driver.sources(&view, &peers, file);
        assert_eq!(
            sources,
            vec![
                DownloadSource::preferred_ready(PeerId::new("backup-seed")),
                DownloadSource::ready(PeerId::new("dagger")),
            ]
        );
    }

    #[test]
    fn seeder_play_chunk_anchors_on_loaded_or_saved_position() {
        use dessplay_core::net::Role;
        use dessplay_core::playlist::NewPlaylistEntry;
        use dessplay_core::state::CrdtState;
        use dessplay_core::types::{ActorId, NowPlaying, PlaybackPosition, SharedTimestamp};
        use std::num::NonZeroU64;

        let a = ActorId(1);
        let file = Ed2kHash([7; 16]);
        let other = Ed2kHash([8; 16]);
        let size_bytes = 100 * dessplay_core::net::CHUNK_SIZE;
        let mut state = CrdtState::new();
        state.push_playlist_entry(
            a,
            SharedTimestamp(1),
            NewPlaylistEntry {
                hash: file,
                filename: "ep.mkv".into(),
                size_bytes,
                duration_millis: NonZeroU64::new(1_000_000),
                added_by: UserId::new("dagger"),
            },
        );
        state.set_now_playing(a, SharedTimestamp(2), Some(NowPlaying::file(file)));
        state.set_saved_position(a, SharedTimestamp(3), file, 500_000); // 50%

        let peers = vec![
            PeerInfo {
                username: UserId::new("dagger"),
                role: Role::Interactive,
                presence: Presence::Present,
                addresses: vec![],
                connected_since: 0,
                grace_until: None,
            },
            PeerInfo {
                username: UserId::new("nero"),
                role: Role::Interactive,
                presence: Presence::Present,
                addresses: vec![],
                connected_since: 0,
                grace_until: None,
            },
        ];

        // Non-now-playing always anchors at 0.
        assert_eq!(
            seeder_play_chunk(&state.view(), &peers, other, size_bytes),
            0
        );
        // No loaded positions yet: uses saved_position (50% -> chunk 50).
        assert_eq!(
            seeder_play_chunk(&state.view(), &peers, file, size_bytes),
            50
        );

        // Once interactive peers have loaded positions, anchors at the
        // earliest loaded position (20% < 40% -> chunk 20).
        state.set_file_availability(
            a,
            SharedTimestamp(4),
            UserId::new("dagger"),
            file,
            FileAvailability::Ready,
        );
        state.set_file_availability(
            a,
            SharedTimestamp(4),
            UserId::new("nero"),
            file,
            FileAvailability::DownloadingPlayable { progress_bps: 3000 },
        );
        state.set_playback_position(
            a,
            SharedTimestamp(5),
            UserId::new("dagger"),
            PlaybackPosition {
                position_millis: 400_000,
                timestamp: SharedTimestamp(5),
                file,
            },
        );
        state.set_playback_position(
            a,
            SharedTimestamp(5),
            UserId::new("nero"),
            PlaybackPosition {
                position_millis: 200_000,
                timestamp: SharedTimestamp(5),
                file,
            },
        );
        assert_eq!(
            seeder_play_chunk(&state.view(), &peers, file, size_bytes),
            20
        );
    }
}
