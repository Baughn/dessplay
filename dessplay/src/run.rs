//! The headless composition root: everything `main()` does beyond flag
//! parsing. Builds the QUIC connector (TOFU-pinned), loads settings and
//! stored state, spawns the client actors, and runs the event loop
//! until Ctrl-C (graceful Goodbye) or auth failure.
//!
//! Phase 6 grows an interactive sibling with the UI actor; `--seeder`
//! keeps using this one forever. See architecture.md (Composition
//! Root).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use dessplay_core::net::quic::QuicConnector;
use dessplay_core::net::{DEFAULT_PORT, Role};
use dessplay_core::types::UserId;
use tokio::sync::mpsc;

use crate::actors::network::{NetworkCommand, NetworkEvent};
use crate::actors::sync::{SyncCommand, SyncEvent};
use crate::client::{ClientConfig, ClientEvent, SyncConfigExtras, spawn_client};
use crate::storage::Storage;

/// Everything `main()` parses from flags. `None` means "fall back to
/// stored settings / environment / defaults".
#[derive(Debug, Default)]
pub struct HeadlessArgs {
    /// Launcher-owned track file (interactive settings only).
    pub update_track_file: Option<PathBuf>,
    /// Runtime terminal layout discovery (interactive mode only).
    pub layout_options: crate::ui::layout::LayoutOptions,
    /// Run as a seeder: no settings database, flags/env only, never
    /// gates playback.
    pub seeder: bool,
    /// Run as the oracle (design.md, Oracle): stateless like a seeder,
    /// but serves no files. It answers `oracle:` questions in chat.
    pub oracle: bool,
    /// Server `host[:port]`.
    pub server: Option<String>,
    /// Username.
    pub username: Option<String>,
    /// Room password.
    pub password: Option<String>,
    /// Hex-encoded server certificate fingerprint to pin (mainly for
    /// seeders, which persist nothing).
    pub fingerprint: Option<String>,
    /// Settings/state database override. Honored in every mode.
    pub db_path: Option<PathBuf>,
    /// Media roots to search/serve. Overrides the stored roots for this
    /// run when non-empty (a seeder has none stored, so it always uses
    /// these). The cache dir is always added as a root automatically.
    pub media_roots: Vec<PathBuf>,
    /// Download-cache directory override (defaults to the standard
    /// cache). Honored in every mode.
    pub cache_dir: Option<PathBuf>,
    /// Attach to a user-launched mpv at this IPC socket instead of
    /// spawning one (a dev/headless aid). Interactive only.
    pub attach_mpv: Option<PathBuf>,
}

impl HeadlessArgs {
    /// Seeders and the oracle persist no settings or state and are
    /// configured by flags/env only.
    pub fn stateless(&self) -> bool {
        self.seeder || self.oracle
    }
}

/// Forward the local UI lines produced by the session shell (subtitle
/// lines and the narrator's system chat lines) to the UI. Both are local
/// only — never synced — and share the chat interleave domain.
fn forward_ui_lines(ui: &crate::ui::delivery::UiSender, lines: crate::session::UiLines) {
    use crate::ui::shell::UiInput;
    for line in lines.subtitles {
        let _ = ui.send(UiInput::Subtitle {
            text: line.text,
            speaker: line.speaker,
            video_millis: line.video_millis,
            arrival_millis: line.arrival_millis,
        });
    }
    for notice in lines.system {
        let _ = ui.send(UiInput::System {
            timestamp: notice.timestamp,
            text: notice.text,
        });
    }
}

/// The wall clock in unix millis — the client-side equivalent of the
/// server's shared clock source.
fn system_clock() -> Arc<dyn Fn() -> u64 + Send + Sync> {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    })
}

/// The download cache directory: `$XDG_CACHE_HOME/dessplay/files/`
/// (design.md, Download Cache). Created if absent.
fn download_cache_dir() -> Result<PathBuf, String> {
    let dir = dirs::cache_dir()
        .ok_or("cannot determine the cache directory")?
        .join("dessplay")
        .join("files");
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Resolve the download-cache directory: the `--cache-dir` flag wins,
/// else the standard `$XDG_CACHE_HOME/dessplay/files/`. Honored in every
/// mode — the single-instance-lock docs tell users to run a second
/// instance with its own `--db` and `--cache-dir`, which only works if
/// interactive mode reads the flag too.
fn resolve_cache_dir(args: &HeadlessArgs) -> Result<PathBuf, String> {
    match &args.cache_dir {
        Some(dir) => Ok(dir.clone()),
        None => download_cache_dir(),
    }
}

/// Resolve the *runtime* media roots: the repeatable `--media-root` flag
/// wins when non-empty, else the `stored` roots. A non-empty flag overrides
/// the settings-DB roots for this run only, mirroring how `--username` /
/// `--server` override their stored settings. A seeder has no stored roots,
/// so it always uses the flag.
///
/// These are the roots the file actor actually uses at runtime (library
/// scan, file resolution, serving). They are deliberately distinct from the
/// *persistable* base computed by [`resolve_runtime_media_roots`]: the flag
/// override must never be written back to the database.
fn resolve_media_roots(flag: &[PathBuf], stored: Vec<PathBuf>) -> Vec<PathBuf> {
    if flag.is_empty() {
        stored
    } else {
        flag.to_vec()
    }
}

/// The media-roots analogue of [`resolve_runtime_identity`]: split the
/// `--media-root` override and the stored roots into the runtime roots and
/// the *persistable* base, the single chokepoint that keeps a one-off
/// `--media-root` out of the database.
///
/// The repeatable `--media-root` flag is a runtime override: it decides the
/// roots the file actor scans/serves/resolves from, but per design.md (Data
/// Storage: "Command-line flags and environment variables override stored
/// settings at runtime but are never persisted") it must never be written
/// back. So the *persistable base* keeps the stored roots and only takes the
/// flag as a first-run prefill (when nothing is stored — the settings modal
/// then turns it into an editable default the user confirms before it
/// persists). The UI is seeded with, and a later settings save writes, this
/// persistable base (or roots the user actually edited in the modal), never
/// an untouched flag override. The runtime roots still honour the flag (flag
/// wins when non-empty, else stored).
fn resolve_runtime_media_roots(flag: &[PathBuf], stored: Vec<PathBuf>) -> RuntimeMediaRoots {
    let runtime = resolve_media_roots(flag, stored.clone());
    // Persistable base: keep the stored roots; only prefill with the flag
    // when nothing is stored, so a later settings save cannot persist a
    // one-off override.
    let persistable = if stored.is_empty() {
        flag.to_vec()
    } else {
        stored
    };
    RuntimeMediaRoots {
        runtime,
        persistable,
    }
}

/// The split produced by [`resolve_runtime_media_roots`].
struct RuntimeMediaRoots {
    /// Roots the file actor uses at runtime (scan/serve/resolve); honours the
    /// `--media-root` override.
    runtime: Vec<PathBuf>,
    /// Roots seeded into the UI and persisted on save: the stored base, or
    /// the flag as a first-run prefill when nothing is stored. Never an
    /// untouched override.
    persistable: Vec<PathBuf>,
}

/// The file actor's archive policy from the persisted settings.
fn archive_policy(settings: &crate::config::Settings) -> crate::actors::file::ArchivePolicy {
    crate::actors::file::ArchivePolicy {
        subdirectory: settings.archive_subdirectory,
        auto_on_watched: settings.auto_archive,
    }
}

/// The peer-download tuning shared by every mode that downloads.
///
/// The request window is **not a throttle** since protocol v9: chunk
/// data flows on per-transfer streams paced by BBR and end-to-end
/// stream backpressure, so the window only needs to be deep enough that
/// the uploader never idles waiting for the next request (≥ the
/// bandwidth-delay product: 64 × 250 KiB = 16 MB covers 250 Mbit at
/// ~500 ms of relay round trip). Excess queues as indices at the
/// uploader, not as bytes in the network — that's the point. The old
/// `--pipeline-depth` flag is gone with the old role.
fn download_config(_args: &HeadlessArgs) -> crate::download::DownloadConfig {
    crate::download::DownloadConfig {
        pipeline_depth: 64,
        ..Default::default()
    }
}

/// The Nyaa browse-import wiring for interactive clients: a librqbit
/// session at `<cache>/torrents/` plus the live nyaa search. Seeders
/// deliberately get none of this — the browse import is an interactive
/// feature, and a file nyaa can supply makes the seeder redundant; its
/// job is the rare, peer-only files. A session that fails to start
/// (port trouble, unwritable cache) disables the torrent path with a
/// warning — the peer transfer still works — rather than failing
/// startup.
async fn torrent_wiring(
    cache_dir: &std::path::Path,
    upload_limit: Option<u64>,
) -> (
    Option<Arc<dyn crate::torrent::engine::TorrentEngine>>,
    Option<Arc<dyn crate::torrent::nyaa::NyaaSource>>,
) {
    match crate::torrent::rqbit::RqbitEngine::new(cache_dir.join("torrents"), upload_limit).await {
        Ok(engine) => (
            Some(engine as Arc<dyn crate::torrent::engine::TorrentEngine>),
            Some(Arc::new(crate::torrent::nyaa::HttpNyaaSource)
                as Arc<dyn crate::torrent::nyaa::NyaaSource>),
        ),
        Err(e) => {
            tracing::warn!("torrent downloads disabled: {e}");
            (None, None)
        }
    }
}

/// Append the default port unless the address already has one. A
/// `host:port` has exactly one colon; a bracketed IPv6 literal carries
/// its port after `]:` (and if it has none, just needs `:port` appended,
/// *not* another pair of brackets); multiple colons without brackets is a
/// bare IPv6 literal that needs wrapping.
fn with_default_port(server: &str) -> String {
    // An already-bracketed literal: keep it as-is if it has a port after
    // `]:`, otherwise append the port directly (wrapping it again would
    // produce a malformed `[[::1]]:port`).
    if server.starts_with('[') {
        return if server.contains("]:") {
            server.to_string()
        } else {
            format!("{server}:{DEFAULT_PORT}")
        };
    }
    match server.matches(':').count() {
        // host:port — already has one.
        1 => server.to_string(),
        // A bare, unbracketed IPv6 literal (2+ colons) needs wrapping.
        n if n >= 2 => format!("[{server}]:{DEFAULT_PORT}"),
        // A bare hostname or IPv4.
        _ => format!("{server}:{DEFAULT_PORT}"),
    }
}

/// Resolve the client's single identity: the `--username` flag wins,
/// then the stored setting, then the OS user (`$USER` / `%USERNAME%`,
/// supplied by the caller). The UI, the session, and auth all derive
/// from this one value — if they disagree, your own writes (manual
/// override) are keyed under a name your PeerList row doesn't carry, so
/// your readiness never shows on your own screen.
fn resolve_username(
    flag: Option<String>,
    stored: Option<String>,
    env_user: Option<String>,
) -> Option<String> {
    flag.or(stored).or(env_user)
}

/// Split the stored settings + the username override into the runtime
/// identity and the *persistable* settings, the single chokepoint that
/// keeps a one-off `--username` out of the database.
///
/// The `--username` flag (and the `$USER` / `%USERNAME%` fallback) is a
/// runtime override: it decides the identity used for the UI, session, and
/// auth — which MUST agree (2026-06-14) — but per design.md (Data Storage:
/// "Command-line flags and environment variables override stored settings
/// at runtime but are never persisted") it must never be written back. So
/// this leaves `settings.username` at its **stored** value and only
/// *prefills* it (flag, then `$USER`) when nothing is stored — i.e.
/// first-run, where the settings modal turns the prefill into an editable
/// default the user confirms before it persists. A later settings save can
/// therefore only ever write the stored value or one the user actually
/// typed, never an untouched flag override. The returned identity still
/// honours the flag (flag > stored > `$USER`).
fn resolve_runtime_identity(
    settings: &mut crate::config::Settings,
    flag_username: Option<String>,
    env_user: Option<String>,
) -> Option<String> {
    let stored = settings.username.take();
    // Runtime identity: flag wins, then stored, then $USER.
    let identity = resolve_username(flag_username.clone(), stored.clone(), env_user.clone());
    // Persistable username: keep the stored value; only prefill (flag, then
    // $USER) when nothing is stored. The flag NEVER overrides a stored
    // username here, so a later settings save cannot persist a one-off
    // override.
    settings.username = stored.or(flag_username).or(env_user);
    identity
}

/// Everything needed to spawn a client against the configured server:
/// the resolved connector, identity, and the settings/TOFU storage
/// handle. Shared by the headless run and the importer.
pub(crate) struct ClientSetup {
    pub connector: Arc<QuicConnector>,
    /// Dials the transfer connection: same host, control port + 1,
    /// bulk DSCP tag (network-design: the two-connection DSCP split).
    pub transfer_connector: Arc<QuicConnector>,
    pub username: String,
    pub password: String,
    /// Settings/TOFU handle (interactive only — seeders persist
    /// nothing).
    pub storage: Option<Storage>,
    pub server_addr_str: String,
    /// No fingerprint was pinned; persist the observed one after the
    /// first successful connect.
    pub first_use: bool,
}

/// Resolve settings (stored < env < flags), the server address, and
/// the TOFU pin.
pub(crate) async fn prepare(args: &HeadlessArgs) -> Result<ClientSetup, String> {
    // Settings: stored for interactive clients (flags override, never
    // persisted), flags/env only for seeders.
    let phase = std::time::Instant::now();
    let storage = if args.stateless() {
        None
    } else {
        let path = match &args.db_path {
            Some(path) => path.clone(),
            None => Storage::default_path().ok_or("cannot determine the data directory")?,
        };
        Some(Storage::open(&path).map_err(|e| format!("opening {}: {e}", path.display()))?)
    };
    let settings = match &storage {
        Some(storage) => storage
            .load_settings()
            .map_err(|e| format!("loading settings: {e}"))?,
        None => crate::config::Settings::default(),
    };
    tracing::info!(
        elapsed_ms = phase.elapsed().as_millis() as u64,
        "storage opened and settings loaded"
    );

    let username = args
        .username
        .clone()
        .or(settings.username)
        .ok_or("no username configured; pass --username")?;
    // Precedence: flag > env > stored settings. Log the source (never
    // the password) — an auth rejection is usually a precedence
    // surprise, and the log should settle which password was used.
    let (password, password_source) = match args.password.clone() {
        Some(password) => (Some(password), "flag"),
        None => match std::env::var("DESSPLAY_PASSWORD").ok() {
            Some(password) => (Some(password), "env"),
            None => (settings.password, "stored settings"),
        },
    };
    let password =
        password.ok_or("no password configured; pass --password or set DESSPLAY_PASSWORD")?;
    tracing::info!(source = password_source, "password resolved");
    let server = args.server.clone().unwrap_or(settings.server);

    // Resolve and pin.
    let phase = std::time::Instant::now();
    let server_addr_str = with_default_port(&server);
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host(&server_addr_str)
        .await
        .map_err(|e| format!("resolving {server_addr_str}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("{server_addr_str} resolved to no addresses"));
    }
    // Interleave families so a black-holed IPv6 path falls through to
    // IPv4 after one per-address timeout, not after every AAAA address
    // (post-sleep stale NDP ate v6 for ~90s while v4 worked; 2026-07-06).
    let addrs = dessplay_core::net::quic::interleave_families(addrs);
    tracing::info!(
        resolved = ?addrs,
        elapsed_ms = phase.elapsed().as_millis() as u64,
        "resolved {server_addr_str}"
    );
    let server_name = server_addr_str
        .rsplit_once(':')
        .map(|(host, _)| host.trim_matches(['[', ']']))
        .unwrap_or(&server_addr_str)
        .to_string();

    let pinned = match &args.fingerprint {
        Some(hex) => Some(decode_hex(hex)?),
        None => match &storage {
            Some(storage) => storage
                .tofu_fingerprint(&server_addr_str)
                .map_err(|e| format!("reading pinned fingerprint: {e}"))?,
            None => None,
        },
    };
    let first_use = pinned.is_none();
    if first_use {
        tracing::warn!("no pinned fingerprint for {server_addr_str}; trusting on first use");
    }
    let phase = std::time::Instant::now();
    // The transfer connection lives at the control port + 1 by
    // convention (the server always binds both), on its own socket so
    // it can carry the bulk DSCP tag while control carries the
    // interactive one. Same addresses, same server name, same TOFU pin
    // (one cert covers both listeners).
    let transfer_addrs: Vec<SocketAddr> = addrs
        .iter()
        .map(|a| {
            let mut a = *a;
            a.set_port(a.port() + dessplay_core::net::quic::TRANSFER_PORT_OFFSET);
            a
        })
        .collect();
    let transfer_addr_str = bump_port(&server_addr_str)?;
    let connector = Arc::new(
        QuicConnector::new(addrs, server_name.clone(), pinned.clone())
            .map_err(|e| format!("building QUIC endpoint: {e}"))?
            .with_dscp(dessplay_core::net::quic::DSCP_CONTROL)
            // Startup resolution goes stale if the server's records
            // change mid-session; failed reconnect passes re-resolve.
            .with_reresolve(server_addr_str.clone()),
    );
    let transfer_connector = Arc::new(
        QuicConnector::new(transfer_addrs, server_name, pinned)
            .map_err(|e| format!("building transfer QUIC endpoint: {e}"))?
            .with_dscp(dessplay_core::net::quic::DSCP_TRANSFER)
            .with_reresolve(transfer_addr_str),
    );
    tracing::info!(
        elapsed_ms = phase.elapsed().as_millis() as u64,
        "QUIC endpoints built"
    );

    Ok(ClientSetup {
        connector,
        transfer_connector,
        username,
        password,
        storage,
        server_addr_str,
        first_use,
    })
}

/// `host:port` with the port bumped by the transfer offset — the
/// transfer connector's re-resolve string.
fn bump_port(addr_str: &str) -> Result<String, String> {
    let (host, port) = addr_str
        .rsplit_once(':')
        .ok_or_else(|| format!("no port in {addr_str}"))?;
    let port: u16 = port
        .parse()
        .map_err(|e| format!("bad port in {addr_str}: {e}"))?;
    Ok(format!(
        "{host}:{}",
        port + dessplay_core::net::quic::TRANSFER_PORT_OFFSET
    ))
}

/// Load the persisted CRDT snapshot, tolerating a codec failure. The
/// local snapshot is only a startup optimisation — the client adopts the
/// authoritative server snapshot on connect — so a blob we can no longer
/// decode (e.g. a CRDT schema change between versions) must never brick
/// startup: drop it and re-sync. Non-codec storage errors still propagate.
fn load_state_tolerant(
    storage: &crate::sync_storage::SyncStorage,
) -> Result<Option<dessplay_core::StateSnapshot>, String> {
    match storage.load_state() {
        Ok(snapshot) => Ok(snapshot),
        Err(crate::storage::StorageError::Codec(e)) => {
            tracing::warn!("discarding unreadable stored state ({e}); re-syncing from server");
            Ok(None)
        }
        Err(e) => Err(format!("loading stored state: {e}")),
    }
}

/// Run the headless client until Ctrl-C. Errors are human-readable —
/// `main()` just prints them.
pub async fn run_headless(args: HeadlessArgs) -> Result<(), String> {
    let start = std::time::Instant::now();
    let seeder = args.seeder;
    let stateless = args.stateless();
    let db_path = args.db_path.clone();
    // The oracle's API key comes from the environment only (the systemd
    // unit exports it from a credential). Check it before connecting.
    let oracle_token = if args.oracle {
        Some(
            std::env::var("ANTHROPIC_API_KEY")
                .ok()
                .filter(|key| !key.trim().is_empty())
                .ok_or("--oracle needs ANTHROPIC_API_KEY in the environment")?,
        )
    } else {
        None
    };

    // Refuse to start if another dessplay process already owns this
    // database/cache. This is the colliding case from the field: a seeder and
    // a client launched from the same home directory with no path overrides
    // share the default db (`Storage::default_path`) and cache, fighting over
    // the same SQLite file and hash-named cache files. Held for the whole
    // process; the advisory lock releases on exit or crash.
    let resolved_db = match &db_path {
        Some(path) => path.clone(),
        None => Storage::default_path().ok_or("cannot determine the data directory")?,
    };
    let cache_dir = resolve_cache_dir(&args)?;
    let _instance_lock = crate::instance_lock::acquire(&resolved_db, Some(&cache_dir))?;

    let setup = prepare(&args).await?;

    // Stored CRDT state, from the sibling sync database (the sync actor
    // owns the handle outright; opening it also completes the one-time
    // move of any legacy crdt_state row — we hold the instance lock).
    let (initial, sync_storage) = if stateless {
        (None, None)
    } else {
        let sync_storage = crate::sync_storage::SyncStorage::open(&resolved_db)
            .map_err(|e| format!("opening sync db for {}: {e}", resolved_db.display()))?;
        let initial = load_state_tolerant(&sync_storage)?;
        (initial, Some(sync_storage))
    };

    // The oracle shares the seeder role: headless, never gates playback.
    // A new role would be a wire change old clients can't decode.
    let role = if stateless {
        Role::Seeder
    } else {
        Role::Interactive
    };
    let ClientSetup {
        connector,
        transfer_connector,
        username,
        password,
        storage,
        server_addr_str,
        first_use,
    } = setup;
    let mut handle = spawn_client(
        Arc::clone(&connector),
        Arc::clone(&transfer_connector),
        ClientConfig {
            username: UserId::new(&username),
            password,
            role,
            session_nonce: rand::random(),
            clock: system_clock(),
            sync: SyncConfigExtras {
                initial,
                storage: sync_storage,
                flush_interval: None,
            },
        },
    );
    tracing::info!("{username} ({role:?}) connecting to {server_addr_str}");

    // A seeder auto-fetches the playlist and serves it: spin up its
    // transfer driver (persistent hash cache so a TB-scale store isn't
    // re-hashed on restart; the cache dir is added as a media root, so
    // prior downloads are re-discovered, not re-fetched).
    let (mut seeder_transfer, mut seeder_outputs) = if seeder {
        // Reuse the db/cache paths already resolved (and locked) above.
        let file_storage = Storage::open(&resolved_db)
            .map_err(|e| format!("opening {}: {e}", resolved_db.display()))?;
        let (transfer, outputs) = crate::seeder::SeederTransfer::new(
            UserId::new(&username),
            crate::seeder::seeder_file_config(
                file_storage,
                args.media_roots.clone(),
                cache_dir.clone(),
                system_clock(),
                None,
                download_config(&args),
            ),
            handle.sync.clone(),
            handle.network.clone(),
        );
        (Some(transfer), Some(outputs))
    } else {
        (None, None)
    };

    let (mut oracle, mut oracle_results) = match oracle_token {
        Some(token) => {
            let (oracle, results) = crate::oracle::Oracle::new(
                UserId::new(&username),
                Arc::new(crate::oracle::AnthropicOracle::new(token)),
            );
            tracing::info!("oracle: answering `{}` questions", crate::oracle::TRIGGER);
            (Some(oracle), Some(results))
        }
        None => (None, None),
    };

    // ---- Event loop until Ctrl-C.
    let mut pin_pending = first_use && !stateless;
    let mut first_connected = true;
    let mut first_peer_list = true;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("shutting down");
                break;
            }
            // Seeder file-actor outputs (relay sends, availability,
            // completions). `seeder_outputs` is held separately from the
            // driver so this arm doesn't alias `on_state` below.
            output = async {
                match &mut seeder_outputs {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let (Some(output), Some(transfer)) = (output, seeder_transfer.as_mut()) {
                    transfer.on_file_output(output).await;
                }
            }
            // Finished oracle answers: post them to chat.
            outcome = async {
                match &mut oracle_results {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let (Some(outcome), Some(oracle)) = (outcome, oracle.as_mut()) {
                    oracle.on_outcome(outcome, &handle.sync).await;
                }
            }
            event = handle.events.recv() => {
                let Some(event) = event else { break };
                // Data streams are owned, not cloneable: intercept them
                // before the shared handling below.
                let event = match event {
                    ClientEvent::Network(NetworkEvent::TransferStream {
                        peer,
                        file,
                        outbound,
                        stream,
                    }) => {
                        if let Some(transfer) = seeder_transfer.as_mut() {
                            transfer.on_transfer_stream(peer, file, outbound, stream).await;
                        }
                        continue;
                    }
                    ClientEvent::Network(NetworkEvent::TransferStreamFailed { peer, file }) => {
                        if let Some(transfer) = seeder_transfer.as_mut() {
                            transfer.on_transfer_stream_failed(peer, file).await;
                        }
                        continue;
                    }
                    event => event,
                };
                // Drive the seeder's transfer from each event: route
                // relayed peer messages, then re-plan from fresh state.
                if let Some(transfer) = seeder_transfer.as_mut() {
                    if let ClientEvent::Network(NetworkEvent::Peer { from, message }) = &event {
                        transfer.on_peer(from.clone(), message.clone()).await;
                    }
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    if handle.sync.send(SyncCommand::GetView(tx)).await.is_ok()
                        && let Ok(view) = rx.await
                    {
                        let peers = handle.peers.borrow().clone();
                        transfer.on_state(&view, &peers).await;
                    }
                }
                if let (Some(oracle), ClientEvent::Sync(SyncEvent::StateChanged)) =
                    (oracle.as_mut(), &event)
                {
                    let adopted = *handle.state_adopted.borrow();
                    oracle
                        .on_state_changed(&handle.sync, adopted, (system_clock())())
                        .await;
                }
                match event {
                    ClientEvent::Network(NetworkEvent::Connected { observed_addr }) => {
                        if first_connected {
                            first_connected = false;
                            tracing::info!(
                                since_start_ms = start.elapsed().as_millis() as u64,
                                "first Connected event"
                            );
                        }
                        tracing::info!("connected (we are {observed_addr})");
                        if pin_pending
                            && let Some(storage) = &storage
                            && let Some(fingerprint) = connector.observed_fingerprint()
                        {
                            let now = (system_clock())() as i64;
                            match storage.store_tofu_fingerprint(
                                &server_addr_str,
                                &fingerprint,
                                now,
                            ) {
                                Ok(()) => {
                                    pin_pending = false;
                                    tracing::info!("pinned server fingerprint on first use");
                                }
                                Err(e) => tracing::error!("storing fingerprint: {e}"),
                            }
                        }
                    }
                    ClientEvent::Network(NetworkEvent::Rejected { message }) => {
                        return Err(message.clone());
                    }
                    ClientEvent::Network(NetworkEvent::Disconnected { reason }) => {
                        tracing::warn!("disconnected ({reason}); retrying");
                        // The transfer plane dies with the control
                        // connection: fail any unanswered stream opens.
                        if let Some(transfer) = seeder_transfer.as_mut() {
                            transfer.on_transfer_link_reset().await;
                        }
                    }
                    ClientEvent::Network(NetworkEvent::PeerList { peers, known_offline }) => {
                        if first_peer_list {
                            first_peer_list = false;
                            tracing::info!(
                                since_start_ms = start.elapsed().as_millis() as u64,
                                "first PeerList"
                            );
                        }
                        let listed: Vec<String> = peers
                            .iter()
                            .map(|p| format!("{} [{:?}/{:?}]", p.username, p.role, p.presence))
                            .collect();
                        tracing::info!(
                            "peers: {} (known offline: {})",
                            listed.join(", "),
                            known_offline.len()
                        );
                    }
                    // Relayed peer traffic is internal cross-actor flow
                    // (and high-volume during a transfer) — trace, not
                    // debug; it's already handled by the seeder driver
                    // above. State-sync and clock events are also internal.
                    ClientEvent::Network(NetworkEvent::Peer { .. }) => {
                        tracing::trace!("relayed peer message");
                    }
                    other => tracing::trace!("{other:?}"),
                }
            }
        }
    }

    // Graceful teardown: Goodbye to the server, flush state to SQLite.
    // Each actor drops its command receiver when it exits, so closed()
    // is the completion signal — bounded, because a wedged actor must
    // never hold the process hostage.
    let _ = handle.network.send(NetworkCommand::Shutdown).await;
    let _ = handle.sync.send(SyncCommand::Shutdown).await;
    let done = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        handle.network.closed().await;
        handle.sync.closed().await;
    })
    .await;
    if done.is_err() {
        tracing::error!("actors did not shut down within 5s; exiting anyway");
    }
    Ok(())
}

/// Run the interactive TUI client until quit.
pub async fn run_interactive(args: HeadlessArgs) -> Result<(), String> {
    use crate::actors::sync::SyncCommand;
    use crate::ui::app::Ui;
    use crate::ui::msg::UserAction;
    use crate::ui::shell::{UiInput, run_input_thread, run_ui_thread};

    let start = std::time::Instant::now();
    let db_path = match &args.db_path {
        Some(path) => path.clone(),
        None => Storage::default_path().ok_or("cannot determine the data directory")?,
    };
    let cache_dir = resolve_cache_dir(&args)?;
    // Refuse to start if another dessplay process already owns this
    // database/cache (e.g. a seeder launched from the same home directory
    // with no path overrides). Held for the whole process; released on exit.
    let _instance_lock = crate::instance_lock::acquire(&db_path, Some(&cache_dir))?;
    // Interactive mode owns first-run setup: whether the settings
    // screen opens is decided by the *stored* settings, before any
    // prefills. Prefills ($USER, the .env password, flags) only become
    // the modal's editable defaults.
    let phase = std::time::Instant::now();
    let mut setup_storage =
        Storage::open(&db_path).map_err(|e| format!("opening {}: {e}", db_path.display()))?;
    let mut settings: crate::config::Settings = setup_storage
        .load_settings()
        .map_err(|e| format!("loading settings: {e}"))?;
    settings.launcher_track = args
        .update_track_file
        .clone()
        .map(crate::update_track::LauncherTrack::load)
        .transpose()?;
    // `--media-root` overrides the stored roots for this run (never
    // persisted): `resolve_runtime_media_roots` returns the runtime roots
    // (used by the file actor) alongside the *persistable* base (seeded into
    // the UI and written on save — the stored value, or a first-run prefill,
    // never an untouched override). The runtime roots feed `needs_setup` so a
    // flag-supplied run is not forced into first-run setup merely because the
    // DB has no roots.
    let media_roots = resolve_runtime_media_roots(
        &args.media_roots,
        setup_storage
            .media_roots()
            .map_err(|e| format!("loading media roots: {e}"))?,
    );
    tracing::info!(
        elapsed_ms = phase.elapsed().as_millis() as u64,
        "storage opened and settings loaded"
    );
    let needs_setup = settings.needs_setup() || media_roots.runtime.is_empty();
    // True when an override shadows existing stored roots (the media-roots
    // analogue of `identity_locked`): while set, the file actor keeps the
    // runtime override even after first-run setup confirms stored roots.
    let roots_locked = media_roots.persistable != media_roots.runtime;
    // Resolve the one identity used for the UI, the session, and auth.
    // These MUST agree: the UI keys your own manual-override write by
    // this name, while the Users pane derives your row from the server's
    // PeerList (the auth name) — if they diverge your own readiness
    // never shows (2026-06-14). The flag/env override is kept *out* of the
    // persistable settings (design.md: "flags/env override ... but are
    // never persisted"); `resolve_runtime_identity` returns the runtime
    // identity while leaving `settings.username` at the stored value (only
    // a first-run prefill is folded in, where the modal confirms it).
    let env_user = std::env::var("USER")
        .ok()
        // $USER on Linux/macOS, %USERNAME% on Windows — so the username
        // field starts pre-filled (and the modal saveable) on every OS.
        .or_else(|| std::env::var("USERNAME").ok());
    let runtime_username = resolve_runtime_identity(&mut settings, args.username.clone(), env_user);
    // The identity is "locked" to the runtime override whenever it differs
    // from the persistable username (a `--username` flag over a stored
    // name). While locked, neither this bootstrap nor the UI may move the
    // identity onto a settings-screen value — see the matching guard in
    // `Ui` (app.rs, SettingsSaved) that keeps `self.me` fixed on save.
    let identity_locked = settings
        .username
        .as_deref()
        .is_some_and(|stored| Some(stored) != runtime_username.as_deref());
    // Track (and log) where the settings password came from — never
    // the password itself.
    let password_source = if settings.password.is_some() {
        "stored settings"
    } else if args.password.is_some() {
        "flag"
    } else if std::env::var_os("DESSPLAY_PASSWORD").is_some() {
        "env"
    } else {
        "unset (settings screen)"
    };
    tracing::info!(source = password_source, "settings password source");
    if settings.password.is_none() {
        settings.password = args
            .password
            .clone()
            .or_else(|| std::env::var("DESSPLAY_PASSWORD").ok());
    }

    // The UI runs on its own threads; this task bridges it to the
    // actors.
    // The UI is seeded with the persistable base, never the runtime
    // override: the settings modal shows it, and any save (including an
    // unrelated F2 subtitle cycle) carries it back, so a one-off
    // `--media-root` can never be written to the DB. The runtime override
    // drives the file actor instead (see `file_media_roots` below).
    let mut ui = Ui::with_setup(
        UserId::new(runtime_username.clone().unwrap_or_default()),
        settings.clone(),
        media_roots.persistable.clone(),
        needs_setup,
    );
    match setup_storage.nyaa_search_history() {
        Ok(history) => ui.set_nyaa_history(history),
        Err(e) => tracing::warn!("loading Nyaa search history: {e}"),
    }
    // What's-new gate (design.md, Changelog): entries newer than the
    // persisted `changelog_seen` marker open the changelog modal before
    // the UI thread starts. First run skips it — the user is in the
    // settings screen and the whole history is trivially "unseen" — and
    // records everything seen instead, so the second launch starts clean.
    // The marker key is read/written directly (never via the typed
    // `Settings` round-trip, which an unrelated save would clobber).
    {
        let stored = setup_storage
            .setting("changelog_seen")
            .map_err(|e| format!("loading changelog marker: {e}"))?;
        let marker = stored.as_deref().and_then(|raw| {
            raw.parse::<crate::changelog::SeenMarker>()
                .map_err(|e| tracing::warn!("stored changelog marker: {e}"))
                .ok()
        });
        let days = crate::changelog::entries();
        if needs_setup {
            if let Some(latest) = crate::changelog::latest_marker(days) {
                setup_storage
                    .set_setting("changelog_seen", Some(&latest.to_string()))
                    .map_err(|e| format!("saving changelog marker: {e}"))?;
            }
        } else {
            let unseen = crate::changelog::unseen(days, marker);
            if let Some(latest) = crate::changelog::latest_marker(days)
                && !unseen.is_empty()
            {
                tracing::info!(
                    days = unseen.len(),
                    "unseen changelog entries; showing What's new"
                );
                ui.show_changelog(unseen, latest);
            }
        }
    }
    ui.layout_settings =
        crate::ui::layout::LayoutSettings::load(&setup_storage).unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot restore layout sizes");
            Default::default()
        });
    ui.houseguest_ledger = match crate::ui::houseguest::load_ledger(&setup_storage) {
        Ok(Some(ledger)) => Some(Ok(ledger)),
        Ok(None) => None,
        Err(error) => {
            // Left as it is: she starts afresh, and saves nothing over it.
            tracing::warn!(%error, "cannot restore the houseguest; not saving over it");
            Some(Err(()))
        }
    };
    ui.factory_state = match setup_storage.setting(crate::ui::factory_view::FACTORY_STATE_KEY) {
        Ok(Some(encoded)) => Some(Ok(encoded)),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(%error, "cannot read houseguest v2 state; not saving over it");
            Some(Err(()))
        }
    };
    ui.set_layout_options(args.layout_options.clone());
    let (input_tx, input_rx) = crate::ui::delivery::channel();
    let (action_tx, mut action_rx) = mpsc::channel::<UserAction>(64);
    // The input thread starts only once the UI thread says the terminal
    // is ready: terminal setup round-trips stdio (the image-protocol
    // query), and an already-running `event::read` would eat the reply.
    let ui_thread = {
        let input_tx = input_tx.clone();
        std::thread::spawn(move || {
            run_ui_thread(ui, input_rx, action_tx, move || {
                std::thread::spawn(move || run_input_thread(input_tx));
            })
        })
    };

    // First run: wait for the settings save before connecting (the Ui
    // updates its own identity from the saved username).
    if needs_setup {
        loop {
            match action_rx.recv().await {
                Some(UserAction::SaveLayoutSettings(saved)) => {
                    if let Err(error) = saved.save(&setup_storage) {
                        tracing::error!(%error, "saving layout sizes");
                    }
                }
                Some(UserAction::SaveHouseguest(ledger)) => {
                    if let Err(error) = crate::ui::houseguest::save_ledger(&ledger, &setup_storage)
                    {
                        tracing::error!(%error, "saving the houseguest");
                    }
                }
                Some(UserAction::SaveFactory(blob)) => {
                    if let Err(error) = setup_storage
                        .set_setting(crate::ui::factory_view::FACTORY_STATE_KEY, Some(&blob))
                    {
                        tracing::error!(%error, "saving houseguest v2 state");
                    }
                }
                Some(UserAction::ResetFactory) => {
                    if let Err(error) =
                        setup_storage.set_setting(crate::ui::factory_view::FACTORY_STATE_KEY, None)
                    {
                        tracing::error!(%error, "clearing houseguest v2 state");
                    }
                }
                Some(UserAction::SaveSettings(saved, roots)) => {
                    if let Err(error) = crate::update_track::LauncherTrack::save_change(
                        settings.launcher_track.as_ref(),
                        saved.launcher_track.as_ref(),
                    ) {
                        tracing::error!(%error);
                        let _ = input_tx.send(UiInput::System {
                            timestamp: (system_clock())(),
                            text: error,
                        });
                        continue;
                    }
                    setup_storage
                        .save_settings(&saved)
                        .map_err(|e| format!("saving settings: {e}"))?;
                    setup_storage
                        .set_media_roots(&roots)
                        .map_err(|e| format!("saving media roots: {e}"))?;
                    settings = *saved;
                    break;
                }
                Some(UserAction::Quit) | None => {
                    action_rx.close();
                    let _ = input_tx.send(UiInput::Shutdown);
                    save_ui_exit(ui_thread.join(), &setup_storage);
                    return Ok(());
                }
                Some(_) => continue,
            }
        }
    }
    // The session/auth identity, mirroring the UI's `self.me`: when the
    // user established it in the first-run modal (identity not locked to a
    // runtime override), follow the confirmed username; otherwise the
    // runtime override stands (and was never folded into the persisted
    // settings).
    let me = UserId::new(
        if needs_setup && !identity_locked {
            settings.username.clone()
        } else {
            runtime_username
        }
        .ok_or("settings saved without a username")?,
    );

    let setup = prepare(&args).await?;
    // The sibling sync database (opening it also completes the one-time
    // move of any legacy crdt_state row — we hold the instance lock).
    let sync_storage = crate::sync_storage::SyncStorage::open(&db_path)
        .map_err(|e| format!("opening sync db for {}: {e}", db_path.display()))?;
    let initial = load_state_tolerant(&sync_storage)?;
    let handle = spawn_client(
        Arc::clone(&setup.connector),
        Arc::clone(&setup.transfer_connector),
        ClientConfig {
            // Same identity the UI and session use (`me`), so our own
            // writes are keyed under the name our PeerList row carries.
            username: me.clone(),
            password: setup.password.clone(),
            role: Role::Interactive,
            session_nonce: rand::random(),
            clock: system_clock(),
            sync: SyncConfigExtras {
                initial,
                storage: Some(sync_storage),
                flush_interval: None,
            },
        },
    );

    // The player side: policy in `session`, mpv behind it. The player
    // process itself only spawns when something first loads; the file
    // actor (its own storage handle — WAL handles concurrency) runs
    // from the start.
    //
    // The roots now in the database after any first-run save: the persistable
    // base (stored roots, or what the user confirmed during setup). It also
    // seeds the running session's roots-change detection below.
    let persisted_roots = setup_storage
        .media_roots()
        .map_err(|e| format!("loading media roots: {e}"))?;
    // The roots the file actor scans/serves: the runtime `--media-root`
    // override, or — on a first run with no shadowing override — the roots
    // the user just confirmed (mirroring `me` following the confirmed
    // username at first run; `roots_locked` keeps the override otherwise).
    let file_media_roots = if needs_setup && !roots_locked {
        persisted_roots.clone()
    } else {
        media_roots.runtime.clone()
    };
    let file_storage =
        Storage::open(&db_path).map_err(|e| format!("opening {}: {e}", db_path.display()))?;
    let player_factory = match &args.attach_mpv {
        Some(socket) => crate::player::mpv::MpvFactory::attach(socket.clone()),
        None => crate::player::mpv::MpvFactory::new("mpv"),
    };
    // Behind a default-off setting: the engine opens ports and joins the
    // DHT, so it never starts unless the user opted in. Like the player
    // choice and upload limit, the setting applies at startup.
    let (torrent, nyaa) = if settings.torrent_enabled {
        torrent_wiring(&cache_dir, settings.upload_limit).await
    } else {
        (None, None)
    };
    // Retained beside the file actor's handle for the 1Hz health
    // sample's speed read (a sync, lock-only call).
    let torrent_engine = torrent.clone();
    let shell = crate::session::SessionShell::new(
        me.clone(),
        player_factory,
        system_clock(),
        crate::actors::file::FileConfig {
            storage: file_storage,
            media_roots: file_media_roots,
            retention: settings.cache_retention,
            archive: archive_policy(&settings),
            cache_dir: cache_dir.clone(),
            clock: system_clock(),
            download: download_config(&args),
            upload_limit: settings.upload_limit,
            // Interactive clients re-scan the library about once a minute.
            scan_interval: Some(std::time::Duration::from_secs(60)),
            scan_transfer_quiet: crate::actors::file::SCAN_TRANSFER_QUIET_DEFAULT,
            scan_settle: crate::actors::file::SCAN_SETTLE_DEFAULT,
            watch_media_roots: true,
            torrent,
            nyaa,
        },
        settings.auto_download,
        handle.sync.clone(),
        handle.network.clone(),
    );

    // IRC bridge (interactive-only): mirror our own chat to IRC and
    // surface external IRC users locally. Spawned here, never in
    // spawn_client, so seeders (headless, no chat) are unaffected.
    let (irc_tx, irc_rx) = mpsc::channel::<crate::actors::irc::IrcCommand>(64);
    let (irc_ev_tx, irc_events) = mpsc::channel::<crate::actors::irc::IrcEvent>(64);
    tokio::spawn(crate::actors::irc::run(
        crate::actors::irc::IrcConfig::from_settings(&settings, &me),
        irc_rx,
        irc_ev_tx,
    ));

    let connector = Arc::clone(&setup.connector);
    let commentary = crate::commentary::CommentaryEngine::from_settings(&settings);
    let mut session = SessionLoop {
        handle,
        shell,
        actions: action_rx,
        ui: input_tx.clone(),
        storage: setup_storage,
        db_path,
        cache_dir,
        image_fetch_permits: Arc::new(tokio::sync::Semaphore::new(2)),
        me,
        settings,
        media_roots: persisted_roots,
        observed_fingerprint: Box::new(move || connector.observed_fingerprint()),
        pin_pending: setup.first_use,
        server_addr: setup.server_addr_str.clone(),
        start,
        irc_tx,
        irc_events,
        irc_alive: true,
        link: crate::ui::props::LinkStatus::default(),
        transfer_link_down: false,
        torrent_engine,
        health: None,
        health_level: crate::ui::props::HealthHysteresis::default(),
        suggestion: None,
        advisor: crate::advisor::Advisor::with_rules(),
        commentary,
        tv_screenshots: crate::screenshot::Slot::create("dessplay-tv-")
            .inspect_err(|e| tracing::warn!("no private screenshot dir for the TV ({e})"))
            .ok(),
        clipboard: None,
    };
    let end = session.run().await;

    // Teardown: release the terminal immediately (the user asked to
    // leave), then Goodbye + flush with a bounded wait — a wedged actor
    // must never hold the process hostage.
    // Release a UI blocked on sending actions before joining its thread.
    session.actions.close();
    let _ = input_tx.send(UiInput::Shutdown);
    // Before every return below, the rejection's and Resync's
    // `exec_self` included (her record and the pane sizes live in the
    // settings DB, which a resync keeps).
    let ui_exit = save_ui_exit(ui_thread.join(), &session.storage);
    if let Some(exit) = ui_exit {
        if let Some(manifest) = exit.factory_manifest {
            let _ = session.handle.sync.try_send(SyncCommand::Mutate(Box::new(
                crate::actors::sync::Mutation::SetFactoryDepot { manifest },
            )));
        }
        if let Some(chunk) = exit.factory_trace {
            let _ = session
                .handle
                .network
                .try_send(NetworkCommand::SendReliable(Box::new(
                    dessplay_core::net::ServerControl::FactoryTraceBatch {
                        session_id: chunk.session_id,
                        seq: chunk.seq,
                        first_wall_ms: chunk.first_wall_ms,
                        last_wall_ms: chunk.last_wall_ms,
                        payload: chunk.payload,
                    },
                )));
        }
    }
    if let SessionEnd::Rejected(message) = &end {
        return Err(message.clone());
    }
    let hashes_in_flight = session.shell.hashes_in_flight();
    if hashes_in_flight > 0 {
        tracing::warn!(
            hashes_in_flight,
            "quitting with playlist-add hashes still running; those adds are dropped"
        );
    }
    session.shell.shutdown().await;
    let _ = session.handle.network.send(NetworkCommand::Shutdown).await;
    let _ = session.handle.sync.send(SyncCommand::Shutdown).await;
    let _ = session
        .irc_tx
        .send(crate::actors::irc::IrcCommand::Shutdown)
        .await;
    let done = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        session.handle.network.closed().await;
        session.handle.sync.closed().await;
        session.irc_tx.closed().await;
    })
    .await;
    if done.is_err() {
        tracing::error!("actors did not shut down within 5s; exiting anyway");
    }
    if end == SessionEnd::Resync {
        // Clear only after the sync actor has verifiably exited: its
        // shutdown flush must not resurrect the state we are about to
        // discard.
        if done.is_err() {
            return Err(
                "cannot clear synced state: the sync actor did not shut down; \
                 run `dessplay --reset-sync` instead"
                    .into(),
            );
        }
        let sync_path = clear_sync_db(&session.db_path)?;
        tracing::info!(path = %sync_path.display(), "synced state cleared; restarting");
        // The instance lock's fd (like every fd Rust opens) is CLOEXEC,
        // so the exec releases it atomically and the fresh process
        // re-acquires it.
        return exec_self();
    }
    Ok(())
}

/// Save what the UI thread handed back when it ended
/// (`run_ui_thread`'s [`UiExit`](crate::ui::shell::UiExit)): the exit
/// save that catches what the UI loop's periodic handouts missed (the
/// houseguest's ledger, the pane sizes). Called after both joins of the
/// UI thread; that placement is checked by review, not by a test.
///
/// Unsaved, by design: a panicked UI thread, and every exit that never
/// joins the UI thread — SIGHUP, and each `?` return in
/// `run_interactive` between the UI thread's spawn and the session's
/// end (the setup loop's settings and media-roots saves, the username
/// check, `prepare`, opening and loading the sync database, loading the
/// media roots, opening the file storage).
fn save_ui_exit(
    joined: std::thread::Result<crate::ui::shell::UiExit>,
    storage: &Storage,
) -> Option<crate::ui::shell::UiExit> {
    let exit = match joined {
        Ok(exit) => exit,
        Err(_) => {
            tracing::warn!("the UI thread panicked; its last unsaved changes are lost");
            return None;
        }
    };
    if let Some(ledger) = &exit.houseguest {
        match crate::ui::houseguest::save_ledger(ledger, storage) {
            Ok(()) => tracing::debug!("houseguest saved at exit"),
            Err(error) => tracing::error!(%error, "saving the houseguest at exit"),
        }
    }
    if let Some(blob) = &exit.factory {
        match storage.set_setting(crate::ui::factory_view::FACTORY_STATE_KEY, Some(blob)) {
            Ok(()) => tracing::debug!("houseguest v2 saved at exit"),
            Err(error) => tracing::error!(%error, "saving houseguest v2 at exit"),
        }
    }
    if let Some(layout) = &exit.layout {
        match layout.save(storage) {
            Ok(()) => tracing::debug!("layout sizes saved at exit"),
            Err(error) => tracing::error!(%error, "saving layout sizes at exit"),
        }
    }
    Some(exit)
}

/// Replace this process with a fresh copy of itself, same arguments.
/// The `/resync` restart: the fresh process mints a fresh session
/// `ActorId` and starts from the cleared sync database, so no in-place
/// reset state (kept actor, offline buffer, advisor latches) can
/// survive by construction.
fn exec_self() -> Result<(), String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot find our own executable: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(&exe)
            .args(std::env::args_os().skip(1))
            .exec();
        Err(format!("re-exec after /resync failed: {err}"))
    }
    #[cfg(not(unix))]
    {
        println!(
            "synced state cleared; please restart dessplay ({})",
            exe.display()
        );
        Ok(())
    }
}

/// Clear the synced-state database beside `db_path` (the `--reset-sync`
/// routine, also run by the `/resync` restart). Uses `open` (not
/// `open_at`) deliberately: a legacy pre-split `crdt_state` row in the
/// main database is moved into the sync database first, so the reset
/// clears it too instead of leaving it to resurface. The caller must
/// hold the instance lock (or be the locked instance itself).
fn clear_sync_db(db_path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let sync = crate::sync_storage::SyncStorage::open(db_path)
        .map_err(|e| format!("opening sync db for {}: {e}", db_path.display()))?;
    sync.clear()
        .map_err(|e| format!("clearing synced state: {e}"))?;
    Ok(crate::sync_storage::SyncStorage::derive_path(db_path))
}

/// A path's filename for display (full path as fallback).
fn display_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Why the bridge loop ended.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SessionEnd {
    /// The user quit (or a UI/event channel closed underneath us).
    Quit,
    /// The server refused us admission (bad password, protocol version
    /// mismatch) — terminal; the message is shown to the user.
    Rejected(String),
    /// `/resync` (or the Settings "Reset synced state" row): after the
    /// normal teardown, clear the sync database and re-exec the process
    /// — the one reset path shared with `--reset-sync`.
    Resync,
}

/// Whether the IRC bridge actually needs to reconnect after a settings
/// save. Compares the derived [`crate::actors::irc::IrcConfig`], not the
/// raw `Settings`, so an unrelated save (e.g. an F2 subtitle-mode cycle,
/// which clones the whole `Settings` but only changes `subtitle_mode`)
/// never forces a needless reconnect — mirrors the `roots !=
/// self.media_roots` guard used for media roots in the `SaveSettings`
/// handler below.
fn irc_config_changed(
    old: &crate::config::Settings,
    new: &crate::config::Settings,
    me: &UserId,
) -> bool {
    crate::actors::irc::IrcConfig::from_settings(old, me)
        != crate::actors::irc::IrcConfig::from_settings(new, me)
}

/// Build the local system line reporting a `/summon`'s outcome
/// (design.md #4): who was pinged (by the channel nick actually
/// addressed) and, when any absent user had no plausible nick, who was
/// skipped. Covers both "we found nicks but some didn't match" and "we
/// aren't connected to IRC right now" (which the IRC actor reports as
/// everyone unmatched) with the same wording.
fn summon_report(pinged: &[(UserId, String)], unmatched: &[UserId]) -> String {
    if pinged.is_empty() {
        let names: Vec<&str> = unmatched.iter().map(|u| u.0.as_str()).collect();
        return format!("/summon: no IRC nick found for {}", names.join(", "));
    }
    let nicks: Vec<&str> = pinged.iter().map(|(_, nick)| nick.as_str()).collect();
    let mut text = format!("Summoned {} on IRC.", nicks.join(", "));
    if !unmatched.is_empty() {
        let names: Vec<&str> = unmatched.iter().map(|u| u.0.as_str()).collect();
        text.push_str(&format!(" No IRC nick found for {}.", names.join(", ")));
    }
    text
}

/// Mask `||spoiler||` runs in an outbound IRC chat line (CTCP-aware:
/// a `/me` action is masked inside its `\x01ACTION …\x01` framing). The
/// scramble seed is a per-process message sequence number — deliberately
/// **not** derived from the message text: the channel is public and
/// logged, and a mask that is a function of the plaintext is a
/// guess-confirmation oracle (a lurker recomputes the mask for a guessed
/// spoiler and compares it with what was published). The letters
/// therefore differ from the TUI/OSD rendering of the same message,
/// which nobody cross-checks; the message is masked once at the tap, so
/// the scramble stays stable across IRC line-splitting.
fn mask_irc_chat(text: &str, sender: &UserId) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static MASK_SEQ: AtomicU64 = AtomicU64::new(0);
    if !text.contains("||") {
        return text.to_string();
    }
    mask_irc_chat_seeded(text, sender, MASK_SEQ.fetch_add(1, Ordering::Relaxed))
}

/// Seed-explicit core of [`mask_irc_chat`]: `seed_base` is the only seed
/// input, so the plaintext structurally cannot reach the seed
/// derivation.
fn mask_irc_chat_seeded(text: &str, sender: &UserId, seed_base: u64) -> String {
    let sender = sender.to_string();
    match dessplay_core::types::decode_action(text) {
        Some(phrase) => dessplay_core::types::encode_action(&dessplay_core::spoiler::mask_message(
            phrase, seed_base, &sender,
        )),
        None => dessplay_core::spoiler::mask_message(text, seed_base, &sender),
    }
}

/// Write `text` to the system clipboard. On Linux/X11 both selections
/// are written: PRIMARY for middle-click / Shift-Insert paste (the
/// terminal-user reflex) and CLIPBOARD for Ctrl-V. Other platforms
/// have a single clipboard and only the `set_text` call applies.
///
/// Ordering rule: CLIPBOARD is the contract — its `set_text` is the
/// only write whose failure this function reports. PRIMARY is a
/// convenience and is strictly best-effort: were its error propagated
/// first, a backend without a primary selection (e.g. arboard's
/// Wayland backend on a compositor lacking zwp_primary_selection_v1)
/// would abort before the CLIPBOARD write and every copy would fail
/// (2026-08-20 review).
fn set_clipboard_text(
    clipboard: &mut arboard::Clipboard,
    text: String,
) -> Result<(), arboard::Error> {
    #[cfg(target_os = "linux")]
    {
        use arboard::{LinuxClipboardKind, SetExtLinux};
        let _ = clipboard
            .set()
            .clipboard(LinuxClipboardKind::Primary)
            .text(text.as_str())
            .inspect_err(|error| tracing::debug!(%error, "PRIMARY selection write failed"));
    }
    clipboard.set_text(text)
}

/// The interactive bridge loop: actors on one side, UI channels on the
/// other. Extracted from [`run_interactive`] so it is testable without
/// a terminal — supervision bugs ("Ctrl-C doesn't quit") live here, and
/// they must be reproducible in tests.
///
/// **Liveness rule: nothing in this loop may block or run long.** Every
/// await in an arm body must complete promptly (channel sends to live
/// actors, oneshot view queries). Long work — hashing, file matching —
/// is started in the background through [`SessionShell`] and comes back
/// through its completion channels as new select arms. A user's `Quit`
/// must be processed even while gigabytes are being hashed.
pub struct SessionLoop<F: crate::player::PlayerFactory> {
    /// The running client actors.
    pub handle: crate::client::ClientHandle,
    /// The player-side policy shell.
    pub shell: crate::session::SessionShell<F>,
    /// Actions from the UI (or a test).
    pub actions: mpsc::Receiver<crate::ui::msg::UserAction>,
    /// Inputs to the UI thread; the mailbox owns delivery/coalescing policy.
    pub ui: crate::ui::delivery::UiSender,
    /// Settings/history/TOFU storage.
    pub storage: Storage,
    /// Database path (settings saves reopen for `&mut` access).
    pub db_path: std::path::PathBuf,
    /// Download-cache root; inline chat images cache under
    /// `<cache_dir>/images/` (design.md, Inline chat images).
    pub cache_dir: std::path::PathBuf,
    /// Caps concurrent chat-image fetches: each holds a blocking-pool
    /// thread for up to 30s, and a hostile burst of URLs must not
    /// exhaust the pool.
    pub image_fetch_permits: Arc<tokio::sync::Semaphore>,
    /// Our user.
    pub me: UserId,
    /// Current settings (updated by in-session saves).
    pub settings: crate::config::Settings,
    /// The persistable media-root base currently in the DB / shown by the
    /// UI. A settings save only pushes roots into the running file actor when
    /// the saved roots differ from this — so an unrelated save (e.g. an F2
    /// subtitle cycle) does not clobber an active `--media-root` override.
    pub media_roots: Vec<PathBuf>,
    /// Observed TLS fingerprint for first-use pinning (`None` until a
    /// connection exists, and always `None` on non-QUIC transports).
    pub observed_fingerprint: Box<dyn Fn() -> Option<Vec<u8>> + Send>,
    /// Whether a TOFU pin still needs to be stored.
    pub pin_pending: bool,
    /// Server address string, the TOFU pin key.
    pub server_addr: String,
    /// Process start, for startup timing logs.
    pub start: std::time::Instant,
    /// Commands to the IRC bridge actor (forward our chat, reconfigure on
    /// settings change, shutdown).
    pub irc_tx: mpsc::Sender<crate::actors::irc::IrcCommand>,
    /// Events from the IRC bridge actor (incoming external messages,
    /// connect/disconnect notices).
    pub irc_events: mpsc::Receiver<crate::actors::irc::IrcEvent>,
    /// Whether the IRC event channel is still open (guards its select arm
    /// so a closed channel can't busy-loop).
    pub irc_alive: bool,
    /// Server-link state for the status bar, tracked from the network
    /// actor's Connecting/Connected/Disconnected events.
    pub link: crate::ui::props::LinkStatus,
    /// The transfer link (control port + 1) has failed several
    /// consecutive dials — set on `TransferLinkDown`, cleared on
    /// `TransferLinkUp`. Feeds the advisor's "is the transfer port
    /// open?" rule; nothing else about the connection surfaces it.
    pub transfer_link_down: bool,
    /// The torrent engine, retained for the 1Hz health sample's speed
    /// read (`None` when torrents are disabled or failed to start).
    pub torrent_engine: Option<Arc<dyn crate::torrent::engine::TorrentEngine>>,
    /// Latest merged health sample (QUIC plane + torrent speeds);
    /// cleared whenever the connection goes away so stale numbers never
    /// render.
    pub health: Option<crate::ui::props::HealthSample>,
    /// Anti-flap filter for the displayed health level.
    pub health_level: crate::ui::props::HealthHysteresis,
    /// The advisor's current suggestion for the health row.
    pub suggestion: Option<crate::ui::props::SuggestionProps>,
    /// The advisor seam behind the suggestion slot (rule-based today;
    /// a future LLM commentary provider plugs in here).
    pub advisor: crate::advisor::Advisor,
    /// The houseguest's TV's own private screenshot slot (phase 5c D7):
    /// never commentary's, whose frames go to the API. `None` when its
    /// directory couldn't be made (her TV then shows its programmes).
    pub tv_screenshots: Option<crate::screenshot::Slot>,
    /// The AI commentary engine (design.md, AI Commentary): interval
    /// ticks, the persistent commentator, and the Anthropic calls whose
    /// results become marquee writes.
    pub commentary: crate::commentary::CommentaryEngine,
    /// System clipboard handle, created on first copy and held for the
    /// rest of the session. X11 clipboards are ownership-based: the
    /// contents live only as long as the owning `Clipboard` exists, so
    /// dropping this right after `set_text` loses the copy on desktops
    /// without a clipboard manager (e.g. stock XFCE). `None` until the
    /// first copy, and reset to `None` on a failed write so a dead
    /// connection doesn't wedge every later copy.
    pub clipboard: Option<arboard::Clipboard>,
}

impl<F: crate::player::PlayerFactory> SessionLoop<F> {
    // Local outbox -> durable replicated chat. A crash between publication
    // and acknowledgement retries the exact same message, which the sync
    // actor deduplicates. The ordinary sync reconnect/merge delivers it.
    async fn publish_roguelike_reports(&mut self) {
        let reports = match self.storage.pending_roguelike_reports(&self.me.0) {
            Ok(reports) => reports,
            Err(error) => {
                tracing::warn!(%error, "reading dungeon reports");
                return;
            }
        };
        for report in reports {
            let (reply, received) = tokio::sync::oneshot::channel();
            if self
                .handle
                .sync
                .send(SyncCommand::PublishLocalReport {
                    text: report.summary,
                    timestamp: dessplay_core::types::SharedTimestamp(report.timestamp as u64),
                    reply,
                })
                .await
                .is_err()
            {
                return;
            }
            if received.await != Ok(true) {
                return;
            }
            if let Err(error) = self.storage.ack_roguelike_report(report.id) {
                tracing::warn!(%error, "acknowledging dungeon report; will retry");
                return;
            }
            tracing::info!(expedition = report.id, "dungeon summary saved to chat");
        }
    }

    /// Run until quit or auth failure.
    pub async fn run(&mut self) -> SessionEnd {
        use crate::actors::sync::Mutation;
        use crate::ui::msg::UserAction;
        use crate::ui::shell::UiInput;
        use dessplay_core::types::ManualState;

        let mut last_view = std::sync::Arc::new(dessplay_core::StateView::default());
        let mut startup_state_written = false;
        let mut first_connected = true;
        let mut first_peer_list = true;
        let mut first_snapshot = true;
        // Guards the health-watch arm so a closed channel (network actor
        // gone) cannot busy-loop the select.
        let mut health_alive = true;
        // The expensive UI snapshot (a full `StateView` clone + two SQLite
        // queries + a full pane rebuild on the UI thread) used to fire on
        // *every* event -- including the 100ms player position tick and
        // every peer's position datagram, so its rate scaled with peer
        // count. Coalesce it: events mark the UI dirty, and a 100ms tick
        // flushes at most one snapshot. (Forced refreshes -- local
        // mutations and file effects -- still flush immediately below.)
        // The first tick of a `tokio` interval completes at once, so the
        // initial snapshot after the first event is not delayed.
        let mut ui_dirty = false;
        let mut ui_tick = tokio::time::interval(std::time::Duration::from_millis(100));
        ui_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut rogue_retry = tokio::time::interval(std::time::Duration::from_secs(30));
        rogue_retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if self.ui.is_closed() {
                return SessionEnd::Quit;
            }
            tokio::select! {
                _ = rogue_retry.tick() => self.publish_roguelike_reports().await,
                action = self.actions.recv() => {
                    match action {
                        Some(UserAction::Roguelike(command)) => {
                            let now = (system_clock())().saturating_add_signed(self.shell.clock_offset());
                            let result = crate::roguelike_store::handle(
                                &self.storage, &self.me.0, command, rand::random(), now as i64,
                            ).map(|run| Box::new(run.view())).map_err(|error| {
                                tracing::error!(%error, "saving dungeon expedition");
                                format!("Could not save: {error}. Your previous turn is safe; close and reopen to retry.")
                            });
                            let _ = self.ui.send(UiInput::Roguelike(result));
                            self.publish_roguelike_reports().await;
                        }
                        None | Some(UserAction::Quit) => return SessionEnd::Quit,
                        Some(UserAction::Mutate(mutation)) => {
                            // Tap our own chat for the IRC bridge. This arm
                            // only ever carries the local user's mutations
                            // (remote ops arrive as SyncCommand::Server), so
                            // this forwards exactly our own messages — not
                            // events, subtitles, or narrator lines. Spoiler
                            // runs are masked before they leave: IRC is
                            // public, logged, and someone's primary chat
                            // surface, with no reveal affordance. Lossy
                            // try_send: never await the bridge here (it may
                            // be mid-reconnect with a full channel).
                            if let Mutation::Chat { text } = &mutation {
                                let _ = self.irc_tx.try_send(
                                    crate::actors::irc::IrcCommand::SendChat(mask_irc_chat(
                                        text, &self.me,
                                    )),
                                );
                            }
                            let added_entry = match &mutation {
                                Mutation::AddSeriesAfter { id, .. } => {
                                    Some(dessplay_core::types::PlaylistEntryId::Series(*id))
                                }
                                _ => None,
                            };
                            let _ = self
                                .handle
                                .sync
                                .send(SyncCommand::Mutate(Box::new(mutation)))
                                .await;
                            // Reflect our own write immediately: pull a
                            // fresh snapshot (FIFO after the mutation, so
                            // it includes it) and push it to the UI and
                            // player layer. Without this a local mutation
                            // only became visible on the next network
                            // event -- and the sync actor's StateChanged
                            // signal is best-effort (dropped under load),
                            // so a Ctrl-R toggle could read its own stale
                            // state and never flip (2026-06-14).
                            self.refresh_ui(&mut last_view).await;
                            if let Some(entry_id) = added_entry {
                                let _ = self.ui.send(UiInput::PlaylistAdded(entry_id));
                            }
                            // The fresh snapshot is FIFO after the
                            // mutation, so it already reflects everything
                            // pending -- no redundant tick flush needed.
                            ui_dirty = false;
                        }
                        Some(UserAction::Browse(request)) => {
                            // Gather what the file browser needs but the UI
                            // thread can't read: the library index (recursive
                            // search, greying, cursor placement), personal
                            // watch history, and the mapping browser's
                            // per-series start directory. Cheap lean queries,
                            // paid only on a browser-open keypress — always
                            // fresh, no cached copy to invalidate.
                            let files = self.storage.library_paths().unwrap_or_default();
                            let watched = self.storage.watched_hashes().unwrap_or_default();
                            let start = match &request {
                                crate::ui::msg::BrowseRequest::Map {
                                    series: Some(key), ..
                                } => self.storage.series_map_dir(key).ok().flatten(),
                                _ => None,
                            };
                            tracing::debug!(
                                files = files.len(),
                                watched = watched.len(),
                                start = start.as_ref().map(|p| p.display().to_string()),
                                "browse: answering with the library index"
                            );
                            let _ = self.ui.send(UiInput::Browse {
                                request,
                                files,
                                watched,
                                start,
                            });
                        }
                        Some(UserAction::HashAndAdd { paths, after }) => {
                            // Hashing is seconds per gigabyte: background
                            // work in the file actor, completed in the
                            // `file_outputs` arm below. Inline hashing
                            // here once starved this loop — frozen UI,
                            // unprocessable Quit (2026-06-12).
                            tracing::debug!(
                                count = paths.len(),
                                "session loop: HashAndAdd received"
                            );
                            self.shell.hash_and_add(paths, after).await;
                        }
                        Some(UserAction::SearchNyaa { request_id, query }) => {
                            if let Err(e) = self.storage.remember_nyaa_search(&query) {
                                tracing::warn!("saving Nyaa search history: {e}");
                            }
                            self.shell.search_nyaa(request_id, query).await;
                        }
                        Some(UserAction::FetchChatImage { url }) => {
                            // Blocking ureq + decode on the blocking pool
                            // (the nyaa pattern), gated by the semaphore so
                            // a burst of posted URLs can't monopolize it.
                            // The UI bounds all outstanding requests. Deliver
                            // every answer so an occupied loading slot is always
                            // released, even after scrolling away or disabling images.
                            let permits = Arc::clone(&self.image_fetch_permits);
                            let cache_dir = self.cache_dir.clone();
                            let ui = self.ui.clone();
                            tokio::spawn(async move {
                                let Ok(_permit) = permits.acquire_owned().await else {
                                    return;
                                };
                                let _ = tokio::task::spawn_blocking(move || {
                                    let result = crate::chat_images::fetch(&url, &cache_dir);
                                    // Delivery shares the reliable UI mailbox; the
                                    // worker never waits for the renderer to catch up.
                                    let _ = ui.send(UiInput::ChatImage {
                                        url,
                                        result: result.map(Box::new),
                                    });
                                }).await;
                            });
                        }
                        Some(UserAction::TvPicture { ask }) => {
                            self.tv_picture(ask, &last_view).await;
                        }
                        Some(UserAction::StartNyaaImport { id, result, after }) => {
                            self.shell.start_nyaa_import(id, result, after).await;
                        }
                        Some(UserAction::CancelNyaaImport { id }) => {
                            self.shell.cancel_nyaa_import(id).await;
                        }
                        Some(UserAction::AddByHash { hash, after }) => {
                            if let Some(text) =
                                self.shell.add_by_hash(hash, after, &last_view).await
                            {
                                let _ = self.ui.send(UiInput::System {
                                    timestamp: (system_clock())(),
                                    text,
                                });
                            } else {
                                self.refresh_ui(&mut last_view).await;
                                let _ = self.ui.send(UiInput::PlaylistAdded(
                                    dessplay_core::types::PlaylistEntryId::File(hash),
                                ));
                                ui_dirty = false;
                            }
                        }
                        Some(UserAction::AniDbSearch { query }) => {
                            let _ = self
                                .handle
                                .network
                                .send(crate::actors::network::NetworkCommand::SendReliable(
                                    Box::new(dessplay_core::net::ServerControl::AniDbSearch {
                                        query,
                                    }),
                                ))
                                .await;
                        }
                        Some(UserAction::MarkWatched { file, watched }) => {
                            // Server-authoritative, like EofReached: sent
                            // straight to the wire rather than through a
                            // CRDT Mutation (design.md #10).
                            let _ = self
                                .handle
                                .network
                                .send(crate::actors::network::NetworkCommand::SendReliable(
                                    Box::new(dessplay_core::net::ServerControl::MarkWatched {
                                        file,
                                        watched,
                                    }),
                                ))
                                .await;
                        }
                        Some(UserAction::MapFile { file, path, series }) => {
                            self.shell.set_manual_mapping(file, path, series).await;
                        }
                        Some(UserAction::LocalCopyOfferDismissed { file }) => {
                            // The offer modal closed without a mapping:
                            // replay the deferred missing-file decision
                            // (a known series stays Missing; an unknown
                            // one auto-marks NotWatching).
                            let peers = self.handle.peers.borrow().clone();
                            let lines =
                                self.shell.on_copy_offer_closed(file, &last_view, &peers).await;
                            forward_ui_lines(&self.ui, lines);
                        }
                        Some(UserAction::Archive {
                            file,
                            series_name,
                            filename,
                        }) => {
                            self.shell.archive(file, series_name, filename).await;
                        }
                        Some(UserAction::ChangelogSeen { marker }) => {
                            // The changelog modal closed: persist how far
                            // the user has read. Written directly — the
                            // key is deliberately not a `Settings` field,
                            // so a whole-struct settings save can never
                            // clobber it (design.md, Changelog).
                            if let Err(e) = self
                                .storage
                                .set_setting("changelog_seen", Some(&marker.to_string()))
                            {
                                tracing::error!("saving changelog marker: {e}");
                            }
                        }
                        Some(UserAction::ResetSyncedState) => {
                            // `/resync` or the Settings action row:
                            // clear-and-re-exec. The session tears down
                            // through the normal quit path, the sync
                            // database is cleared *after* the sync actor
                            // has flushed and exited, and the process
                            // exec's itself — one reset path shared with
                            // `--reset-sync`, and a fresh process by
                            // construction (fresh session ActorId, no
                            // surviving offline buffer or latches; an
                            // in-place reset had both hazards,
                            // 2026-08-21 review). Adoption happens on
                            // the restart's connect handshake.
                            tracing::info!("user requested /resync; restarting to clear synced state");
                            return SessionEnd::Resync;
                        }
                        Some(UserAction::Notice(text)) => {
                            // Command feedback — stamp with the shared clock
                            // (the UI has none) and post a local chat line.
                            let _ = self.ui.send(UiInput::System {
                                timestamp: (system_clock())(),
                                text,
                            });
                        }
                        Some(UserAction::Summon(absent)) => {
                            // Lossy, like the chat tap below: never block the
                            // main loop on the IRC actor's readiness. The
                            // outcome (including "not connected yet") comes
                            // back through the irc_events arm.
                            let _ = self
                                .irc_tx
                                .try_send(crate::actors::irc::IrcCommand::Summon(absent));
                        }
                        Some(UserAction::CopyToClipboard(text)) => {
                            // Chat drag-selection copy. Local machine only
                            // (arboard); over SSH this quietly degrades —
                            // acceptable, nobody plays media remotely. The
                            // handle is lazily created and then held in
                            // `self.clipboard` for the session: on X11 the
                            // contents die with their owner, so a per-copy
                            // handle only works where a clipboard manager
                            // happens to claim them in time.
                            let result = match &mut self.clipboard {
                                Some(clipboard) => Ok(clipboard),
                                none => arboard::Clipboard::new()
                                    .map(|clipboard| none.insert(clipboard)),
                            }
                            .and_then(|clipboard| set_clipboard_text(clipboard, text));
                            match result {
                                Ok(()) => {
                                    tracing::info!("chat selection copied to clipboard");
                                }
                                Err(e) => {
                                    // Discard the handle: if the write failed
                                    // its connection may be dead, and a fresh
                                    // one next time can recover.
                                    self.clipboard = None;
                                    tracing::warn!("clipboard copy failed: {e}");
                                }
                            }
                        }
                        Some(UserAction::SaveLayoutSettings(saved)) => {
                            if let Err(error) = saved.save(&self.storage) {
                                tracing::error!(%error, "saving layout sizes");
                            }
                        }
                        Some(UserAction::SaveHouseguest(ledger)) => {
                            if let Err(error) =
                                crate::ui::houseguest::save_ledger(&ledger, &self.storage)
                            {
                                tracing::error!(%error, "saving the houseguest");
                            }
                        }
                        Some(UserAction::SaveFactory(blob)) => {
                            if let Err(error) = self.storage.set_setting(
                                crate::ui::factory_view::FACTORY_STATE_KEY,
                                Some(&blob),
                            ) {
                                tracing::error!(%error, "saving houseguest v2 state");
                            }
                        }
                        Some(UserAction::ResetFactory) => {
                            if let Err(error) = self
                                .storage
                                .set_setting(crate::ui::factory_view::FACTORY_STATE_KEY, None)
                            {
                                tracing::error!(%error, "clearing houseguest v2 state");
                            }
                            let _ = self
                                .handle
                                .sync
                                .send(SyncCommand::Mutate(Box::new(
                                    crate::actors::sync::Mutation::SetFactoryDepot {
                                        manifest: dessplay_core::FactoryDepotManifest::default(),
                                    },
                                )))
                                .await;
                        }
                        Some(UserAction::SyncFactoryDepot(manifest)) => {
                            // Deliberately do NOT call `self.refresh_ui().await` here:
                            // `SyncActor::changed()` coalesces into `ui_dirty`, avoiding
                            // redundant 12.5 MiB `GetView` refreshes.
                            let _ = self
                                .handle
                                .sync
                                .send(SyncCommand::Mutate(Box::new(
                                    crate::actors::sync::Mutation::SetFactoryDepot { manifest },
                                )))
                                .await;
                        }
                        Some(UserAction::SendFactoryTrace(chunk)) => {
                            // Non-CRDT, best-effort diagnostic upload on the reliable
                            // control stream; silently dropped when disconnected/full.
                            let _ = self.handle.network.try_send(NetworkCommand::SendReliable(
                                Box::new(dessplay_core::net::ServerControl::FactoryTraceBatch {
                                    session_id: chunk.session_id,
                                    seq: chunk.seq,
                                    first_wall_ms: chunk.first_wall_ms,
                                    last_wall_ms: chunk.last_wall_ms,
                                    payload: chunk.payload,
                                }),
                            ));
                        }
                        Some(UserAction::SaveSettings(saved, roots)) => {
                            if let Err(error) = crate::update_track::LauncherTrack::save_change(
                                self.settings.launcher_track.as_ref(), saved.launcher_track.as_ref(),
                            ) {
                                tracing::error!(%error);
                                let _ = self.ui.send(UiInput::System {
                                    timestamp: (system_clock())(), text: error,
                                });
                                continue;
                            }
                            if let Err(e) = self.storage.save_settings(&saved) {
                                tracing::error!("saving settings: {e}");
                            }
                            // Persist the roots the user confirmed: the
                            // persistable base, or edits made in the settings
                            // modal. The UI is seeded with the persistable
                            // base (run.rs), never the `--media-root`
                            // override, so a save can never write a one-off
                            // override back to the DB (design.md: flags
                            // "override ... but are never persisted").
                            // set_media_roots needs &mut; reopen briefly.
                            match Storage::open(&self.db_path) {
                                Ok(mut storage) => {
                                    if let Err(e) = storage.set_media_roots(&roots) {
                                        tracing::error!("saving media roots: {e}");
                                    }
                                }
                                Err(e) => tracing::error!("opening storage: {e}"),
                            }
                            // Only push roots into the running file actor when
                            // they actually changed (a genuine settings-modal
                            // edit). An unrelated save (e.g. an F2 subtitle
                            // cycle) carries the unchanged persistable base,
                            // so an active `--media-root` runtime override
                            // stays in effect.
                            if roots != self.media_roots {
                                self.shell.set_media_roots(roots.clone()).await;
                                self.media_roots = roots;
                            }
                            self.shell.set_retention(saved.cache_retention).await;
                            self.shell.set_archive_policy(archive_policy(&saved)).await;
                            self.shell.set_auto_download(saved.auto_download);
                            // The BitTorrent toggle applies live in the
                            // disable direction (design.md: removes active
                            // torrents, falls back to peer transfer);
                            // enabling still needs a restart when the
                            // engine wasn't started at launch.
                            if saved.torrent_enabled != self.settings.torrent_enabled {
                                self.shell.set_torrent_enabled(saved.torrent_enabled).await;
                                if saved.torrent_enabled && self.torrent_engine.is_none() {
                                    let _ = self.ui.send(UiInput::System {
                                        timestamp: (system_clock())(),
                                        text: "BitTorrent engine not started — restart dessplay \
                                               to enable torrent downloads."
                                            .to_string(),
                                    });
                                }
                            }
                            // Only reconfigure the IRC actor when the
                            // IRC-relevant settings actually changed. An
                            // unrelated save (e.g. an F2 subtitle-mode
                            // cycle) carries the whole `Settings` struct
                            // unchanged apart from one field, and must not
                            // force a needless reconnect.
                            // Commentary settings apply live: swap the
                            // model / re-cadence the ticker. An in-flight
                            // call finishes and is discarded if disabled.
                            if saved.anthropic_token != self.settings.anthropic_token
                                || saved.commentary_interval
                                    != self.settings.commentary_interval
                            {
                                self.commentary.reconfigure(
                                    saved.anthropic_token.as_deref(),
                                    saved.commentary_interval,
                                );
                            }
                            // An explicit token edit also (re)provisions —
                            // or clears — the server's AI-curator
                            // credential: the settings screen is the
                            // interface for the server-side token too
                            // (design.md, The List).
                            if saved.anthropic_token != self.settings.anthropic_token {
                                let _ = self
                                    .handle
                                    .network
                                    .send(crate::actors::network::NetworkCommand::SendReliable(
                                        Box::new(
                                            dessplay_core::net::ServerControl::SetAnthropicToken {
                                                token: saved.anthropic_token.clone(),
                                            },
                                        ),
                                    ))
                                    .await;
                            }
                            if irc_config_changed(&self.settings, &saved, &self.me) {
                                let _ = self.irc_tx.try_send(
                                    crate::actors::irc::IrcCommand::Reconfigure(Box::new(
                                        crate::actors::irc::IrcConfig::from_settings(
                                            &saved, &self.me,
                                        ),
                                    )),
                                );
                            }
                            self.settings = *saved;
                        }
                    }
                }
                event = self.handle.events.recv() => {
                    let Some(event) = event else { return SessionEnd::Quit };
                    // Data streams are owned, not cloneable: intercept
                    // them before the by-reference match below.
                    let event = match event {
                        ClientEvent::Network(NetworkEvent::TransferStream {
                            peer,
                            file,
                            outbound,
                            stream,
                        }) => {
                            self.shell
                                .on_transfer_stream(peer, file, outbound, stream)
                                .await;
                            ui_dirty = true;
                            continue;
                        }
                        event => event,
                    };
                    match &event {
                        ClientEvent::Network(NetworkEvent::Rejected { message }) => {
                            return SessionEnd::Rejected(message.clone());
                        }
                        ClientEvent::Network(NetworkEvent::Connecting { attempt }) => {
                            self.link =
                                crate::ui::props::LinkStatus::Connecting { attempt: *attempt };
                        }
                        ClientEvent::Network(NetworkEvent::Disconnected { .. }) => {
                            self.link = crate::ui::props::LinkStatus::Down;
                            // The transfer plane dies with the control
                            // connection: fail any stream opens still
                            // awaiting an answer.
                            self.shell.on_transfer_link_reset().await;
                        }
                        ClientEvent::Network(NetworkEvent::TransferStreamFailed {
                            peer,
                            file,
                        }) => {
                            self.shell
                                .on_transfer_stream_failed(peer.clone(), *file)
                                .await;
                        }
                        ClientEvent::Network(NetworkEvent::TransferLinkDown {
                            consecutive_failures,
                        }) => {
                            tracing::warn!(
                                consecutive_failures,
                                "transfer link is down (is the transfer port open?)"
                            );
                            self.transfer_link_down = true;
                        }
                        ClientEvent::Network(NetworkEvent::TransferLinkUp) => {
                            self.transfer_link_down = false;
                        }
                        ClientEvent::Network(NetworkEvent::Connected { .. }) => {
                            self.link = crate::ui::props::LinkStatus::Connected;
                            if first_connected {
                                first_connected = false;
                                tracing::info!(
                                    since_start_ms = self.start.elapsed().as_millis() as u64,
                                    "first Connected event"
                                );
                            }
                            if self.pin_pending && let Some(fp) = (self.observed_fingerprint)() {
                                let now = (system_clock())() as i64;
                                if self
                                    .storage
                                    .store_tofu_fingerprint(&self.server_addr, &fp, now)
                                    .is_ok()
                                {
                                    self.pin_pending = false;
                                }
                            }
                            // Provision the server's AI-curator credential
                            // from our settings on every (re)connect — the
                            // server persists it, so this is refresh, not
                            // requirement. Set-only here: clearing happens
                            // through an explicit settings edit below,
                            // never implicitly by a tokenless client
                            // connecting.
                            if let Some(token) = self.settings.anthropic_token.clone() {
                                let _ = self
                                    .handle
                                    .network
                                    .send(crate::actors::network::NetworkCommand::SendReliable(
                                        Box::new(
                                            dessplay_core::net::ServerControl::SetAnthropicToken {
                                                token: Some(token),
                                            },
                                        ),
                                    ))
                                    .await;
                            }
                            // "Ready on startup": write our manual override
                            // once per session (clears a stale Paused too).
                            if !startup_state_written {
                                startup_state_written = true;
                                let state = if self.settings.ready_on_startup {
                                    None
                                } else {
                                    Some(ManualState::Paused)
                                };
                                let _ = self
                                    .handle
                                    .sync
                                    .send(SyncCommand::Mutate(Box::new(
                                        Mutation::SetManualOverride {
                                            user: self.me.clone(),
                                            state,
                                        },
                                    )))
                                    .await;
                            }
                        }
                        ClientEvent::Network(NetworkEvent::PeerList { .. }) if first_peer_list => {
                            first_peer_list = false;
                            tracing::info!(
                                since_start_ms = self.start.elapsed().as_millis() as u64,
                                "first PeerList"
                            );
                        }
                        ClientEvent::Network(NetworkEvent::ClockSync { offset_millis }) => {
                            self.shell.set_clock_offset(*offset_millis).await;
                        }
                        ClientEvent::Network(NetworkEvent::SearchResults { query, results }) => {
                            let _ = self.ui.send(UiInput::SearchResults {
                                query: query.clone(),
                                results: results.clone(),
                            });
                        }
                        ClientEvent::Network(NetworkEvent::Peer { from, message }) => {
                            self.shell.on_network_peer(from.clone(), message.clone()).await;
                        }
                        ClientEvent::Sync(crate::actors::sync::SyncEvent::Diverged) => {
                            self.advisor.on_diverged();
                        }
                        ClientEvent::Sync(
                            crate::actors::sync::SyncEvent::DivergencePersisted,
                        ) => {
                            // Three failed heals: one chat line (the
                            // event fires once per escalation), plus the
                            // sticky advisor row that carries the remedy
                            // until DivergenceHealed.
                            self.advisor.on_diverged_persistent();
                            let _ = self.ui.send(UiInput::System {
                                timestamp: (system_clock())(),
                                text: "sync: state diverged and is not healing — run /resync \
                                       (or dessplay --reset-sync)"
                                    .to_string(),
                            });
                        }
                        ClientEvent::Sync(crate::actors::sync::SyncEvent::DivergenceHealed) => {
                            self.advisor.on_divergence_healed();
                        }
                        ClientEvent::Sync(crate::actors::sync::SyncEvent::GraceRefused {
                            refusal,
                            grace,
                        }) => {
                            // A pause/seek/file change from any surface hit
                            // the outage grace lock. The snapshot refresh
                            // below re-asserts the player's state.
                            let _ = self.ui.send(UiInput::System {
                                timestamp: (system_clock())(),
                                text: self.shell.grace_refused_notice(*refusal, grace),
                            });
                        }
                        _ => {}
                    }
                    // Any event can change what the UI shows -- and what
                    // the player layer should be doing -- but the heavy
                    // snapshot is deferred to the coalescing tick below
                    // rather than rebuilt per event. The cheap, per-event
                    // side effects (clock offset, peer messages incl. the
                    // download data path, fingerprint pinning) ran in the
                    // match above and are not deferred.
                    ui_dirty = true;
                }
                update = self.advisor.suggestions.recv() => {
                    // The advisor holds its own sender, so None cannot
                    // occur while it lives; guard anyway.
                    if let Some(update) = update {
                        self.suggestion = update.0.map(|s| crate::ui::props::SuggestionProps {
                            text: s.text,
                            tone: match s.severity {
                                crate::advisor::Severity::Info => crate::ui::props::Tone::Muted,
                                crate::advisor::Severity::Warning => crate::ui::props::Tone::Paused,
                                crate::advisor::Severity::Critical =>
                                    crate::ui::props::Tone::Blocked,
                            },
                        });
                        ui_dirty = true;
                    }
                }
                _ = self.commentary.ticker.tick(), if self.commentary.armed() => {
                    // Commentary tick: gate, plan, and launch the blocking
                    // job (design.md, AI Commentary). The gates need the
                    // latest view; everything here is non-blocking except
                    // the job itself, which runs under spawn_blocking.
                    let peers = self.handle.peers.borrow().clone();
                    let ctx = self.advisor.context(
                        &last_view,
                        self.link,
                        self.health_level.current(),
                        self.health,
                        self.settings.torrent_enabled,
                        false,
                        self.transfer_link_down,
                    );
                    let holds_file =
                        dessplay_core::derive::held_now_playing(&last_view, &self.me).is_some();
                    let gates = crate::commentary::TickGates {
                        connected: self.link == crate::ui::props::LinkStatus::Connected,
                        playing: dessplay_core::derive::playback_active(&last_view, &peers),
                        holds_file,
                        series: ctx.series_name.clone(),
                    };
                    if let Some(plan) = self.commentary.plan_tick(&gates) {
                        // Only poll for a frame a player was actually asked
                        // to write. A leftover frame from a slow mpv must
                        // never masquerade as this tick's: the path is
                        // deleted before the command goes out, and the
                        // request instant rides along so a write predating
                        // it is rejected (commentary::poll_screenshot).
                        // Only of the real now-playing video, as the
                        // player shows it (`request_screenshot`): never
                        // the "you don't have this file" placeholder, nor
                        // the episode before (a refusal in the player
                        // just leaves the poll to miss).
                        let shot = match (self.commentary.screenshot_path(), last_view.now_playing) {
                            (Some(path), Some(file)) => {
                                let requested_at = std::time::SystemTime::now();
                                let _ = std::fs::remove_file(&path);
                                self.shell
                                    .request_screenshot(path.clone(), file, &last_view)
                                    .await
                                    .map(|_taken| (path, requested_at))
                            }
                            _ => None,
                        };
                        self.commentary.spawn_job(plan, &ctx, shot);
                    }
                }
                outcome = self.commentary.results.recv() => {
                    // The engine holds its own sender, so None cannot occur
                    // while it lives; guard anyway.
                    if let Some(outcome) = outcome
                        && let Some(text) = self.commentary.finish(outcome)
                    {
                        // The comment becomes a synced marquee write;
                        // everyone (this client included) scrolls it off
                        // the ordinary sync echo.
                        let mutation = Mutation::SetMarquee {
                            message: Some(dessplay_core::types::MarqueeMessage {
                                text,
                                set_by: Some(self.me.clone()),
                            }),
                        };
                        let _ = self
                            .handle
                            .sync
                            .send(SyncCommand::Mutate(Box::new(mutation)))
                            .await;
                        self.refresh_ui(&mut last_view).await;
                        ui_dirty = false;
                    }
                }
                changed = self.handle.health.changed(), if health_alive => {
                    if changed.is_err() {
                        health_alive = false;
                        continue;
                    }
                    // A fresh 1Hz health sample (or a disconnect clearing
                    // it) — merge in the torrent engine's speeds, classify,
                    // and let the coalescing tick repaint.
                    match *self.handle.health.borrow_and_update() {
                        Some(report) => {
                            let speeds = self
                                .torrent_engine
                                .as_ref()
                                .map(|engine| engine.speeds())
                                .unwrap_or_default();
                            let sample = crate::ui::props::HealthSample {
                                // Probe RTT once available; the QUIC path
                                // estimate covers the window before the
                                // first probe answer.
                                rtt_millis: report
                                    .rtt_millis
                                    .or(report.quic.map(|q| q.rtt_millis)),
                                unanswered_probes: report.unanswered_probes,
                                server_silence_millis: report.server_silence_millis,
                                up_bps: report.tx_bps + speeds.up_bps,
                                down_bps: report.rx_bps + speeds.down_bps,
                            };
                            let raw =
                                crate::ui::props::classify_health(self.link, Some(&sample));
                            self.health_level.observe(raw);
                            self.health = Some(sample);
                            let torrent_active = speeds.up_bps + speeds.down_bps > 0
                                || self
                                    .torrent_engine
                                    .as_ref()
                                    .is_some_and(|engine| !engine.active().is_empty());
                            self.advisor.on_health(
                                &last_view,
                                self.link,
                                self.health_level.current(),
                                self.health,
                                self.settings.torrent_enabled,
                                torrent_active,
                                self.transfer_link_down,
                            );
                        }
                        None => {
                            // Stale health must not outlive the connection
                            // that measured it — nor a stale suggestion:
                            // the row's "link: down" notice supersedes
                            // whatever the rules were saying ("sync
                            // stalled — server silent 80s" beside "link:
                            // down" reads as two problems). The advisor
                            // retires provider state too (its clear rides
                            // the ordinary suggestion channel), so a
                            // condition persisting across the reconnect
                            // re-emits on the first connected sample.
                            self.health = None;
                            self.health_level.reset();
                            self.suggestion = None;
                            self.advisor.on_disconnect();
                            // The transfer plane died with the connection;
                            // a stale flag would re-raise the port warning
                            // the moment we reconnect, before the network
                            // actor has even re-dialed the transfer link.
                            self.transfer_link_down = false;
                        }
                    }
                    ui_dirty = true;
                }
                _ = ui_tick.tick(), if ui_dirty => {
                    ui_dirty = false;
                    if let Some(snapshot) = self.snapshot().await {
                        if first_snapshot {
                            first_snapshot = false;
                            tracing::info!(
                                since_start_ms = self.start.elapsed().as_millis() as u64,
                                "first state snapshot pushed to the UI"
                            );
                        }
                        let adopted = *self.handle.state_adopted.borrow();
                        let lines = self
                            .shell
                            .on_state(&snapshot.view, &snapshot.peers, adopted)
                            .await;
                        self.forward_lines(lines, &snapshot.view).await;
                        last_view = snapshot.view.clone();
                        let _ = self.ui.send(UiInput::Snapshot(Box::new(snapshot)));
                    }
                }
                event = self.irc_events.recv(), if self.irc_alive => {
                    // Incoming from the IRC bridge. Messages from external
                    // users become local-only chat lines; presence and connection
                    // events become local system notices. None means the actor exited
                    // — disable this arm so it can't busy-loop. (Crucially it
                    // does NOT end the session, unlike handle.events.)
                    use crate::actors::irc::IrcEvent;
                    match event {
                        None => self.irc_alive = false,
                        Some(IrcEvent::Message { from, text, action }) => {
                            let _ = self.ui.send(UiInput::Irc {
                                timestamp: (system_clock())(),
                                sender: from,
                                text,
                                action,
                            });
                        }
                        Some(IrcEvent::Connected) => {
                            let _ = self.ui.send(UiInput::System {
                                timestamp: (system_clock())(),
                                text: format!("Connected to IRC ({}).", self.settings.irc_channel),
                            });
                        }
                        Some(IrcEvent::Disconnected { reason }) => {
                            let _ = self.ui.send(UiInput::System {
                                timestamp: (system_clock())(),
                                text: format!("IRC disconnected: {reason}"),
                            });
                        }
                        Some(IrcEvent::Presence { text }) => {
                            let _ = self.ui.send(UiInput::System {
                                timestamp: (system_clock())(),
                                text,
                            });
                        }
                        Some(IrcEvent::Summoned { pinged, unmatched }) => {
                            let _ = self.ui.send(UiInput::System {
                                timestamp: (system_clock())(),
                                text: summon_report(&pinged, &unmatched),
                            });
                        }
                    }
                }
                output = self.shell.player_outputs.recv() => {
                    let Some(output) = output else { continue };
                    let lines = self.shell.on_player_output(output, &last_view).await;
                    self.forward_lines(lines, &last_view).await;
                }
                output = self.shell.file_outputs.recv() => {
                    let Some(output) = output else { continue };
                    let peers = self.handle.peers.borrow().clone();
                    match self.shell.on_file_output(output, &last_view, &peers).await {
                        crate::session::FileEffect::HashProgress {
                            path,
                            done_bytes,
                            total_bytes,
                        } => {
                            let _ = self.ui.send(UiInput::Hashing {
                                filename: display_name(&path),
                                done_bytes,
                                total_bytes,
                                finished: false,
                            });
                        }
                        crate::session::FileEffect::HashDone { path, added } => {
                            let _ = self.ui.send(UiInput::Hashing {
                                filename: display_name(&path),
                                done_bytes: 0,
                                total_bytes: 0,
                                finished: true,
                            });
                            if let Some(&last) = added.last() {
                                let _ = self.ui.send(UiInput::PlaylistAdded(last));
                            }
                        }
                        crate::session::FileEffect::NyaaSearchProgress { request_id, progress } => {
                            let _ = self.ui.send(UiInput::NyaaSearchProgress { request_id, progress });
                        }
                        crate::session::FileEffect::NyaaSearchFinished { request_id, query, result } => {
                            let _ = self.ui.send(UiInput::NyaaResults { request_id, query, result });
                        }
                        crate::session::FileEffect::NyaaImportProgress {
                            id,
                            filename,
                            stage,
                            done_bytes,
                            total_bytes,
                        } => {
                            let _ = self.ui.send(UiInput::NyaaImportProgress {
                                id,
                                filename,
                                stage,
                                done_bytes,
                                total_bytes,
                            });
                        }
                        crate::session::FileEffect::NyaaImportFinished { id, notice } => {
                            let _ = self.ui.send(UiInput::NyaaImportFinished { id });
                            let _ = self.ui.send(UiInput::System {
                                timestamp: (system_clock())(),
                                text: notice,
                            });
                        }
                        crate::session::FileEffect::Archived { timestamp, text } => {
                            let _ = self.ui.send(UiInput::System { timestamp, text });
                            // Archive doesn't emit a sync event, so push a
                            // fresh snapshot to clear the "temporary" marker
                            // (cache_hashes is recomputed from storage).
                            if let Some(snapshot) = self.snapshot().await {
                                last_view = snapshot.view.clone();
                                let _ = self.ui.send(UiInput::Snapshot(Box::new(snapshot)));
                                ui_dirty = false;
                            }
                        }
                        crate::session::FileEffect::ScanProgress { done, total } => {
                            // No-silent-work: a one-line notice at the
                            // start and end of a scan that has work to do
                            // (a quiet, all-cache-hit rescan emits nothing).
                            let text = if done == 0 {
                                format!("Indexing media library ({total} new file(s))…")
                            } else if done == total {
                                format!("Library indexed ({total} file(s)).")
                            } else {
                                String::new()
                            };
                            if !text.is_empty() {
                                let _ = self.ui.send(UiInput::System {
                                    timestamp: (system_clock())(),
                                    text,
                                });
                            }
                        }
                        crate::session::FileEffect::WatchRecorded => {
                            // Recording a watch emits no sync event, so push
                            // a fresh snapshot — its recency map is rebuilt
                            // from storage, moving the just-watched series to
                            // the top of Recent Series at once.
                            if let Some(snapshot) = self.snapshot().await {
                                last_view = snapshot.view.clone();
                                let _ = self.ui.send(UiInput::Snapshot(Box::new(snapshot)));
                                ui_dirty = false;
                            }
                        }
                        crate::session::FileEffect::Evicted { .. } => {
                            // Eviction emits no sync event, so push a fresh
                            // snapshot to clear the "temporary" marker on the
                            // removed rows (cache_hashes is recomputed from
                            // storage).
                            if let Some(snapshot) = self.snapshot().await {
                                last_view = snapshot.view.clone();
                                let _ = self.ui.send(UiInput::Snapshot(Box::new(snapshot)));
                                ui_dirty = false;
                            }
                        }
                        crate::session::FileEffect::None => {}
                    }
                }
            }
        }
    }

    /// Build a fresh snapshot for the UI. (`&mut self` although nothing
    /// mutates: a `&self` future would demand `Sync` from the SQLite
    /// connection when the loop is spawned as a task.)
    /// Pull a fresh snapshot and push it to the UI + player layer.
    /// Called after a local mutation so the user's own actions take
    /// effect at once, independent of network-event timing.
    async fn refresh_ui(&mut self, last_view: &mut std::sync::Arc<dessplay_core::StateView>) {
        if let Some(snapshot) = self.snapshot().await {
            let adopted = *self.handle.state_adopted.borrow();
            let lines = self
                .shell
                .on_state(&snapshot.view, &snapshot.peers, adopted)
                .await;
            self.forward_lines(lines, &snapshot.view).await;
            *last_view = snapshot.view.clone();
            let _ = self
                .ui
                .send(crate::ui::shell::UiInput::Snapshot(Box::new(snapshot)));
        }
    }

    /// Forward session-produced lines to the UI, feeding subtitles into
    /// the advisor's context ring on the way (the future commentary
    /// provider's "last fifty subtitles"), and answering any local-copy
    /// offer requests (they need this loop's storage handle).
    async fn forward_lines(
        &mut self,
        mut lines: crate::session::UiLines,
        view: &dessplay_core::StateView,
    ) {
        for offer in std::mem::take(&mut lines.copy_offers) {
            self.handle_copy_offer(offer, view).await;
        }
        self.advisor.observe_subtitles(&lines.subtitles);
        forward_ui_lines(&self.ui, lines);
    }

    /// Answer one local-copy offer request (proposal
    /// 2026-08-31-local-copy-offer): join it with the library index and
    /// open the offer modal when candidates exist; otherwise close the
    /// offer at once so the deferred missing-file decision proceeds.
    async fn handle_copy_offer(
        &mut self,
        offer: crate::session::CopyOfferRequest,
        view: &dessplay_core::StateView,
    ) {
        let library = self.storage.library_paths().unwrap_or_default();
        let candidates =
            dessplay_core::local_copy::local_copy_candidates(view, offer.file, &library);
        let shown = !candidates.is_empty()
            && self
                .ui
                .send(crate::ui::shell::UiInput::LocalCopyOffer {
                    file: offer.file,
                    filename: offer.filename.clone(),
                    candidates: candidates.clone(),
                })
                .is_ok();
        if shown {
            tracing::info!(
                file = %offer.file,
                candidates = candidates.len(),
                "local-copy offer: opening the modal"
            );
            self.shell.note_copy_offer_shown(offer.file);
        } else {
            tracing::info!(file = %offer.file, "local-copy offer: no candidates");
            let peers = self.handle.peers.borrow().clone();
            let lines = self
                .shell
                .on_copy_offer_closed(offer.file, view, &peers)
                .await;
            // Offer-closed directives never emit further offers, so the
            // plain forward suffices (no recursion).
            forward_ui_lines(&self.ui, lines);
        }
    }

    /// Answer the UI's [`UserAction::TvPicture`] (phase 5c D7): a still
    /// of the question's file for the houseguest's TV, from the TV's own
    /// private screenshot slot. [`TvAnswer::NotAsked`] at once unless the
    /// slot is free (its last frame read) and the player may be asked
    /// ([`SessionShell::request_screenshot`]: this client holds the file
    /// as the now-playing file, its real video loaded, never mpv's "you
    /// don't have this file" placeholder) and takes it (it shows that
    /// video now). Else the frame is polled for and treated on the
    /// blocking pool ([`tv_still`]), off this loop. The frame never
    /// leaves the process.
    ///
    /// [`TvAnswer::NotAsked`]: crate::ui::tv_feed::TvAnswer::NotAsked
    /// [`SessionShell::request_screenshot`]: crate::session::SessionShell::request_screenshot
    async fn tv_picture(
        &mut self,
        ask: crate::ui::tv_feed::TvAsk,
        view: &dessplay_core::StateView,
    ) {
        use crate::ui::shell::UiInput;
        use crate::ui::tv_feed::TvAnswer;
        let claim = self
            .tv_screenshots
            .as_ref()
            .and_then(crate::screenshot::Slot::claim);
        let file = dessplay_core::types::Ed2kHash(ask.file.0);
        let asked = match claim {
            Some(claim) => self
                .shell
                .request_screenshot(claim.path().to_path_buf(), file, view)
                .await
                .map(|taken| (claim, taken)),
            None => None,
        };
        let ui = self.ui.clone();
        let Some((claim, taken)) = asked else {
            tracing::trace!(seq = ask.seq, "tv still: not asked of the player");
            let _ = ui.send(UiInput::TvPicture {
                ask,
                answer: TvAnswer::NotAsked,
            });
            return;
        };
        tokio::spawn(async move {
            // The player actor answers on its command queue's turn.
            let taken = tokio::time::timeout(std::time::Duration::from_secs(2), taken)
                .await
                .is_ok_and(|taken| taken == Ok(true));
            let answer = if taken {
                tokio::task::spawn_blocking(move || tv_still(claim, ask.file))
                    .await
                    .ok()
                    .flatten()
                    .map_or(TvAnswer::Failed, TvAnswer::Still)
            } else {
                tracing::trace!(seq = ask.seq, "tv still: the player isn't showing the file");
                TvAnswer::NotAsked
            };
            let _ = ui.send(UiInput::TvPicture { ask, answer });
        });
    }

    async fn snapshot(&mut self) -> Option<crate::ui::app::UiSnapshot> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.handle.sync.send(SyncCommand::GetView(tx)).await.ok()?;
        let view = rx.await.ok()?;
        // Recency map for Recent Series: series id -> newest watch time,
        // with the series id taken from the *current* metadata view (a file
        // is often watched before its AniDB metadata arrives). See
        // [`crate::ui::props::watch_recency`].
        let recency = crate::ui::props::watch_recency(
            &self.storage.recent_watched(500).unwrap_or_default(),
            &view,
        );
        let cache_hashes = self
            .storage
            .cache_entries()
            .unwrap_or_default()
            .into_iter()
            .map(|entry| entry.hash)
            .collect();
        let personal_watched = self.storage.watched_times().unwrap_or_default();
        let peers = self.handle.peers.borrow().clone();
        // Context for the health row's sync display: with company during
        // playback the wire should be chatty, so the "worth showing" bar
        // on the silence age tightens (props::health_fragments).
        let playing = dessplay_core::derive::playback_active(&view, &peers);
        let company = peers.iter().any(|peer| {
            peer.username != self.me
                && peer.role == dessplay_core::net::Role::Interactive
                && peer.presence == dessplay_core::net::Presence::Present
        });
        // Wall clock for local-domain consumers (last-seen labels, day
        // separators); shared clock for anything compared against synced
        // LWW stamps (the marquee staleness guard) — the two drift apart
        // by exactly the time-sync offset.
        let now = (system_clock())();
        let shared_now = now.saturating_add_signed(self.shell.clock_offset());
        Some(crate::ui::app::UiSnapshot {
            view: std::sync::Arc::new(view),
            peers,
            known_offline: self.handle.known_offline.borrow().clone(),
            now,
            shared_now,
            recency,
            cache_hashes,
            personal_watched,
            link: self.link,
            health: crate::ui::props::HealthProps {
                link: self.link,
                level: self.health_level.current(),
                sample: self.health,
                playing,
                company,
                suggestion: self.suggestion.clone(),
            },
            sync_adopted: *self.handle.state_adopted.borrow(),
        })
    }
}

/// `dessplay --dump`: print settings and the stored state as JSON on
/// stdout (logs go to stderr), then exit. `sections` trims the output to
/// the named [`crate::dump::SECTIONS`]; empty means all.
pub fn run_dump(args: &HeadlessArgs, sections: &[String]) -> Result<(), String> {
    let selection = crate::dump::Selection::parse(sections)?;
    let path = match &args.db_path {
        Some(path) => path.clone(),
        None => Storage::default_path().ok_or("cannot determine the data directory")?,
    };
    let storage = Storage::open(&path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    let settings = storage
        .load_settings()
        .map_err(|e| format!("loading settings: {e}"))?;
    let media_roots = storage.media_roots().map_err(|e| e.to_string())?;
    // Her record as saved, judged by the date now (the day starting at
    // 09:00) for her slot's vacation flag.
    let houseguest = crate::dump::Houseguest::load(&storage, std::time::SystemTime::now());
    let snapshot = load_dump_snapshot(&path)?;
    let doc = crate::dump::build(
        &path.display().to_string(),
        &settings,
        &media_roots,
        &houseguest,
        snapshot.as_ref(),
        &selection,
    )
    .map_err(|e| format!("rendering state as JSON: {e}"))?;
    let json = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    println!("{json}");
    Ok(())
}

/// The CRDT snapshot for `--dump`, from the sibling sync database.
///
/// `--dump` runs without the instance lock (it is a diagnostic, usable
/// beside a live client), so it must never mutate: it opens the sync
/// database only if the file already exists (`SyncStorage::open_at`,
/// which skips the one-time legacy move `SyncStorage::open` performs).
/// Decision, documented: with no sync database yet — a fresh install, or
/// a legacy database the split code has not run against — the dump still
/// works, with the state-derived sections empty (`epoch`/`state` report
/// nothing). The pre-first-run window on a legacy database is one client
/// launch wide; after it, the moved state dumps normally.
fn load_dump_snapshot(
    db_path: &std::path::Path,
) -> Result<Option<dessplay_core::StateSnapshot>, String> {
    use crate::sync_storage::SyncStorage;
    let sync_path = SyncStorage::derive_path(db_path);
    if !sync_path.exists() {
        tracing::debug!(path = %sync_path.display(), "no sync database; dumping without state");
        return Ok(None);
    }
    let sync = SyncStorage::open_at(&sync_path)
        .map_err(|e| format!("opening {}: {e}", sync_path.display()))?;
    load_state_tolerant(&sync)
}

/// `dessplay --reset-sync`: discard the replicated CRDT state (the
/// sibling `dessplay.sync.db`), leaving everything local — settings,
/// watch history, and most expensively the hash cache — untouched. The
/// headless spelling of `/resync`, for when the client isn't running.
///
/// Takes the instance lock: resetting under a live client would be
/// undone by its next flush (and the open also performs the one-time
/// legacy move, a main-DB write). While an instance runs, `/resync`
/// inside it is the right tool. Clears via SQL rather than deleting the
/// file, so no orphaned `-wal`/`-shm` pair is left behind.
pub fn run_reset_sync(args: &HeadlessArgs) -> Result<(), String> {
    let path = match &args.db_path {
        Some(path) => path.clone(),
        None => Storage::default_path().ok_or("cannot determine the data directory")?,
    };
    let _lock = crate::instance_lock::acquire(&path, None).map_err(|e| {
        format!(
            "cannot reset while another dessplay instance is using {}: \
             use the /resync command inside the running client instead, \
             or stop it and re-run --reset-sync. ({e})",
            path.display()
        )
    })?;
    let sync_path = clear_sync_db(&path)?;
    println!("synced state cleared: {}", sync_path.display());
    println!(
        "local data (settings, watch history, hash cache) in {} is untouched; \
         the next connect re-adopts the server's state",
        path.display()
    );
    Ok(())
}

/// `dessplay --fetch-trace <user> [--since <ms>] [--out <path>]`: headless
/// pre-session fetch of a user's Houseguest v2 diagnostic trace ring from the
/// rendezvous server. Uses one control QUIC connection, never registers as a
/// peer or touches live sessions/CRDT state, and writes a `postcard`-encoded
/// [`crate::ui::factory_view::TraceFile`] to `--out` or `stdout`.
pub async fn run_fetch_trace(
    mut args: HeadlessArgs,
    target: String,
    since_wall_ms: Option<u64>,
    out: Option<PathBuf>,
) -> Result<(), String> {
    use std::io::Write;

    use dessplay_core::net::{
        Connector, PROTOCOL_VERSION, ServerControl, Transport, TransportEvent, WireMessage,
    };
    use dessplay_core::wire;

    if args.username.is_none() {
        // `FetchFactoryTrace` does not authenticate a caller username (only the
        // room password + protocol version), so supply a fallback if no local
        // username is configured yet.
        args.username = Some(target.clone());
    }
    let setup = prepare(&args).await?;
    tracing::info!(
        server = %setup.server_addr_str,
        target = %target,
        since_wall_ms = ?since_wall_ms,
        "fetching factory trace"
    );
    let conn = setup
        .connector
        .connect()
        .await
        .map_err(|e| format!("connecting to {}: {e}", setup.server_addr_str))?;

    let req = WireMessage::Control(ServerControl::FetchFactoryTrace {
        password: setup.password,
        protocol_version: PROTOCOL_VERSION,
        target: UserId::new(&target),
        since_wall_ms,
    });
    let frame = wire::encode(&req).map_err(|e| format!("encoding FetchFactoryTrace: {e}"))?;
    conn.send_control(&frame)
        .await
        .map_err(|e| format!("sending FetchFactoryTrace: {e}"))?;

    let mut chunks = Vec::new();
    let total_chunks: u32 = loop {
        match conn.recv().await {
            Ok(TransportEvent::Control(bytes)) => {
                let WireMessage::Control(msg) = wire::decode(&bytes)
                    .map_err(|e| format!("decoding server trace response: {e}"))?;
                match msg {
                    ServerControl::FactoryTraceDumpChunk {
                        session_id,
                        seq,
                        first_wall_ms,
                        last_wall_ms,
                        payload,
                    } => {
                        chunks.push(crate::factory::trace::RawTraceChunk {
                            session_id,
                            seq,
                            first_wall_ms,
                            last_wall_ms,
                            payload,
                        });
                    }
                    ServerControl::FactoryTraceDumpEnd { total_chunks, .. } => break total_chunks,
                    ServerControl::AuthFailed => {
                        conn.close("auth failed").await;
                        return Err("server rejected trace fetch: authentication failed".into());
                    }
                    ServerControl::ProtocolMismatch { server_version } => {
                        conn.close("protocol mismatch").await;
                        return Err(format!(
                            "protocol version mismatch: server={server_version}, client={PROTOCOL_VERSION}"
                        ));
                    }
                    other => {
                        tracing::debug!(
                            ?other,
                            "ignoring unexpected control message during trace fetch"
                        );
                    }
                }
            }
            Ok(TransportEvent::Closed { reason }) => {
                return Err(format!(
                    "server closed connection before trace dump completed: {reason}"
                ));
            }
            Ok(TransportEvent::Datagram(_) | TransportEvent::IncomingStream(_)) => {}
            Err(e) => return Err(format!("receiving trace dump from server: {e}")),
        }
    };
    conn.close("trace fetched").await;

    let file = crate::ui::factory_view::TraceFile {
        target: target.clone(),
        chunks,
    };
    let bytes = postcard::to_allocvec(&file).map_err(|e| format!("encoding TraceFile: {e}"))?;
    match out {
        Some(path) => {
            std::fs::write(&path, &bytes)
                .map_err(|e| format!("writing {}: {e}", path.display()))?;
            tracing::info!(
                target = %target,
                chunks = total_chunks,
                bytes = bytes.len(),
                path = %path.display(),
                "factory trace saved"
            );
        }
        None => {
            let mut stdout = std::io::stdout().lock();
            stdout
                .write_all(&bytes)
                .map_err(|e| format!("writing trace to stdout: {e}"))?;
            stdout
                .flush()
                .map_err(|e| format!("flushing trace stdout: {e}"))?;
            tracing::info!(
                target = %target,
                chunks = total_chunks,
                bytes = bytes.len(),
                "factory trace written to stdout"
            );
        }
    }
    Ok(())
}

/// `dessplay import-list`: parse the exported sheets, print the report,
/// and (unless `dry_run`) push the entries through a transient client.
pub async fn run_import(
    args: HeadlessArgs,
    files: Vec<std::path::PathBuf>,
    watchers: String,
    dry_run: bool,
) -> Result<(), String> {
    let map = crate::import::WatcherMap::parse(&watchers)?;
    let mut report = crate::import::ImportReport::default();
    for file in &files {
        let content = std::fs::read_to_string(file)
            .map_err(|e| format!("reading {}: {e}", file.display()))?;
        let label = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| file.display().to_string());
        crate::import::import_sheet(&content, &label, &map, &mut report)?;
    }

    println!("parsed {} entries:", report.entries.len());
    for (status, count) in report.status_counts() {
        println!("  {status}: {count}");
    }
    if !report.warnings.is_empty() {
        println!("\n{} rows need a human:", report.warnings.len());
        for warning in &report.warnings {
            println!("  {warning}");
        }
    }
    if dry_run {
        println!("\ndry run; nothing submitted");
        return Ok(());
    }

    let setup = prepare(&args).await?;
    let handle = spawn_client(
        Arc::clone(&setup.connector),
        Arc::clone(&setup.transfer_connector),
        ClientConfig {
            username: UserId::new(&setup.username),
            password: setup.password,
            role: Role::Interactive,
            session_nonce: rand::random(),
            clock: system_clock(),
            // Transient client: no stored state in, none persisted out.
            sync: SyncConfigExtras::default(),
        },
    );
    println!(
        "\nconnecting to {} as {}...",
        setup.server_addr_str, setup.username
    );
    let outcome = crate::import::submit(&handle, &report).await?;
    println!("created {}, updated {}", outcome.created, outcome.updated);
    if !outcome.collapsed.is_empty() {
        println!(
            "\n{} series appeared on more than one sheet and were collapsed \
             onto one entry (the later row won — check the status):",
            outcome.collapsed.len()
        );
        for name in &outcome.collapsed {
            println!("  {name}");
        }
    }

    let _ = handle.network.send(NetworkCommand::Shutdown).await;
    let _ = handle.sync.send(SyncCommand::Shutdown).await;
    handle.network.closed().await;
    handle.sync.closed().await;
    Ok(())
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, String> {
    let hex: String = hex
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect();
    if !hex.len().is_multiple_of(2) {
        return Err("fingerprint hex has odd length".into());
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|e| format!("bad hex: {e}")))
        .collect()
}

/// Parse one `.env` line into `(key, value)`. Tolerates an optional
/// `export ` prefix (users write `.env` files both ways), `#` comments,
/// and blank lines (both yield `None`).
fn parse_dotenv_line(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").unwrap_or(line);
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim().trim_matches('"')))
}

/// Load `./.env` (KEY=VALUE lines; `#` comments) into the environment,
/// without overriding variables that are already set. The project keeps
/// `DESSPLAY_PASSWORD` for the default server there.
pub fn load_dotenv() {
    let Ok(contents) = std::fs::read_to_string(".env") else {
        return;
    };
    for line in contents.lines() {
        if let Some((key, value)) = parse_dotenv_line(line)
            && std::env::var_os(key).is_none()
        {
            // Single-threaded startup: set_var is safe here.
            unsafe { std::env::set_var(key, value) };
        }
    }
}

/// The blocking half of a TV still (phase 5c D7): wait for the player's
/// frame of `file` in the claimed slot, and make the still of it (the
/// slot is freed once read). Logs how long the frame took, and why there's none (at
/// debug); never pixels.
fn tv_still(
    claim: crate::screenshot::Claim,
    file: crate::ui::houseguest::FileId,
) -> Option<crate::ui::houseguest::TvPicture> {
    tv_still_with(claim, file, crate::screenshot::Claim::poll)
}

/// [`tv_still`], its frame waited for by `poll` (tests wait less).
fn tv_still_with(
    claim: crate::screenshot::Claim,
    file: crate::ui::houseguest::FileId,
    poll: impl FnOnce(crate::screenshot::Claim) -> Option<Vec<u8>>,
) -> Option<crate::ui::houseguest::TvPicture> {
    let started = std::time::Instant::now();
    let Some(bytes) = poll(claim) else {
        tracing::debug!("tv still: no frame from the player within 2 s");
        return None;
    };
    tracing::trace!(
        ms = started.elapsed().as_millis() as u64,
        bytes = bytes.len(),
        "tv still: frame written"
    );
    match crate::ui::houseguest::TvPicture::from_frame(file, &bytes) {
        Ok(picture) => {
            tracing::trace!(ms = started.elapsed().as_millis() as u64, "tv still: made");
            Some(picture)
        }
        Err(why) => {
            tracing::debug!(?why, "tv still: frame rejected");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// A JPEG of a generated frame (never a real film's).
    fn jpeg(image: &image::RgbaImage) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image.clone())
            .into_rgb8()
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        bytes
    }

    /// The TV's still (phase 5c D7): a frame the player writes to the
    /// TV's slot some time after the request makes a still of the file
    /// asked for; a black or flat frame, or none within the poll, makes
    /// none.
    #[test]
    fn a_tv_still_is_made_of_the_players_frame() {
        let file = crate::ui::houseguest::FileId([5; 16]);
        let film = jpeg(&crate::ui::houseguest::film::test_frame(640, 360, 3));
        let flat = jpeg(&image::RgbaImage::from_pixel(
            640,
            360,
            image::Rgba([90, 90, 90, 255]),
        ));
        let black = jpeg(&image::RgbaImage::from_pixel(
            640,
            360,
            image::Rgba([2, 2, 3, 255]),
        ));
        for (name, frame, made) in [
            ("film", Some(film), true),
            ("flat", Some(flat), false),
            ("black", Some(black), false),
            ("none", None, false),
        ] {
            let slot = crate::screenshot::Slot::create("dessplay-tv-test-").unwrap();
            let claim = slot.claim().unwrap();
            let path = claim.path().to_path_buf();
            let writer = frame.map(|bytes| {
                let path = path.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    std::fs::write(path, bytes).unwrap();
                })
            });
            let still = tv_still_with(claim, file, |claim| {
                claim.poll_for(15, std::time::Duration::from_millis(40))
            });
            if let Some(writer) = writer {
                writer.join().unwrap();
            }
            assert_eq!(still.is_some(), made, "{name}");
            if let Some(still) = still {
                assert_eq!(still.file(), file, "{name}");
            }
            assert!(!path.exists(), "{name}: the frame is deleted once read");
        }
    }

    /// `--reset-sync` clears only the sync database: everything in the
    /// main `dessplay.db` — settings, the hash cache — survives. This is
    /// the point of the file split (the old remedy, deleting the client
    /// DB, cost a TB-library's worth of re-hashing).
    #[test]
    fn reset_sync_clears_only_the_sync_db() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("dessplay.db");

        // Local state in the main DB...
        let storage = Storage::open(&db_path).unwrap();
        storage
            .save_settings(&crate::config::Settings {
                username: Some("Baughn".into()),
                password: Some("pw".into()),
                ..Default::default()
            })
            .unwrap();
        storage
            .upsert_hash_cache(
                std::path::Path::new("/anime/ep1.mkv"),
                1,
                &dessplay_core::hash::Ed2kFileHash {
                    root: dessplay_core::types::Ed2kHash([9; 16]),
                    blocks: vec![dessplay_core::hash::Ed2kBlockHash([7; 16])],
                    size_bytes: 42,
                },
                3,
            )
            .unwrap();
        drop(storage);
        // ...and synced state in the sync DB.
        let sync = crate::sync_storage::SyncStorage::open(&db_path).unwrap();
        sync.save_state(
            dessplay_core::types::Epoch(4),
            &dessplay_core::CrdtState::new(),
            1000,
        )
        .unwrap();
        drop(sync);

        let args = HeadlessArgs {
            db_path: Some(db_path.clone()),
            ..Default::default()
        };
        run_reset_sync(&args).unwrap();

        let sync = crate::sync_storage::SyncStorage::open(&db_path).unwrap();
        assert!(
            sync.load_state().unwrap().is_none(),
            "the synced state must be gone"
        );
        let storage = Storage::open(&db_path).unwrap();
        assert_eq!(
            storage.load_settings().unwrap().username,
            Some("Baughn".into()),
            "settings must survive a reset"
        );
        assert_eq!(
            storage.hash_cache().unwrap().len(),
            1,
            "the hash cache must survive a reset"
        );
    }

    /// `--reset-sync` under a running instance is refused (the running
    /// client's next flush would undo it); the error points at /resync.
    #[test]
    fn reset_sync_refuses_while_an_instance_runs() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("dessplay.db");
        let _held = crate::instance_lock::acquire(&db_path, None).unwrap();

        let args = HeadlessArgs {
            db_path: Some(db_path),
            ..Default::default()
        };
        let err = run_reset_sync(&args).expect_err("must refuse while the lock is held");
        assert!(
            err.contains("/resync"),
            "the refusal must point at /resync: {err}"
        );
    }

    /// `--dump` reads the moved state (post-split), and stays working —
    /// with empty state sections — when no sync database exists yet
    /// (fresh install, or pre-first-run legacy: documented decision on
    /// `load_dump_snapshot`). It must not create the file either: dump
    /// runs unlocked beside live instances and never mutates.
    #[test]
    fn dump_reads_moved_state_and_tolerates_a_missing_sync_db() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("dessplay.db");

        // No sync database at all: dump sees no state, creates nothing.
        assert!(load_dump_snapshot(&db_path).unwrap().is_none());
        assert!(
            !crate::sync_storage::SyncStorage::derive_path(&db_path).exists(),
            "--dump must not create the sync database"
        );

        // After the one-time move (a client run), dump sees the state.
        let snapshot = dessplay_core::StateSnapshot {
            epoch: dessplay_core::types::Epoch(11),
            state: dessplay_core::CrdtState::new(),
        };
        crate::sync_storage::SyncStorage::open(&db_path)
            .unwrap()
            .save_state(snapshot.epoch, &snapshot.state, 1000)
            .unwrap();
        assert_eq!(load_dump_snapshot(&db_path).unwrap(), Some(snapshot));
    }

    #[test]
    fn irc_tap_masks_spoilers() {
        let me = UserId::new("baughn");
        let masked = mask_irc_chat("the ||secret|| twist", &me);
        assert!(!masked.contains('|'), "bars leaked: {masked:?}");
        assert!(!masked.contains("secret"), "spoiler leaked: {masked:?}");
        assert!(masked.starts_with("the ") && masked.ends_with(" twist"));
        // Deterministic given a seed (one message is masked once, at
        // the tap, so its letters are stable across line-splitting).
        assert_eq!(
            mask_irc_chat_seeded("the ||secret|| twist", &me, 7),
            mask_irc_chat_seeded("the ||secret|| twist", &me, 7)
        );
        // Spoiler-free lines pass through untouched.
        assert_eq!(mask_irc_chat("plain line", &me), "plain line");
    }

    /// The seed derivation has no text input: the same seed masks two
    /// different hidden runs (equal length, same char class) to
    /// identical letters — nothing about the plaintext reaches the
    /// published scramble.
    #[test]
    fn irc_mask_seed_carries_no_message_text() {
        let me = UserId::new("baughn");
        let a = mask_irc_chat_seeded("the ||secret|| twist", &me, 7);
        let b = mask_irc_chat_seeded("the ||dragon|| twist", &me, 7);
        assert_eq!(a, b);
    }

    /// Regression: the published mask must not be a deterministic
    /// function of the plaintext. It used to be seeded from a
    /// `DefaultHasher` over the whole message, so a channel lurker who
    /// guessed the hidden run (the surrounding text is published
    /// verbatim) could recompute the mask and confirm the guess —
    /// exactly the audience the mask exists to defeat.
    #[test]
    fn irc_mask_is_not_recomputable_from_a_guessed_plaintext() {
        use std::hash::{Hash, Hasher};
        let me = UserId::new("baughn");
        let text = "the ||secret|| twist";
        let masked = mask_irc_chat(text, &me);
        // The attack: guess the plaintext, recompute its
        // text-hash-seeded mask, compare with what was published.
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        let oracle = dessplay_core::spoiler::mask_message(text, hasher.finish(), "baughn");
        assert_ne!(
            masked, oracle,
            "the published mask fingerprints the plaintext"
        );
    }

    #[test]
    fn irc_tap_masks_inside_ctcp_actions() {
        use dessplay_core::types::{decode_action, encode_action};
        let me = UserId::new("baughn");
        let masked = mask_irc_chat(&encode_action("spoils ||everything||"), &me);
        // The CTCP framing survives (format_privmsg's no-split rule keys
        // on it) and the phrase inside is masked.
        let phrase = decode_action(&masked).expect("CTCP framing lost");
        assert!(!phrase.contains('|') && !phrase.contains("everything"));
        assert!(phrase.starts_with("spoils "));
    }

    #[test]
    fn default_port_handling() {
        assert_eq!(with_default_port("example.com"), "example.com:9876");
        assert_eq!(with_default_port("example.com:443"), "example.com:443");
        assert_eq!(with_default_port("10.0.0.1"), "10.0.0.1:9876");
        assert_eq!(with_default_port("10.0.0.1:7000"), "10.0.0.1:7000");
        assert_eq!(with_default_port("::1"), "[::1]:9876");
        assert_eq!(with_default_port("[::1]:7000"), "[::1]:7000");
        // A bracketed IPv6 literal *without* a port must gain `:port`
        // directly, not another pair of brackets ([[::1]]:9876 was the bug).
        assert_eq!(with_default_port("[::1]"), "[::1]:9876");
        assert_eq!(with_default_port("[fe80::1]"), "[fe80::1]:9876");
    }

    #[test]
    fn summon_report_formats_pinged_and_unmatched() {
        // Everyone matched.
        assert_eq!(
            summon_report(
                &[
                    (UserId::new("Nero"), "Nero200".to_string()),
                    (UserId::new("Quickshot"), "Quickshot".to_string()),
                ],
                &[],
            ),
            "Summoned Nero200, Quickshot on IRC."
        );
        // Some matched, some not.
        assert_eq!(
            summon_report(
                &[(UserId::new("Nero"), "Nero200".to_string())],
                &[UserId::new("Kim")],
            ),
            "Summoned Nero200 on IRC. No IRC nick found for Kim."
        );
        // Nobody matched (also covers "not connected to IRC" — the IRC
        // actor reports that the same way).
        assert_eq!(
            summon_report(&[], &[UserId::new("Kim"), UserId::new("Dagger")]),
            "/summon: no IRC nick found for Kim, Dagger"
        );
    }

    #[test]
    fn username_precedence_flag_then_stored_then_env() {
        let s = |x: &str| Some(x.to_string());
        // Flag wins over everything.
        assert_eq!(
            resolve_username(s("flag"), s("stored"), s("env")),
            s("flag")
        );
        // No flag: stored wins over env.
        assert_eq!(resolve_username(None, s("stored"), s("env")), s("stored"));
        // Neither flag nor stored: fall back to $USER.
        assert_eq!(resolve_username(None, None, s("env")), s("env"));
        // Nothing at all.
        assert_eq!(resolve_username(None, None, None), None);
    }

    #[test]
    fn flag_username_override_is_not_folded_into_persistable_settings() {
        // A real stored identity, launched with `--username Foo` (and a
        // $USER that must be ignored because a name is already stored).
        let mut settings = crate::config::Settings {
            username: Some("Real".into()),
            password: Some("pw".into()),
            ..Default::default()
        };
        let identity =
            resolve_runtime_identity(&mut settings, Some("Foo".into()), Some("envuser".into()));
        // The runtime identity honours the override...
        assert_eq!(identity, Some("Foo".into()));
        // ...but the persistable settings keep the stored username, so a
        // later settings save cannot write the one-off flag back to the DB
        // (design.md: flags/env "override ... but are never persisted").
        assert_eq!(settings.username, Some("Real".into()));
    }

    #[test]
    fn flag_username_override_survives_a_settings_save() {
        // End-to-end through storage: stored "Real", launched with
        // `--username Foo`, then any settings save (e.g. an F2 subtitle
        // cycle persisting the in-memory settings verbatim) must leave the
        // stored username "Real" — not "Foo".
        let storage = Storage::open_in_memory().unwrap();
        storage
            .save_settings(&crate::config::Settings {
                username: Some("Real".into()),
                password: Some("pw".into()),
                ..Default::default()
            })
            .unwrap();

        let mut settings = storage.load_settings().unwrap();
        let identity =
            resolve_runtime_identity(&mut settings, Some("Foo".into()), Some("envuser".into()));
        assert_eq!(
            identity,
            Some("Foo".into()),
            "runtime identity uses the override"
        );

        // The UI holds `settings` and persists it verbatim on the next save.
        storage.save_settings(&settings).unwrap();
        assert_eq!(
            storage.load_settings().unwrap().username,
            Some("Real".into()),
            "a one-off --username must never be persisted (design.md)"
        );
    }

    #[test]
    fn user_edited_username_still_persists() {
        // The converse no-regression: a username the user actually changes
        // in the settings screen DOES persist (only an untouched override
        // is suppressed).
        let storage = Storage::open_in_memory().unwrap();
        storage
            .save_settings(&crate::config::Settings {
                username: Some("Real".into()),
                password: Some("pw".into()),
                ..Default::default()
            })
            .unwrap();

        let mut settings = storage.load_settings().unwrap();
        let _ = resolve_runtime_identity(&mut settings, Some("Foo".into()), Some("envuser".into()));
        // The user opens the settings screen and types a new name.
        settings.username = Some("Chosen".into());
        storage.save_settings(&settings).unwrap();
        assert_eq!(
            storage.load_settings().unwrap().username,
            Some("Chosen".into()),
            "a deliberate settings-screen edit must persist"
        );
    }

    #[test]
    fn first_run_prefills_username_from_flag_then_env() {
        // No stored username (first run): the flag, then $USER, seeds the
        // settings modal's editable default — which the user confirms, so
        // it persists. Both the identity and the persistable value carry it
        // (there is no stored value to clobber).
        let mut settings = crate::config::Settings::default();
        let identity =
            resolve_runtime_identity(&mut settings, Some("Foo".into()), Some("envuser".into()));
        assert_eq!(identity, Some("Foo".into()));
        assert_eq!(settings.username, Some("Foo".into()));

        // Flag absent: fall back to $USER.
        let mut settings = crate::config::Settings::default();
        let identity = resolve_runtime_identity(&mut settings, None, Some("envuser".into()));
        assert_eq!(identity, Some("envuser".into()));
        assert_eq!(settings.username, Some("envuser".into()));
    }

    #[test]
    fn cache_dir_flag_overrides_default() {
        // --cache-dir set: used verbatim, in every mode.
        let args = HeadlessArgs {
            cache_dir: Some(PathBuf::from("/tmp/custom-cache")),
            ..Default::default()
        };
        assert_eq!(
            resolve_cache_dir(&args).unwrap(),
            PathBuf::from("/tmp/custom-cache")
        );
        // Unset: fall back to the standard XDG cache directory.
        assert_eq!(
            resolve_cache_dir(&HeadlessArgs::default()).unwrap(),
            download_cache_dir().unwrap()
        );
    }

    #[test]
    fn media_roots_flag_overrides_stored() {
        let stored = vec![PathBuf::from("/stored/a"), PathBuf::from("/stored/b")];
        // Non-empty --media-root overrides the stored roots (interactive),
        // and is the seeder's only source.
        assert_eq!(
            resolve_media_roots(&[PathBuf::from("/flag/x")], stored.clone()),
            vec![PathBuf::from("/flag/x")]
        );
        // Empty flag falls through to the stored roots.
        assert_eq!(resolve_media_roots(&[], stored.clone()), stored);
    }

    #[test]
    fn media_root_override_is_not_folded_into_persistable_base() {
        // A real stored set of roots, launched with `--media-root /flag`.
        let stored = vec![PathBuf::from("/real")];
        let split = resolve_runtime_media_roots(&[PathBuf::from("/flag")], stored);
        // The runtime roots honour the override (so `--media-root` still
        // takes effect: the file actor scans /flag)...
        assert_eq!(
            split.runtime,
            vec![PathBuf::from("/flag")],
            "the runtime roots must honour the --media-root override"
        );
        // ...but the persistable base keeps the stored roots, so a later
        // settings save cannot write the one-off flag back to the DB
        // (design.md: flags/env "override ... but are never persisted").
        assert_eq!(
            split.persistable,
            vec![PathBuf::from("/real")],
            "an untouched --media-root override must never be persisted"
        );
    }

    #[test]
    fn media_root_override_survives_a_settings_save() {
        // End-to-end through storage: stored [/real], launched with
        // `--media-root /flag`, then any settings save (e.g. an F2 subtitle
        // cycle persisting the in-memory roots verbatim) must leave the
        // stored roots [/real] — not [/flag].
        let mut storage = Storage::open_in_memory().unwrap();
        storage.set_media_roots(&[PathBuf::from("/real")]).unwrap();

        let split =
            resolve_runtime_media_roots(&[PathBuf::from("/flag")], storage.media_roots().unwrap());
        assert_eq!(
            split.runtime,
            vec![PathBuf::from("/flag")],
            "runtime roots use the override"
        );

        // The UI holds the persistable base and carries it on the next save.
        storage.set_media_roots(&split.persistable).unwrap();
        assert_eq!(
            storage.media_roots().unwrap(),
            vec![PathBuf::from("/real")],
            "a one-off --media-root must never be persisted (design.md)"
        );
    }

    #[test]
    fn f2_subtitle_cycle_does_not_reconfigure_irc() {
        // An F2 subtitle-mode cycle clones the whole Settings and only
        // changes `subtitle_mode` — it must not be mistaken for an IRC
        // settings change and force a needless reconnect.
        let me = UserId("Baughn".into());
        let old = crate::config::Settings::default();
        let mut new = old.clone();
        new.subtitle_mode = match old.subtitle_mode {
            crate::config::SubtitleMode::Off => crate::config::SubtitleMode::Intermixed,
            _ => crate::config::SubtitleMode::Off,
        };
        assert_ne!(old.subtitle_mode, new.subtitle_mode);
        assert!(!irc_config_changed(&old, &new, &me));
    }

    #[test]
    fn genuine_irc_setting_change_reconfigures_irc() {
        let me = UserId("Baughn".into());
        let old = crate::config::Settings::default();
        let mut new = old.clone();
        new.irc_server = "irc.example.org".into();
        assert!(irc_config_changed(&old, &new, &me));
    }

    #[test]
    fn user_edited_media_roots_still_persist() {
        // The converse no-regression: roots the user actually changes in the
        // settings modal DO persist (only an untouched override is
        // suppressed).
        let mut storage = Storage::open_in_memory().unwrap();
        storage.set_media_roots(&[PathBuf::from("/real")]).unwrap();

        let split =
            resolve_runtime_media_roots(&[PathBuf::from("/flag")], storage.media_roots().unwrap());
        // The user opens the settings screen (seeded with the persistable
        // base) and adds a root.
        let mut edited = split.persistable.clone();
        edited.push(PathBuf::from("/added"));
        storage.set_media_roots(&edited).unwrap();
        assert_eq!(
            storage.media_roots().unwrap(),
            vec![PathBuf::from("/real"), PathBuf::from("/added")],
            "a deliberate settings-screen edit must persist"
        );
    }

    #[test]
    fn first_run_prefills_media_roots_from_flag() {
        // No stored roots (first run): the flag seeds both the runtime roots
        // and the persistable base — there is no stored value to clobber, and
        // the settings modal turns the prefill into an editable default the
        // user confirms before it persists.
        let split = resolve_runtime_media_roots(&[PathBuf::from("/flag")], vec![]);
        assert_eq!(split.runtime, vec![PathBuf::from("/flag")]);
        assert_eq!(
            split.persistable,
            vec![PathBuf::from("/flag")],
            "with nothing stored, the flag is a legitimate first-run prefill"
        );

        // First run with no flag either: nothing to scan, nothing to seed.
        let split = resolve_runtime_media_roots(&[], vec![]);
        assert!(split.runtime.is_empty());
        assert!(split.persistable.is_empty());
    }

    #[test]
    fn request_window_is_fixed_and_latency_sized() {
        // Protocol v9: the window hides relay latency, it does not
        // throttle — stream backpressure does. 64 × 250 KiB per source
        // covers the plausible bandwidth-delay product with margin.
        assert_eq!(download_config(&HeadlessArgs::default()).pipeline_depth, 64);
    }

    #[test]
    fn dotenv_line_parsing() {
        assert_eq!(parse_dotenv_line("KEY=value"), Some(("KEY", "value")));
        assert_eq!(
            parse_dotenv_line("export KEY=value"),
            Some(("KEY", "value"))
        );
        assert_eq!(
            parse_dotenv_line("  export KEY = \"quoted\"  "),
            Some(("KEY", "quoted"))
        );
        // `export` is only stripped as a prefix keyword, not from keys.
        assert_eq!(
            parse_dotenv_line("exported=value"),
            Some(("exported", "value"))
        );
        assert_eq!(parse_dotenv_line("# comment"), None);
        assert_eq!(parse_dotenv_line(""), None);
        assert_eq!(parse_dotenv_line("not a kv pair"), None);
    }

    #[test]
    fn hex_decoding() {
        assert_eq!(decode_hex("0aff").unwrap(), vec![0x0a, 0xff]);
        assert_eq!(decode_hex("0A:FF").unwrap(), vec![0x0a, 0xff]);
        assert!(decode_hex("abc").is_err());
        assert!(decode_hex("zz").is_err());
    }

    /// The exit save writes what the UI handed back, and only that: an
    /// unchanged field leaves the stored one alone, and a panicked UI
    /// thread saves nothing (and doesn't take the caller down with it).
    #[test]
    fn the_ui_exit_saves_what_changed() {
        use crate::ui::houseguest::Ledger;
        use crate::ui::layout::{LayoutBundle, LayoutSettings};
        use crate::ui::shell::UiExit;
        let storage = Storage::open_in_memory().unwrap();
        let mut layout = LayoutSettings::default();
        layout.activate(
            &LayoutBundle::builtin().unwrap(),
            crate::config::PaneLayout::default(),
        );
        save_ui_exit(
            Ok(UiExit {
                houseguest: Some(Ledger::new(5)),
                factory: Some("blob".into()),
                factory_manifest: None,
                factory_trace: None,
                layout: Some(layout.clone()),
                houseguest_date: None,
            }),
            &storage,
        );
        assert_eq!(
            crate::ui::houseguest::load_ledger(&storage).unwrap(),
            Some(Ledger::new(5))
        );
        assert_eq!(
            storage
                .setting(crate::ui::factory_view::FACTORY_STATE_KEY)
                .unwrap(),
            Some("blob".into())
        );
        assert_eq!(LayoutSettings::load(&storage).unwrap(), layout);

        save_ui_exit(Ok(UiExit::default()), &storage);
        save_ui_exit(Err(Box::new("the UI thread panicked")), &storage);
        assert_eq!(
            crate::ui::houseguest::load_ledger(&storage).unwrap(),
            Some(Ledger::new(5))
        );
        assert_eq!(LayoutSettings::load(&storage).unwrap(), layout);

        let fresh = Storage::open_in_memory().unwrap();
        save_ui_exit(Ok(UiExit::default()), &fresh);
        save_ui_exit(Err(Box::new("the UI thread panicked")), &fresh);
        assert_eq!(crate::ui::houseguest::load_ledger(&fresh).unwrap(), None);
        assert_eq!(fresh.setting("layout_sizes").unwrap(), None);
    }
}
