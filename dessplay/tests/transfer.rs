//! Phase 9B end-to-end transfer over a modelled relay: real `FileActor`s
//! (seeder + leecher) wired output-to-input through a pump that plays the
//! server's relay role. Asserts the leecher assembles the file
//! byte-for-byte, and reports **transfer efficiency** — goodput
//! (file bytes / bytes transmitted) and retransmit % — the metric the
//! design calls for.
//!
//! The relay's job is pure message forwarding, which the pump models
//! exactly; the sim transport's streams bypass its link model anyway, so
//! this is both more deterministic and a truer measure of *protocol*
//! efficiency (duplicate sends, refetches) than routing bytes through a
//! sim socket would be.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use dessplay::actors::file::{FileCommand, FileConfig, FileOutput, run};
use dessplay::config::CacheRetention;
use dessplay::download::DownloadConfig;
use dessplay::storage::Storage;
use dessplay_core::hash::{ED2K_BLOCK_SIZE, ed2k_hash_bytes};
use dessplay_core::net::{PeerId, PeerMessage};
use dessplay_core::types::Ed2kHash;
use tokio::sync::mpsc;

/// A spawned file actor with its channels and a kept-alive cache dir.
struct Actor {
    name: String,
    commands: mpsc::Sender<FileCommand>,
    outputs: mpsc::Receiver<FileOutput>,
    _cache: tempfile::TempDir,
    _media: tempfile::TempDir,
}

fn clock() -> dessplay::actors::network::Clock {
    std::sync::Arc::new(|| 1_700_000_000_000)
}

fn spawn_actor(name: &str, media_files: &[(&str, &[u8])]) -> Actor {
    spawn_actor_with(name, media_files, clock(), DownloadConfig::default())
}

fn spawn_actor_with(
    name: &str,
    media_files: &[(&str, &[u8])],
    clock: dessplay::actors::network::Clock,
    download: DownloadConfig,
) -> Actor {
    let media = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    for (filename, bytes) in media_files {
        std::fs::write(media.path().join(filename), bytes).unwrap();
    }
    let (cmd_tx, cmd_rx) = mpsc::channel(256);
    let (out_tx, out_rx) = mpsc::channel(1024);
    tokio::spawn(run(
        FileConfig {
            storage: Storage::open_in_memory().unwrap(),
            media_roots: vec![media.path().to_path_buf()],
            retention: CacheRetention::default(),
            archive: dessplay::actors::file::ArchivePolicy::default(),
            cache_dir: cache.path().to_path_buf(),
            clock,
            download,
            upload_limit: None,
            scan_interval: None,
            scan_transfer_quiet: dessplay::actors::file::SCAN_TRANSFER_QUIET_DEFAULT,
            scan_settle: std::time::Duration::ZERO,
            watch_media_roots: false,
            torrent: None,
            nyaa: None,
        },
        cmd_rx,
        out_tx,
    ));
    Actor {
        name: name.to_string(),
        commands: cmd_tx,
        outputs: out_rx,
        _cache: cache,
        _media: media,
    }
}

/// Outcome of a pumped transfer.
struct Outcome {
    /// Where the leecher assembled the file.
    completed_path: Option<PathBuf>,
    /// Total data-stream bytes pumped uploader -> downloader (framed
    /// ChunkData; useful + wasted, like the server's pump would carry).
    chunk_bytes: u64,
}

/// A connected pair of in-process streams (what the sim transport does
/// for its `BiStream`s).
fn bistream_pair() -> (dessplay_core::net::BiStream, dessplay_core::net::BiStream) {
    let (a, b) = tokio::io::duplex(256 * 1024);
    let (a_read, a_write) = tokio::io::split(a);
    let (b_read, b_write) = tokio::io::split(b);
    (
        dessplay_core::net::BiStream {
            send: Box::new(a_write),
            recv: Box::new(a_read),
        },
        dessplay_core::net::BiStream {
            send: Box::new(b_write),
            recv: Box::new(b_read),
        },
    )
}

/// Model the server's per-transfer byte pump: two stream pairs joined by
/// bounded copy tasks (so backpressure propagates end to end, exactly
/// like the real pump), counting the uploader->downloader bytes.
fn pumped_stream_pair(
    counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
) -> (dessplay_core::net::BiStream, dessplay_core::net::BiStream) {
    let (down_local, down_far) = bistream_pair();
    let (up_local, up_far) = bistream_pair();
    let dessplay_core::net::BiStream {
        send: mut up_send,
        recv: mut up_recv,
    } = up_far;
    let dessplay_core::net::BiStream {
        send: mut down_send,
        recv: mut down_recv,
    } = down_far;
    // Requests: downloader -> uploader.
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut down_recv, &mut up_send).await;
    });
    // Data: uploader -> downloader, counted.
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut buf = [0u8; 16 * 1024];
        loop {
            match up_recv.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    counter.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                    if down_send.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    (down_local, up_local)
}

/// Pump the actors' relay messages between each other — and stand in for
/// the server's data-stream pump on `OpenTransfer` — until the named
/// leecher reports the file complete (or a timeout).
async fn pump_until_complete(actors: &mut [Actor], leecher: &str, budget: Duration) -> Outcome {
    pump_transfer(actors, leecher, budget, 0).await
}

/// Like [`pump_until_complete`], but the first `fail_opens` stream-open
/// requests are answered with `TransferStreamFailed` instead of a
/// stream — the network actor's failure half of the answered-request
/// contract (a down or backlogged transfer link).
async fn pump_transfer(
    actors: &mut [Actor],
    leecher: &str,
    budget: Duration,
    mut fail_opens: usize,
) -> Outcome {
    let senders: HashMap<String, mpsc::Sender<FileCommand>> = actors
        .iter()
        .map(|a| (a.name.clone(), a.commands.clone()))
        .collect();
    let deadline = tokio::time::Instant::now() + budget;
    let chunk_bytes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut completed_path = None;

    while tokio::time::Instant::now() < deadline {
        // Poll every actor's output channel without blocking forever.
        let mut idle = true;
        for actor in actors.iter_mut() {
            let from = actor.name.clone();
            let event =
                match tokio::time::timeout(Duration::from_millis(20), actor.outputs.recv()).await {
                    Ok(Some(event)) => event,
                    Ok(None) => continue,
                    Err(_) => continue, // nothing right now
                };
            idle = false;
            match event {
                FileOutput::SendPeer { to, message } => {
                    if let Some(target) = senders.get(&to.to_string()) {
                        let _ = target
                            .send(FileCommand::PeerMessage {
                                from: PeerId::new(&from),
                                message,
                            })
                            .await;
                    }
                }
                FileOutput::OpenTransfer { to, file } => {
                    // The network actor's failure answer, when injected:
                    // the requester must clear its pending queue and
                    // re-request on a later tick.
                    if fail_opens > 0 {
                        fail_opens -= 1;
                        let _ = senders[&from]
                            .send(FileCommand::TransferStreamFailed {
                                peer: to.clone(),
                                file,
                            })
                            .await;
                        continue;
                    }
                    // The server's role: join the two ends with a byte
                    // pump. The downloader gets its stream back
                    // (outbound), the uploader an incoming serve stream.
                    let Some(target) = senders.get(&to.to_string()) else {
                        continue; // absent peer: stream just never opens
                    };
                    let (down, up) = pumped_stream_pair(std::sync::Arc::clone(&chunk_bytes));
                    let _ = senders[&from]
                        .send(FileCommand::TransferStream {
                            peer: to.clone(),
                            file,
                            outbound: true,
                            stream: down,
                        })
                        .await;
                    let _ = target
                        .send(FileCommand::TransferStream {
                            peer: PeerId::new(&from),
                            file,
                            outbound: false,
                            stream: up,
                        })
                        .await;
                }
                FileOutput::DownloadComplete {
                    path,
                    assembled_in_place,
                    ..
                } if from == leecher => {
                    // The scheduler's own completion assembles in place:
                    // the very inode a player of the partial has open
                    // (the session skips the reload on this signal).
                    assert!(
                        assembled_in_place,
                        "a peer-download completion must report in-place assembly"
                    );
                    completed_path = Some(path);
                }
                _ => {}
            }
            if completed_path.is_some() {
                break;
            }
        }
        if completed_path.is_some() {
            break;
        }
        if idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    Outcome {
        completed_path,
        chunk_bytes: chunk_bytes.load(std::sync::atomic::Ordering::Relaxed),
    }
}

/// Make the seeder resolve (hash) a local file so it can serve both the
/// block hashes and chunks. Returns once it reports Verified.
async fn make_seeder_ready(seeder: &mut Actor, filename: &str, hash: Ed2kHash) {
    seeder
        .commands
        .send(FileCommand::Resolve {
            file: hash,
            filename: filename.to_string(),
        })
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(50), seeder.outputs.recv()).await {
            Ok(Some(FileOutput::Resolved { file, resolution })) if file == hash => {
                assert!(
                    matches!(resolution, dessplay::actors::file::Resolution::Verified(_)),
                    "seeder should verify its own file"
                );
                return;
            }
            Ok(Some(_)) => continue,
            _ => continue,
        }
    }
    panic!("seeder never became ready");
}

fn data(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i.wrapping_mul(37) % 251) as u8).collect()
}

/// Regression (2026-07-05 review): when a local copy appears through
/// another channel mid-transfer, the download is cancelled and its
/// partial deleted — but the session's `resolved` map lags the file
/// actor's, so a snapshot processed in that window re-emits
/// a fetch of the file. That stale re-emit must be a no-op: without the
/// local-files guard it re-created the just-deleted partial and
/// re-downloaded the entire file from the relay.
#[tokio::test]
async fn a_cancelled_redundant_download_is_not_resurrected_by_a_stale_start() {
    let bytes = data(64 * 1024);
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "ep1.mkv";
    let mut leecher = spawn_actor("leech", &[]);
    let partial = leecher._cache.path().join(hash.root.to_string());

    // A download starts and solicits its source (no replies needed —
    // the point is what the *leecher* sends, not a full transfer).
    let start =
        || FileCommand::fetch_only(hash.root, hash.size_bytes, vec![PeerId::new("seed")], 0);
    leecher.commands.send(start()).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "download never solicited its source"
        );
        match tokio::time::timeout(Duration::from_millis(50), leecher.outputs.recv()).await {
            Ok(Some(FileOutput::SendPeer { message, .. }))
                if matches!(&*message, PeerMessage::BlockHashRequest { .. }) =>
            {
                break;
            }
            _ => continue,
        }
    }

    // The local copy lands through another channel; resolving it
    // verifies, cancels the download, and deletes the partial.
    std::fs::write(leecher._media.path().join(filename), &bytes).unwrap();
    leecher
        .commands
        .send(FileCommand::Resolve {
            file: hash.root,
            filename: filename.to_string(),
        })
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "local copy never resolved"
        );
        match tokio::time::timeout(Duration::from_millis(50), leecher.outputs.recv()).await {
            Ok(Some(FileOutput::Resolved { file, resolution })) if file == hash.root => {
                assert!(
                    matches!(resolution, dessplay::actors::file::Resolution::Verified(_)),
                    "the landed copy should verify"
                );
                break;
            }
            _ => continue,
        }
    }
    // Drain any cancel-time traffic (e.g. drop-requests to sources).
    while tokio::time::timeout(Duration::from_millis(100), leecher.outputs.recv())
        .await
        .ok()
        .flatten()
        .is_some()
    {}
    assert!(!partial.exists(), "cancel should have deleted the partial");

    // The stale session re-emit: must not re-create the partial or
    // solicit anyone.
    leecher.commands.send(start()).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(FileOutput::SendPeer { message, .. })) =
            tokio::time::timeout(Duration::from_millis(50), leecher.outputs.recv()).await
        {
            panic!("a stale fetch resurrected the download: sent {message:?}");
        }
    }
    assert!(
        !partial.exists(),
        "a stale fetch re-created the deleted partial"
    );
}

/// Regression (2026-10-14): a file that leaves the want-set — removed
/// from the playlist (the wrong one of two same-named encodes, removed
/// and replaced), marked watched, its series NotWatching, auto-download
/// switched off — must stop downloading. Pre-fix nothing ever told the
/// file actor: four peers kept pulling the removed file from its only
/// holder for half an hour, saturating his uplink (1200 kB/s up, RTT
/// 1200ms).
#[tokio::test]
async fn a_download_that_leaves_the_want_set_is_cancelled() {
    let bytes = data(64 * 1024);
    let hash = ed2k_hash_bytes(&bytes);
    let mut leecher = spawn_actor("leech", &[]);
    let partial = leecher._cache.path().join(hash.root.to_string());

    leecher
        .commands
        .send(FileCommand::fetch_only(
            hash.root,
            hash.size_bytes,
            vec![PeerId::new("seed")],
            0,
        ))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "download never solicited its source"
        );
        match tokio::time::timeout(Duration::from_millis(50), leecher.outputs.recv()).await {
            Ok(Some(FileOutput::SendPeer { message, .. }))
                if matches!(&*message, PeerMessage::BlockHashRequest { .. }) =>
            {
                break;
            }
            _ => continue,
        }
    }
    assert!(partial.exists(), "an active download holds a partial");

    // The entry is removed: the want-set no longer holds the file.
    leecher
        .commands
        .send(FileCommand::SetDownloads {
            wanted: vec![],
            now_playing: None,
        })
        .await
        .unwrap();
    // Drain cancel-time traffic. The synced availability must stop
    // claiming a download in progress — a stale `Downloading` row
    // would read as "still fetching" to the group.
    let mut retracted = false;
    while let Ok(Some(output)) =
        tokio::time::timeout(Duration::from_millis(100), leecher.outputs.recv()).await
    {
        if let FileOutput::Availability { file, availability } = output
            && file == hash.root
        {
            retracted = availability == dessplay_core::types::FileAvailability::Missing;
        }
    }
    assert!(
        !partial.exists(),
        "an unwanted download must be cancelled and its partial deleted"
    );
    assert!(
        retracted,
        "a cancelled download must retract its availability to Missing"
    );
    // The source answering late must not revive it: a block-hash reply
    // to a cancelled download is ignored, so no chunk is ever asked for.
    leecher
        .commands
        .send(FileCommand::PeerMessage {
            from: PeerId::new("seed"),
            message: Box::new(PeerMessage::BlockHashes {
                file: hash.root,
                hashes: hash.blocks.clone(),
            }),
        })
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(50), leecher.outputs.recv()).await {
            Ok(Some(FileOutput::SendPeer { message, .. })) => {
                panic!("a cancelled download kept talking to its source: {message:?}");
            }
            Ok(Some(FileOutput::OpenTransfer { .. })) => {
                panic!("a cancelled download opened a data stream");
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn single_seed_transfer_completes_with_full_goodput() {
    let bytes = data(2 * ED2K_BLOCK_SIZE as usize + 123_456); // 3 blocks
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "movie.mkv";

    let mut seeder = spawn_actor("seed", &[(filename, &bytes)]);
    let leecher = spawn_actor("leech", &[]);
    make_seeder_ready(&mut seeder, filename, hash.root).await;

    // The leecher learns "seed" has the file and starts downloading.
    leecher
        .commands
        .send(FileCommand::fetch_only(
            hash.root,
            hash.size_bytes,
            vec![PeerId::new("seed")],
            0,
        ))
        .await
        .unwrap();

    let mut actors = [seeder, leecher];
    let outcome = pump_until_complete(&mut actors, "leech", Duration::from_secs(30)).await;

    let path = outcome.completed_path.expect("leecher should complete");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "assembled file matches"
    );

    // Efficiency: every byte transmitted was useful and sent once, so
    // goodput is ~100% and retransmits ~0 (a single clean source).
    let goodput_bps = (hash.size_bytes * 10_000) / outcome.chunk_bytes;
    let retransmit_bps = ((outcome.chunk_bytes - hash.size_bytes) * 10_000) / outcome.chunk_bytes;
    println!(
        "single-seed: {} file bytes, {} transmitted — goodput {}.{:02}%, retransmit {}.{:02}%",
        hash.size_bytes,
        outcome.chunk_bytes,
        goodput_bps / 100,
        goodput_bps % 100,
        retransmit_bps / 100,
        retransmit_bps % 100,
    );
    assert!(
        goodput_bps >= 9_900,
        "goodput should be ~100%: {goodput_bps} bps"
    );
    assert!(
        retransmit_bps <= 100,
        "retransmit should be ~0%: {retransmit_bps} bps"
    );
}

#[tokio::test]
async fn two_seed_transfer_completes_and_stays_efficient() {
    // Two complete sources, both genuinely solicited and used (before the
    // 2026-06-26 review fix, only one was ever solicited, so this silently
    // ran single-source). bulk-mode planning must not double-assign a
    // chunk, so the *only* wasted bytes are the endgame tail: the last
    // <= pipeline_depth chunks are requested from both seeds and the loser
    // is Cancelled. We bound the waste by exactly that tail — a regression
    // to bulk-mode duplication would blow past it (goodput would collapse
    // toward 50%). On a real (large) file this tail is a negligible
    // fraction; it only looks large here because the test file is small.
    let bytes = data(3 * ED2K_BLOCK_SIZE as usize + 50_000); // 4 blocks
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "show.mkv";

    let mut seed_a = spawn_actor("seedA", &[(filename, &bytes)]);
    let mut seed_b = spawn_actor("seedB", &[(filename, &bytes)]);
    let leecher = spawn_actor("leech", &[]);
    make_seeder_ready(&mut seed_a, filename, hash.root).await;
    make_seeder_ready(&mut seed_b, filename, hash.root).await;

    leecher
        .commands
        .send(FileCommand::fetch_only(
            hash.root,
            hash.size_bytes,
            vec![PeerId::new("seedA"), PeerId::new("seedB")],
            0,
        ))
        .await
        .unwrap();

    let mut actors = vec![seed_a, seed_b, leecher];
    let outcome = pump_until_complete(&mut actors, "leech", Duration::from_secs(30)).await;

    let path = outcome.completed_path.expect("leecher should complete");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "assembled file matches"
    );

    let goodput_bps = (hash.size_bytes * 10_000) / outcome.chunk_bytes;
    let wasted = outcome.chunk_bytes - hash.size_bytes;
    // The endgame tail: at most pipeline_depth chunks re-requested from the
    // second seed.
    let endgame_tail =
        u64::from(DownloadConfig::default().pipeline_depth) * dessplay_core::net::CHUNK_SIZE;
    println!(
        "two-seed: {} file bytes, {} transmitted — goodput {}.{:02}%, wasted {wasted} (tail bound {endgame_tail})",
        hash.size_bytes,
        outcome.chunk_bytes,
        goodput_bps / 100,
        goodput_bps % 100,
    );
    // Bulk mode must not duplicate: all waste is the bounded endgame tail.
    assert!(
        wasted <= endgame_tail,
        "waste {wasted} exceeds the endgame tail {endgame_tail} — bulk mode is duplicating chunks"
    );
}

/// A write half that counts every byte the far side accepted — the
/// measure of how much the serve task managed to push into the stream.
struct CountingWrite {
    inner: Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    count: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl tokio::io::AsyncWrite for CountingWrite {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let poll = std::pin::Pin::new(&mut self.inner).poll_write(cx, buf);
        if let std::task::Poll::Ready(Ok(written)) = &poll {
            self.count
                .fetch_add(*written as u64, std::sync::atomic::Ordering::Relaxed);
        }
        poll
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// The slow-reader property, end-to-end shape (2026-07-28 proposal,
/// Testing sketch): a serve stream whose far end never reads a byte
/// must **settle** — the serve task parks on its full stream instead
/// of erroring, spinning, or tearing the serve down — with the bytes
/// the stream accepted bounded by its buffer plus one in-flight chunk
/// frame. The stream-accepted figure alone cannot expose a serve-side
/// read-ahead regression (the transport bounds it regardless), so the
/// sharp half of the property — the serve side's *committed* bytes
/// stay bounded too — lives at the serve-task level:
/// `actors::file::tests::a_never_reading_downloader_bounds_the_serve_sides_committed_bytes`.
#[tokio::test]
async fn a_never_reading_downloader_bounds_the_uploaders_written_bytes() {
    use dessplay_core::net::framing::write_frame;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    const STREAM_BUFFER: usize = 64 * 1024;
    // One partially-written chunk frame can straddle the buffer edge:
    // allow a full chunk plus framing/envelope slack past the buffer.
    let bound = STREAM_BUFFER as u64 + dessplay_core::net::CHUNK_SIZE + 1024;

    // Matrix over file size and stalled-source count — deterministic,
    // no seeds needed (the property is a hard bound, not a
    // distribution).
    for (blocks, stalled_streams) in [(1usize, 1usize), (2, 3)] {
        let bytes = data(blocks * ED2K_BLOCK_SIZE as usize + 77_000);
        let hash = ed2k_hash_bytes(&bytes);
        let filename = "stall.mkv";
        let mut seeder = spawn_actor("seed", &[(filename, &bytes)]);
        make_seeder_ready(&mut seeder, filename, hash.root).await;

        // Sanity: the request backlog dwarfs the allowed bound, so a
        // buffering regression cannot pass by accident.
        let requested_bytes = u64::from(dessplay_core::net::chunk_count(hash.size_bytes))
            * dessplay_core::net::CHUNK_SIZE;
        assert!(
            requested_bytes > 4 * bound,
            "test setup: request backlog ({requested_bytes}) must dwarf the bound ({bound})"
        );

        let mut fars = Vec::new(); // kept alive: dropping closes the stream
        let mut counters = Vec::new();
        for i in 0..stalled_streams {
            let (a, b) = tokio::io::duplex(STREAM_BUFFER);
            let (a_read, a_write) = tokio::io::split(a);
            let (b_read, b_write) = tokio::io::split(b);
            let count = Arc::new(AtomicU64::new(0));
            let near = dessplay_core::net::BiStream {
                send: Box::new(CountingWrite {
                    inner: Box::new(b_write),
                    count: Arc::clone(&count),
                }),
                recv: Box::new(b_read),
            };
            seeder
                .commands
                .send(FileCommand::TransferStream {
                    peer: PeerId::new(format!("slow{i}")),
                    file: hash.root,
                    outbound: false,
                    stream: near,
                })
                .await
                .unwrap();
            // Request the entire file on this stream — then never read.
            let mut far_send: Box<dyn tokio::io::AsyncWrite + Send + Unpin> = Box::new(a_write);
            let request = dessplay_core::wire::encode(&PeerMessage::ChunkRequest {
                file: hash.root,
                chunks: (0..dessplay_core::net::chunk_count(hash.size_bytes)).collect(),
            })
            .unwrap();
            write_frame(&mut far_send, &request).await.unwrap();
            fars.push((far_send, a_read));
            counters.push(count);
        }

        // Let the serve tasks run until every counter has gone quiet —
        // i.e. each task is parked on its full stream.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let before: Vec<u64> = counters.iter().map(|c| c.load(Ordering::Relaxed)).collect();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let after: Vec<u64> = counters.iter().map(|c| c.load(Ordering::Relaxed)).collect();
            if before == after && after.iter().all(|&c| c > 0) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "serve tasks never settled; counters: {after:?}"
            );
        }

        for (i, count) in counters.iter().enumerate() {
            let written = count.load(Ordering::Relaxed);
            assert!(
                written <= bound,
                "stalled stream {i} (blocks={blocks}, streams={stalled_streams}): \
                 {written} bytes written, bound {bound} — the serve side is buffering \
                 instead of blocking on its stream"
            );
        }
        drop(fars);
    }
}

/// The answered-request contract (2026-08-12 review, HIGH): a stream
/// open the network layer cannot satisfy is answered with
/// `TransferStreamFailed`, and the file actor must clear its pending
/// queue and re-request a stream on a later tick. Pre-fix the queued
/// messages latched "already asked" forever — the failure answer did
/// not exist, nothing retried, and the transfer wedged until restart
/// (one 30-second wifi blip during the first open was enough).
#[tokio::test]
async fn a_failed_stream_open_is_retried_and_the_transfer_completes() {
    let bytes = data(ED2K_BLOCK_SIZE as usize + 41_000); // 2 blocks
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "blip.mkv";

    let mut seeder = spawn_actor("seed", &[(filename, &bytes)]);
    let leecher = spawn_actor("leech", &[]);
    make_seeder_ready(&mut seeder, filename, hash.root).await;

    leecher
        .commands
        .send(FileCommand::fetch_only(
            hash.root,
            hash.size_bytes,
            vec![PeerId::new("seed")],
            0,
        ))
        .await
        .unwrap();

    // The first open fails (link down); the transfer must still finish.
    let mut actors = [seeder, leecher];
    let outcome = pump_transfer(&mut actors, "leech", Duration::from_secs(30), 1).await;
    let path = outcome
        .completed_path
        .expect("the transfer must recover from a failed stream open");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "assembled file matches"
    );
}

/// The head-of-line fix (protocol v9): a downloader that requests
/// everything and then never reads must not stall serving to anyone
/// else. Pre-v9 all recipients shared one relay stream and one
/// actor-loop serve queue, so exactly this — one saturated or stalled
/// peer — starved every other transfer. Now each serve runs on its own
/// stream/task and blocks only itself.
#[tokio::test]
async fn a_stalled_downloader_does_not_starve_another() {
    use dessplay_core::net::framing::write_frame;

    let bytes = data(ED2K_BLOCK_SIZE as usize + 77_000); // 2 blocks
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "night.mkv";

    let mut seeder = spawn_actor("seed", &[(filename, &bytes)]);
    let leecher = spawn_actor("leech", &[]);
    make_seeder_ready(&mut seeder, filename, hash.root).await;

    // The stalled peer: hand the seeder a serve stream directly, request
    // every chunk on it, and never read a byte of the reply. The serve
    // task fills the stream buffer and blocks — alone.
    let (mut far, near) = {
        let (far, near) = {
            let (a, b) = tokio::io::duplex(64 * 1024);
            let (a_read, a_write) = tokio::io::split(a);
            let (b_read, b_write) = tokio::io::split(b);
            (
                dessplay_core::net::BiStream {
                    send: Box::new(a_write) as Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
                    recv: Box::new(a_read) as Box<dyn tokio::io::AsyncRead + Send + Unpin>,
                },
                dessplay_core::net::BiStream {
                    send: Box::new(b_write) as Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
                    recv: Box::new(b_read) as Box<dyn tokio::io::AsyncRead + Send + Unpin>,
                },
            )
        };
        (far, near)
    };
    seeder
        .commands
        .send(FileCommand::TransferStream {
            peer: PeerId::new("slow"),
            file: hash.root,
            outbound: false,
            stream: near,
        })
        .await
        .unwrap();
    let all_chunks: Vec<u32> = (0..dessplay_core::net::chunk_count(hash.size_bytes)).collect();
    let request = dessplay_core::wire::encode(&PeerMessage::ChunkRequest {
        file: hash.root,
        chunks: all_chunks,
    })
    .unwrap();
    write_frame(&mut far.send, &request).await.unwrap();
    // Keep `far` alive (dropping it would close the stream and free the
    // serve task) but never read: the definition of a stalled peer.

    // Meanwhile a healthy leecher downloads the same file.
    leecher
        .commands
        .send(FileCommand::fetch_only(
            hash.root,
            hash.size_bytes,
            vec![PeerId::new("seed")],
            0,
        ))
        .await
        .unwrap();

    let mut actors = [seeder, leecher];
    let outcome = pump_until_complete(&mut actors, "leech", Duration::from_secs(30)).await;
    let path = outcome
        .completed_path
        .expect("the healthy leecher must complete despite the stalled peer");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "assembled file matches"
    );
    drop(far);
}

/// Regression (2026-12-22): when a slow/stalled source trips the snub
/// timeout, the downloader must **close** its data stream instead of
/// sending `PeerMessage::Cancel` on the still-open stream. Pre-fix,
/// `serve_transfer` had already popped the full request window and
/// written it into QUIC's 16 MiB send buffer (where `Cancel` is a
/// no-op), `snub` removed the source without closing the stream, and
/// the session's next snapshot re-added the source and re-requested the
/// exact same chunks on the same still-open stream behind the buffered
/// data — uploading the entire window twice per snub.
#[tokio::test]
async fn a_snubbed_stream_is_closed_and_does_not_re_request_behind_buffered_chunks() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let bytes = data(2 * ED2K_BLOCK_SIZE as usize + 50_000); // 3 blocks
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "slow_snub.mkv";

    let now = Arc::new(AtomicU64::new(1_700_000_000_000));
    let clk: dessplay::actors::network::Clock = {
        let now = Arc::clone(&now);
        Arc::new(move || now.load(Ordering::Relaxed))
    };
    let dl_cfg = DownloadConfig {
        pipeline_depth: 8,
        max_sources: 4,
        snub_timeout_millis: 5_000,
        urgent_age_millis: u64::MAX,
        ..DownloadConfig::default()
    };

    let mut seeder = spawn_actor_with("seed", &[(filename, &bytes)], Arc::clone(&clk), dl_cfg);
    let leecher = spawn_actor_with("leech", &[], Arc::clone(&clk), dl_cfg);
    make_seeder_ready(&mut seeder, filename, hash.root).await;

    let fetch =
        || FileCommand::fetch_only(hash.root, hash.size_bytes, vec![PeerId::new("seed")], 0);
    leecher.commands.send(fetch()).await.unwrap();

    let mut actors = [seeder, leecher];
    let senders: HashMap<String, mpsc::Sender<FileCommand>> = actors
        .iter()
        .map(|a| (a.name.clone(), a.commands.clone()))
        .collect();

    let streams_opened = Arc::new(AtomicUsize::new(0));
    let first_stream_closed = Arc::new(AtomicBool::new(false));
    let first_stream_buffered = Arc::new(AtomicU64::new(0));
    let release_first_stream = Arc::new(tokio::sync::Notify::new());
    let mut snub_triggered = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut completed_path = None;
    let mut last_refresh = tokio::time::Instant::now();

    while tokio::time::Instant::now() < deadline {
        // Mirror the real session's periodic SetDownloads refresh (~100ms).
        if last_refresh.elapsed() >= Duration::from_millis(100) {
            last_refresh = tokio::time::Instant::now();
            let _ = senders["leech"].send(fetch()).await;
        }
        // Once stream #1 has chunks buffered from the uploader (just like
        // QUIC's 16 MiB send window), jump the clock past the snub timeout.
        if !snub_triggered
            && streams_opened.load(Ordering::Relaxed) == 1
            && first_stream_buffered.load(Ordering::Relaxed) >= dessplay_core::net::CHUNK_SIZE
        {
            snub_triggered = true;
            now.fetch_add(6_000, Ordering::Relaxed);
            // Also mirror a snapshot refresh right after the snub tick.
            let _ = senders["leech"].send(fetch()).await;
        }
        // After snub has fired and the actor had ticks to act, check
        // whether stream #1 was closed; advance past backoff so stream #2
        // opens and completes cleanly.
        if snub_triggered && first_stream_closed.load(Ordering::Relaxed) {
            now.fetch_add(2_000, Ordering::Relaxed);
        }

        let mut idle = true;
        for actor in actors.iter_mut() {
            let from = actor.name.clone();
            let Ok(Some(event)) =
                tokio::time::timeout(Duration::from_millis(20), actor.outputs.recv()).await
            else {
                continue;
            };
            idle = false;
            match event {
                FileOutput::SendPeer { to, message } => {
                    if let Some(target) = senders.get(&to.to_string()) {
                        let _ = target
                            .send(FileCommand::PeerMessage {
                                from: PeerId::new(&from),
                                message,
                            })
                            .await;
                    }
                }
                FileOutput::OpenTransfer { to, file } => {
                    let Some(target) = senders.get(&to.to_string()) else {
                        continue;
                    };
                    let idx = streams_opened.fetch_add(1, Ordering::Relaxed);
                    if idx == 0 {
                        // Stream #1: hold uploader->downloader bytes in a
                        // large buffer until released, and observe whether
                        // the downloader closes the stream on snub.
                        let (down_local, down_far) = bistream_pair();
                        let (up_local, up_far) = {
                            let (a, b) = tokio::io::duplex(4 * 1024 * 1024);
                            let (ar, aw) = tokio::io::split(a);
                            let (br, bw) = tokio::io::split(b);
                            (
                                dessplay_core::net::BiStream {
                                    send: Box::new(aw),
                                    recv: Box::new(ar),
                                },
                                dessplay_core::net::BiStream {
                                    send: Box::new(bw),
                                    recv: Box::new(br),
                                },
                            )
                        };
                        let dessplay_core::net::BiStream {
                            send: mut up_send,
                            recv: mut up_recv,
                        } = up_far;
                        let dessplay_core::net::BiStream {
                            send: mut down_send,
                            recv: mut down_recv,
                        } = down_far;
                        let closed = Arc::clone(&first_stream_closed);
                        tokio::spawn(async move {
                            let _ = tokio::io::copy(&mut down_recv, &mut up_send).await;
                            closed.store(true, Ordering::Relaxed);
                        });
                        let buffered = Arc::clone(&first_stream_buffered);
                        let release = Arc::clone(&release_first_stream);
                        let closed_data = Arc::clone(&first_stream_closed);
                        tokio::spawn(async move {
                            let mut held = Vec::new();
                            let mut buf = [0u8; 16 * 1024];
                            // Drain into our in-flight buffer while holding
                            // delivery, mimicking bytes queued in QUIC.
                            loop {
                                tokio::select! {
                                    n = up_recv.read(&mut buf) => match n {
                                        Ok(0) | Err(_) => break,
                                        Ok(n) => {
                                            held.extend_from_slice(&buf[..n]);
                                            buffered.fetch_add(n as u64, Ordering::Relaxed);
                                        }
                                    },
                                    _ = release.notified() => {
                                        let _ = down_send.write_all(&held).await;
                                        let _ = tokio::io::copy(&mut up_recv, &mut down_send).await;
                                        break;
                                    }
                                }
                                if closed_data.load(Ordering::Relaxed) {
                                    break;
                                }
                            }
                        });
                        let _ = senders[&from]
                            .send(FileCommand::TransferStream {
                                peer: to.clone(),
                                file,
                                outbound: true,
                                stream: down_local,
                            })
                            .await;
                        let _ = target
                            .send(FileCommand::TransferStream {
                                peer: PeerId::new(&from),
                                file,
                                outbound: false,
                                stream: up_local,
                            })
                            .await;
                    } else {
                        let counter = Arc::new(AtomicU64::new(0));
                        let (down, up) = pumped_stream_pair(counter);
                        let _ = senders[&from]
                            .send(FileCommand::TransferStream {
                                peer: to.clone(),
                                file,
                                outbound: true,
                                stream: down,
                            })
                            .await;
                        let _ = target
                            .send(FileCommand::TransferStream {
                                peer: PeerId::new(&from),
                                file,
                                outbound: false,
                                stream: up,
                            })
                            .await;
                    }
                }
                FileOutput::DownloadComplete { path, .. } if from == "leech" => {
                    completed_path = Some(path);
                    break;
                }
                _ => {}
            }
        }
        if completed_path.is_some() {
            break;
        }
        if idle {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    release_first_stream.notify_waiters();
    assert!(
        first_stream_closed.load(Ordering::Relaxed),
        "snub must close the stalled data stream rather than keeping it open behind buffered chunks"
    );
    assert!(
        streams_opened.load(Ordering::Relaxed) >= 2,
        "after closing the snubbed stream, recovery must open a fresh stream"
    );
    let path = completed_path.expect("transfer must complete on the replacement stream");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

/// Regression (2026-12-22 Deca-Dence 4x upload incident): when one slow
/// interactive peer (`dagger`) holds the sole copy and a colocated seeder
/// (`tsugumi`) plus two interactive peers (`nero`, `baughn`) all need it,
/// `tsugumi` serves verified ed2k blocks incrementally while still
/// downloading, and `nero`/`baughn` prefer `tsugumi` over `dagger`.
/// Result: `dagger` uploads ~1x the file size instead of 3x, and all
/// three downloaders finish byte-for-byte intact.
#[tokio::test]
async fn seeder_relayed_fanout_limits_origin_upload_to_one_copy() {
    use dessplay::download::DownloadSource;
    use dessplay_core::types::FileAvailability;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    // 3 ed2k blocks (~19.5 MB, 77 chunks) so multiple blocks verify and
    // push incremental FileAvailability updates while tsugumi downloads.
    let bytes = data(2 * ED2K_BLOCK_SIZE as usize + 50_000);
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "deca_dence_01.mkv";

    let mut dagger = spawn_actor("dagger", &[(filename, &bytes)]);
    let tsugumi = spawn_actor("tsugumi", &[]);
    let nero = spawn_actor("nero", &[]);
    let baughn = spawn_actor("baughn", &[]);
    make_seeder_ready(&mut dagger, filename, hash.root).await;

    // Tsugumi downloads from dagger; nero and baughn start with dagger as
    // fallback and switch to preferring tsugumi the instant tsugumi
    // announces Downloading (at 0% on BlockHashes::Have).
    tsugumi
        .commands
        .send(FileCommand::fetch_only_sources(
            hash.root,
            hash.size_bytes,
            vec![DownloadSource::ready(PeerId::new("dagger"))],
            0,
        ))
        .await
        .unwrap();
    // Start nero & baughn with tsugumi already known as preferred_partial
    // alongside dagger as fallback (the steady-state fanout topology).
    let interactive_sources = |tsugumi_ready: bool| {
        vec![
            if tsugumi_ready {
                DownloadSource::preferred_ready(PeerId::new("tsugumi"))
            } else {
                DownloadSource::preferred_partial(PeerId::new("tsugumi"))
            },
            DownloadSource::ready(PeerId::new("dagger")),
        ]
    };
    for name in [&nero, &baughn] {
        name.commands
            .send(FileCommand::fetch_only_sources(
                hash.root,
                hash.size_bytes,
                interactive_sources(false),
                0,
            ))
            .await
            .unwrap();
    }

    let mut actors = [dagger, tsugumi, nero, baughn];
    let senders: HashMap<String, mpsc::Sender<FileCommand>> = actors
        .iter()
        .map(|a| (a.name.clone(), a.commands.clone()))
        .collect();

    let mut bytes_from: HashMap<String, Arc<AtomicU64>> = HashMap::new();
    for name in ["dagger", "tsugumi", "nero", "baughn"] {
        bytes_from.insert(name.to_string(), Arc::new(AtomicU64::new(0)));
    }
    let mut completed: HashMap<String, PathBuf> = HashMap::new();
    let mut tsugumi_served_while_downloading = false;
    let mut tsugumi_announced_zero_pct = false;
    let mut tsugumi_complete = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline && completed.len() < 3 {
        let mut idle = true;
        for actor in actors.iter_mut() {
            let from = actor.name.clone();
            let Ok(Some(event)) =
                tokio::time::timeout(Duration::from_millis(10), actor.outputs.recv()).await
            else {
                continue;
            };
            idle = false;
            match event {
                FileOutput::SendPeer { to, message } => {
                    if from == "tsugumi"
                        && !tsugumi_complete
                        && matches!(*message, PeerMessage::FileAvailability { .. })
                    {
                        tsugumi_served_while_downloading = true;
                    }
                    if let Some(target) = senders.get(&to.to_string()) {
                        let _ = target
                            .send(FileCommand::PeerMessage {
                                from: PeerId::new(&from),
                                message,
                            })
                            .await;
                    }
                }
                FileOutput::OpenTransfer { to, file } => {
                    let uploader = to.to_string();
                    if uploader == "tsugumi" && !tsugumi_complete {
                        tsugumi_served_while_downloading = true;
                    }
                    let Some(target) = senders.get(&uploader) else {
                        continue;
                    };
                    let counter = Arc::clone(&bytes_from[&uploader]);
                    let (down, up) = pumped_stream_pair(counter);
                    let _ = senders[&from]
                        .send(FileCommand::TransferStream {
                            peer: to.clone(),
                            file,
                            outbound: true,
                            stream: down,
                        })
                        .await;
                    let _ = target
                        .send(FileCommand::TransferStream {
                            peer: PeerId::new(&from),
                            file,
                            outbound: false,
                            stream: up,
                        })
                        .await;
                }
                FileOutput::Availability { availability, .. } if from == "tsugumi" => {
                    if matches!(
                        availability,
                        FileAvailability::Downloading { progress_bps: 0 }
                    ) {
                        tsugumi_announced_zero_pct = true;
                    }
                    if availability == FileAvailability::Ready {
                        for peer in ["nero", "baughn"] {
                            let _ = senders[peer]
                                .send(FileCommand::fetch_only_sources(
                                    hash.root,
                                    hash.size_bytes,
                                    interactive_sources(true),
                                    0,
                                ))
                                .await;
                        }
                    }
                }
                FileOutput::DownloadComplete { path, .. } => {
                    if from == "tsugumi" {
                        tsugumi_complete = true;
                    }
                    completed.insert(from, path);
                }
                _ => {}
            }
        }
        if idle {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    for who in ["tsugumi", "nero", "baughn"] {
        let path = completed
            .get(who)
            .unwrap_or_else(|| panic!("{who} did not complete"));
        assert_eq!(
            std::fs::read(path).unwrap(),
            bytes,
            "{who}'s assembled file must match byte-for-byte"
        );
    }
    assert!(
        tsugumi_announced_zero_pct,
        "seeder must emit initial 0% Downloading on BlockHashes::Have so peers discover it immediately"
    );
    assert!(
        tsugumi_served_while_downloading,
        "seeder must serve partial availability / chunks before reaching DownloadComplete"
    );

    let dagger_up = bytes_from["dagger"].load(Ordering::Relaxed);
    let tsugumi_up = bytes_from["tsugumi"].load(Ordering::Relaxed);
    let file_len = bytes.len() as u64;
    // Dagger must upload ~1x the file (only to tsugumi), never ~3x.
    assert!(
        dagger_up <= (file_len as f64 * 1.05) as u64,
        "dagger uploaded {dagger_up} bytes for a {file_len}-byte file ({:.2}x); expected ~1.0x",
        dagger_up as f64 / file_len as f64
    );
    // Tsugumi must carry the fanout (~2x: once to nero, once to baughn).
    assert!(
        tsugumi_up >= file_len * 2,
        "tsugumi uploaded only {tsugumi_up} bytes; expected >= 2x ({}) for nero + baughn",
        file_len * 2
    );
}

/// If the partial-serving seeder crashes mid-download after serving part
/// of the file, interactive peers fall back cleanly to the origin peer
/// and finish with exact bytes.
#[tokio::test]
async fn seeder_crash_mid_download_falls_back_to_origin_peer() {
    use dessplay::download::DownloadSource;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let bytes = data(2 * ED2K_BLOCK_SIZE as usize + 50_000);
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "seeder_crash.mkv";

    let mut dagger = spawn_actor("dagger", &[(filename, &bytes)]);
    let tsugumi = spawn_actor("tsugumi", &[]);
    let nero = spawn_actor("nero", &[]);
    make_seeder_ready(&mut dagger, filename, hash.root).await;

    tsugumi
        .commands
        .send(FileCommand::fetch_only_sources(
            hash.root,
            hash.size_bytes,
            vec![DownloadSource::ready(PeerId::new("dagger"))],
            0,
        ))
        .await
        .unwrap();
    nero.commands
        .send(FileCommand::fetch_only_sources(
            hash.root,
            hash.size_bytes,
            vec![
                DownloadSource::preferred_partial(PeerId::new("tsugumi")),
                DownloadSource::ready(PeerId::new("dagger")),
            ],
            0,
        ))
        .await
        .unwrap();

    let mut actors = vec![dagger, tsugumi, nero];
    let mut senders: HashMap<String, mpsc::Sender<FileCommand>> = actors
        .iter()
        .map(|a| (a.name.clone(), a.commands.clone()))
        .collect();

    let tsugumi_up = Arc::new(AtomicU64::new(0));
    let dagger_up = Arc::new(AtomicU64::new(0));
    let mut crashed = false;
    let mut nero_path = None;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline && nero_path.is_none() {
        // Crash tsugumi once it has served at least one chunk to nero.
        if !crashed && tsugumi_up.load(Ordering::Relaxed) >= dessplay_core::net::CHUNK_SIZE {
            crashed = true;
            senders.remove("tsugumi");
            actors.retain(|a| a.name != "tsugumi");
            let _ = senders["nero"]
                .send(FileCommand::fetch_only_sources(
                    hash.root,
                    hash.size_bytes,
                    vec![DownloadSource::ready(PeerId::new("dagger"))],
                    0,
                ))
                .await;
        }
        let mut idle = true;
        for actor in actors.iter_mut() {
            let from = actor.name.clone();
            let Ok(Some(event)) =
                tokio::time::timeout(Duration::from_millis(10), actor.outputs.recv()).await
            else {
                continue;
            };
            idle = false;
            match event {
                FileOutput::SendPeer { to, message } => {
                    if let Some(target) = senders.get(&to.to_string()) {
                        let _ = target
                            .send(FileCommand::PeerMessage {
                                from: PeerId::new(&from),
                                message,
                            })
                            .await;
                    }
                }
                FileOutput::OpenTransfer { to, file } => {
                    let uploader = to.to_string();
                    let Some(target) = senders.get(&uploader) else {
                        let _ = senders[&from]
                            .send(FileCommand::TransferStreamFailed { peer: to, file })
                            .await;
                        continue;
                    };
                    let counter = if uploader == "tsugumi" {
                        Arc::clone(&tsugumi_up)
                    } else {
                        Arc::clone(&dagger_up)
                    };
                    let (down, up) = pumped_stream_pair(counter);
                    let _ = senders[&from]
                        .send(FileCommand::TransferStream {
                            peer: to.clone(),
                            file,
                            outbound: true,
                            stream: down,
                        })
                        .await;
                    let _ = target
                        .send(FileCommand::TransferStream {
                            peer: PeerId::new(&from),
                            file,
                            outbound: false,
                            stream: up,
                        })
                        .await;
                }
                FileOutput::DownloadComplete { path, .. } if from == "nero" => {
                    nero_path = Some(path);
                    break;
                }
                _ => {}
            }
        }
        if idle {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    assert!(crashed, "tsugumi must have served chunks before crashing");
    let path = nero_path.expect("nero must recover via dagger after tsugumi crashes");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

/// An older/broken seeder that advertises `Downloading` but ignores
/// `BlockHashRequest` triggers fallback to the origin peer after a
/// single `snub_timeout` (not the longer `preferred_stall_timeout`).
#[tokio::test]
async fn unresponsive_partial_seeder_falls_back_to_origin_peer() {
    use dessplay::download::DownloadSource;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let bytes = data(ED2K_BLOCK_SIZE as usize + 50_000);
    let hash = ed2k_hash_bytes(&bytes);
    let filename = "old_seeder.mkv";

    let now = Arc::new(AtomicU64::new(1_700_000_000_000));
    let clk: dessplay::actors::network::Clock = {
        let now = Arc::clone(&now);
        Arc::new(move || now.load(Ordering::Relaxed))
    };
    let dl_cfg = DownloadConfig {
        snub_timeout_millis: 5_000,
        preferred_stall_timeout_millis: 180_000,
        ..DownloadConfig::default()
    };

    let mut dagger = spawn_actor_with("dagger", &[(filename, &bytes)], Arc::clone(&clk), dl_cfg);
    let nero = spawn_actor_with("nero", &[], Arc::clone(&clk), dl_cfg);
    make_seeder_ready(&mut dagger, filename, hash.root).await;

    // Nero lists an unresponsive "old-tsugumi" as preferred_partial and
    // dagger as fallback.
    nero.commands
        .send(FileCommand::fetch_only_sources(
            hash.root,
            hash.size_bytes,
            vec![
                DownloadSource::preferred_partial(PeerId::new("old-tsugumi")),
                DownloadSource::ready(PeerId::new("dagger")),
            ],
            0,
        ))
        .await
        .unwrap();

    let mut actors = [dagger, nero];
    let senders: HashMap<String, mpsc::Sender<FileCommand>> = actors
        .iter()
        .map(|a| (a.name.clone(), a.commands.clone()))
        .collect();

    let mut saw_solicit_to_old = false;
    let mut jumped = false;
    let mut nero_path = None;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline && nero_path.is_none() {
        if saw_solicit_to_old && !jumped {
            jumped = true;
            // Jump past 1 snub_timeout (5s), well short of 180s stall timeout.
            now.fetch_add(6_000, Ordering::Relaxed);
        }
        let mut idle = true;
        for actor in actors.iter_mut() {
            let from = actor.name.clone();
            let Ok(Some(event)) =
                tokio::time::timeout(Duration::from_millis(20), actor.outputs.recv()).await
            else {
                continue;
            };
            idle = false;
            match event {
                FileOutput::SendPeer { to, message } => {
                    if to.to_string() == "old-tsugumi"
                        && matches!(*message, PeerMessage::BlockHashRequest { .. })
                    {
                        // Old seeder drops the request silently.
                        saw_solicit_to_old = true;
                        continue;
                    }
                    if let Some(target) = senders.get(&to.to_string()) {
                        let _ = target
                            .send(FileCommand::PeerMessage {
                                from: PeerId::new(&from),
                                message,
                            })
                            .await;
                    }
                }
                FileOutput::OpenTransfer { to, file } => {
                    let Some(target) = senders.get(&to.to_string()) else {
                        continue;
                    };
                    let (down, up) = pumped_stream_pair(Arc::new(AtomicU64::new(0)));
                    let _ = senders[&from]
                        .send(FileCommand::TransferStream {
                            peer: to.clone(),
                            file,
                            outbound: true,
                            stream: down,
                        })
                        .await;
                    let _ = target
                        .send(FileCommand::TransferStream {
                            peer: PeerId::new(&from),
                            file,
                            outbound: false,
                            stream: up,
                        })
                        .await;
                }
                FileOutput::DownloadComplete { path, .. } if from == "nero" => {
                    nero_path = Some(path);
                    break;
                }
                _ => {}
            }
        }
        if idle {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    assert!(saw_solicit_to_old, "nero must have solicited old-tsugumi");
    let path = nero_path.expect("nero must fall back to dagger after one snub timeout");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}
