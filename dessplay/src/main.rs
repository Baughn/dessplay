//! DessPlay client binary — a thin shell over the library (see
//! architecture.md, Composition Root). Phase 5: headless client and
//! seeder mode; the TUI arrives in Phase 6.

use clap::Parser;
use dessplay::run::{
    HeadlessArgs, load_dotenv, run_dump, run_fetch_trace, run_headless, run_import,
    run_interactive, run_reset_sync,
};

// glibc malloc doesn't return freed memory to the OS after a burst of
// small allocations (e.g. a large library scan); mimalloc purges freed
// pages back to the OS on its own (2026-07-03: malloc_trim recovered
// hundreds of MB of RSS on both long-running dessplay processes).
// Not built on Windows, where it's less needed and adds friction.
#[cfg(not(target_os = "windows"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// A synchronized video player for watch parties.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    /// Launcher track file; enables master/stable selection in settings.
    #[arg(long, value_name = "PATH")]
    update_track_file: Option<std::path::PathBuf>,
    /// Override the local terminal layout directory.
    #[arg(long, conflicts_with = "builtin_layout")]
    layout_dir: Option<std::path::PathBuf>,
    /// Ignore custom layouts for this session (F12 Reload resumes them).
    #[arg(long)]
    builtin_layout: bool,
    /// Run headless as a seeder: no TUI, no player, never gates
    /// playback. Configured purely by flags/env; persists nothing.
    #[arg(long)]
    seeder: bool,

    /// Run headless as the oracle: answers chat lines starting with
    /// `oracle:` using Claude with web search. Stateless like a seeder;
    /// needs ANTHROPIC_API_KEY in the environment.
    #[arg(long, conflicts_with_all = ["seeder", "headless"])]
    oracle: bool,

    /// Rendezvous server, `host[:port]`. Overrides the stored setting.
    #[arg(long)]
    server: Option<String>,

    /// Username. Overrides the stored setting.
    #[arg(long)]
    username: Option<String>,

    /// Room password. Overrides DESSPLAY_PASSWORD and the stored
    /// setting.
    #[arg(long)]
    password: Option<String>,

    /// Hex SHA-256 fingerprint of the server certificate to pin
    /// (mainly for seeders, which persist nothing).
    #[arg(long)]
    fingerprint: Option<String>,

    /// Settings/state database path. Overrides the default; honored in
    /// every mode (run a second instance with its own --db and
    /// --cache-dir).
    #[arg(long)]
    db: Option<std::path::PathBuf>,

    /// Media library to search/serve (repeatable). Overrides the stored
    /// media roots for this run (not persisted); for a seeder, the only
    /// way to set them. The download cache is always served too.
    #[arg(long = "media-root")]
    media_root: Vec<std::path::PathBuf>,

    /// Download cache directory (defaults to the standard cache).
    /// Overrides the default in every mode.
    #[arg(long)]
    cache_dir: Option<std::path::PathBuf>,

    /// Run headless (no TUI) even as an interactive user.
    #[arg(long)]
    headless: bool,

    /// Attach to an mpv you launched yourself at this IPC socket instead
    /// of spawning one — a dev/headless aid for working without a desktop.
    /// Launch mpv with, e.g.,
    /// `mpv --idle=yes --keep-open=always --vo=tct --input-ipc-server=<socket>`
    /// (the `--idle --keep-open=always` matter, and add
    /// `--reset-on-next-file=` if your mpv.conf sets it; `--vo=tct` shows
    /// video in the terminal). dessplay leaves that mpv running on exit.
    #[arg(long, value_name = "SOCKET")]
    attach_mpv: Option<std::path::PathBuf>,

    /// Print stored settings and CRDT state as JSON on stdout, then exit
    /// (logs go to stderr). Use `--section` to trim the output.
    #[arg(long)]
    dump: bool,

    /// Discard the replicated CRDT state (the sibling dessplay.sync.db)
    /// and exit. Local data — settings, watch history, the hash cache —
    /// is untouched; the next connect re-adopts the server's state.
    /// Refused while a dessplay instance is running: use its /resync
    /// command instead. Respects --db.
    #[arg(long, conflicts_with = "dump")]
    reset_sync: bool,

    /// Restrict `--dump` to these sections (repeatable). Valid names:
    /// settings, media_roots, houseguest, playlist, watched, now_playing,
    /// seek_authority, playback_intent, series_preference,
    /// manual_override, file_availability, anidb_metadata,
    /// series_relations, file_catalog, list_entries, list_next_ep,
    /// lookup_requests, chat, playback_position, acknowledged_absent,
    /// marquee.
    /// Omit to dump everything.
    #[arg(long = "section", value_name = "SECTION", requires = "dump")]
    section: Vec<String>,

    /// Fetch a user's Houseguest v2 diagnostic trace ring from the rendezvous
    /// server (pre-session, never disrupts live sessions) and exit.
    #[arg(
        long,
        value_name = "USER",
        conflicts_with_all = ["dump", "reset_sync", "seeder", "oracle", "headless"]
    )]
    fetch_trace: Option<String>,

    /// Only return trace chunks with `last_wall_ms >= MS` (requires `--fetch-trace`).
    #[arg(long, value_name = "MS", requires = "fetch_trace")]
    since: Option<u64>,

    /// Write fetched trace file to PATH instead of stdout (requires `--fetch-trace`).
    #[arg(long, value_name = "PATH", requires = "fetch_trace")]
    out: Option<std::path::PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Installer maintenance, before launching the client.
    #[command(hide = true)]
    LauncherPruneBuildCache {
        messages: std::path::PathBuf,
        target: std::path::PathBuf,
        started: std::path::PathBuf,
    },
    /// Export or validate local terminal layouts without starting the client.
    Layout {
        #[command(subcommand)]
        command: LayoutCommand,
    },
    /// One-shot import of the tracking spreadsheet (CSV exports, one
    /// file per sheet) into The List. Re-imports update existing
    /// entries by name instead of duplicating them.
    ImportList {
        /// Exported sheet CSVs.
        #[arg(required = true)]
        files: Vec<std::path::PathBuf>,
        /// Watcher initials mapping, e.g. `B=Baughn,N=Nero`.
        #[arg(long, default_value = "B=Baughn,N=Nero,Q=Quickshot,D=Dagger,K=Kim")]
        watchers: String,
        /// Parse and report only; submit nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(clap::Subcommand, Debug)]
enum LayoutCommand {
    /// Export all embedded defaults without overwriting existing files.
    Init { path: Option<std::path::PathBuf> },
    /// Validate the complete bundle, including embedded fallbacks.
    Check { path: Option<std::path::PathBuf> },
}

fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;
    load_dotenv();
    let cli = Cli::parse();
    if let Some(Command::LauncherPruneBuildCache {
        messages,
        target,
        started,
    }) = &cli.command
    {
        let started = std::fs::metadata(started)?.modified()?;
        match dessplay::build_cache::prune(messages, target, started) {
            Ok(count) if count > 0 => eprintln!("Removed {count} obsolete build-cache units"),
            Ok(_) => {}
            Err(message) => eprintln!("Build-cache cleanup skipped: {message}"),
        }
        return Ok(());
    }
    if let Some(Command::Layout { command }) = &cli.command {
        use dessplay::ui::layout::{LayoutBundle, default_directory};
        match command {
            LayoutCommand::Init { path } => {
                let path = path.clone().unwrap_or_else(default_directory);
                LayoutBundle::init(&path)?;
                println!(
                    "Editable defaults exported to {} (existing files kept)",
                    path.display()
                );
            }
            LayoutCommand::Check { path } => {
                let path = path.clone().unwrap_or_else(default_directory);
                let bundle = LayoutBundle::load(&path)?;
                println!("Layout valid: {} ({})", path.display(), bundle.revision);
            }
        }
        return Ok(());
    }
    let interactive = cli.command.is_none()
        && !cli.seeder
        && !cli.oracle
        && !cli.headless
        && !cli.dump
        && !cli.reset_sync
        && cli.fetch_trace.is_none();
    // The TUI owns the screen: route logs to a file there. Without
    // this, supervisory failures (a crashed thread, a wedged shutdown)
    // are completely invisible.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let log_dir = if interactive {
        dessplay::logging::log_dir()
    } else {
        None
    };
    if interactive {
        // Split logs into one file per biblical day and drop anything
        // older than a week (and the legacy unitary dessplay.log) before
        // opening today's file.
        if let Some(dir) = &log_dir {
            dessplay::logging::trim_old_logs(dir, dessplay::logging::today_biblical(), 7);
        }
        dessplay::logging::init_interactive(filter, log_dir.clone());
        tracing::info!("dessplay {} starting", env!("CARGO_PKG_VERSION"));
    } else if cli.dump || cli.reset_sync || cli.fetch_trace.is_some() {
        // `--dump` writes JSON to stdout and `--fetch-trace` writes binary
        // postcard to stdout when `--out` is omitted; keep logs on stderr so
        // stdout stays machine-parseable. `--reset-sync` prints its
        // confirmation there too.
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
    // Raise the soft fd limit to the hard limit: launchd's default soft
    // limit is 256, and librqbit alone holds up to 128 peer sockets per
    // torrent — one healthy swarm starved every other fd user ("Too many
    // open files" storms, 2026-07-09). The crate caps at macOS's
    // kern.maxfilesperproc where RLIM_INFINITY would be rejected.
    match rlimit::increase_nofile_limit(u64::MAX) {
        Ok(limit) => tracing::debug!("RLIMIT_NOFILE raised to {limit}"),
        Err(e) => tracing::warn!("could not raise RLIMIT_NOFILE: {e}"),
    }
    // Panics land in the log before the default hook prints them (the
    // terminal adapter's own hook restores the screen first).
    {
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            tracing::error!("panic: {info}");
            default_hook(info);
        }));
    }

    let args = HeadlessArgs {
        update_track_file: cli.update_track_file,
        layout_options: dessplay::ui::layout::LayoutOptions {
            directory: cli.layout_dir,
            builtin: cli.builtin_layout,
        },
        seeder: cli.seeder,
        oracle: cli.oracle,
        server: cli.server,
        username: cli.username,
        password: cli.password,
        fingerprint: cli.fingerprint,
        db_path: cli.db,
        media_roots: cli.media_root,
        cache_dir: cli.cache_dir,
        attach_mpv: cli.attach_mpv,
    };
    if cli.dump {
        if let Err(message) = run_dump(&args, &cli.section) {
            eprintln!("error: {message}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if cli.reset_sync {
        // Like `--dump`: a short synchronous one-shot, no tokio runtime.
        if let Err(message) = run_reset_sync(&args) {
            eprintln!("error: {message}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let result = if let Some(target) = cli.fetch_trace {
        runtime.block_on(run_fetch_trace(args, target, cli.since, cli.out))
    } else {
        match cli.command {
            None if interactive => runtime.block_on(run_interactive(args)),
            None => runtime.block_on(run_headless(args)),
            Some(Command::ImportList {
                files,
                watchers,
                dry_run,
            }) => runtime.block_on(run_import(args, files, watchers, dry_run)),
            Some(Command::Layout { .. } | Command::LauncherPruneBuildCache { .. }) => Ok(()),
        }
    };
    if let Err(message) = result {
        eprintln!("error: {message}");
        if let Some(dir) = &log_dir {
            eprintln!(
                "(log: {})",
                dessplay::logging::current_log_path(dir).display()
            );
        }
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use clap::CommandFactory;

    /// `--pipeline-depth` was removed with protocol v9 (the request
    /// window is a fixed latency-hider, not a throttle — per-transfer
    /// streams pace themselves); the help must not resurrect it.
    #[test]
    fn pipeline_depth_flag_is_gone() {
        let help = Cli::command().render_long_help().to_string();
        assert!(
            !help.contains("pipeline-depth"),
            "--pipeline-depth should no longer exist:\n{help}"
        );
    }
}
