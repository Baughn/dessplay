//! The UI's Elm-style message and action types.
//!
//! Components produce [`Msg`]s from input events; the dispatcher's
//! `update()` turns them into internal state changes or [`UserAction`]s
//! that leave the UI toward the actor system (ui-architecture.md).

use std::path::PathBuf;

use dessplay_core::franchise::FranchiseKey;
use dessplay_core::types::{
    AniDbSeriesId, Ed2kHash, EpisodeKey, ListEntryId, NextEpState, PlaylistEntryId,
    SeriesListEntry, SeriesPlaylistId, UserId,
};

use crate::config::Settings;

/// Messages produced by components.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// Return from local search to a stable item in its owning pane.
    SearchChosen(super::modals::pane_search::Target),
    /// A local dungeon command; the session persists it before replying.
    Roguelike(crate::roguelike_store::Command),
    // Chat
    /// Send a chat message (already stripped of /commands).
    SendChat(String),
    /// A `/command` was entered.
    Command(String),

    // Series pane
    /// Cycle Recent -> All -> The List.
    CycleSeriesMode,
    /// Toggle title/year sort (All mode).
    ToggleSeriesSort,
    /// Toggle recency/alphabetical sort (The List mode).
    ToggleListSort,
    /// Open a franchise (episode browser).
    BrowseFranchise(FranchiseKey),
    /// Edit a List entry.
    EditListEntry(ListEntryId),
    /// Open the minimal `nero_name` editor for a List entry (`n`).
    EditNeroName(ListEntryId),
    /// Enter on a List entry: for a linked entry whose franchise holds
    /// files, the episode browser (matched by component membership — the
    /// linked season is often not the franchise root, and may itself be
    /// file-less); otherwise the candidate-ranked disambiguation view
    /// for its next episode (design.md, Advancing next_ep); falls back
    /// to `EditListEntry` when nothing clears the bar. Never a silent
    /// no-op.
    BrowseListEntry(ListEntryId),
    /// Link a List entry to AniDB (opens the search modal).
    LinkListEntry(ListEntryId),

    // Users pane
    /// Mark a user Away (or clear an Away).
    ToggleAway(UserId),
    /// Mark a user NotWatching for the now-playing series (design.md
    /// #7/#13 — the "Kim tool"): attributed to us, since the target may be
    /// absent.
    SetNotWatching(UserId),

    // Playlist pane
    /// Set now-playing to this entry (for an `N == 0` series entry, bumps `N`
    /// to `1` and sets now-playing; if the series is already playing, opens
    /// the episode picker).
    PlaySelected(PlaylistEntryId),
    /// Open the episode browser pre-focused on a series entry to pick a
    /// different season, episode, or file variant without switching
    /// now-playing (`e`, or `Enter` on an already-playing series entry).
    PickSeriesEpisode(PlaylistEntryId),
    /// Adjust a series entry's evening episode count by `+1` or `-1` (`+`/`-`).
    AdjustSeriesCount {
        /// The series entry.
        id: SeriesPlaylistId,
        /// Signed step (`+1` or `-1`).
        delta: i8,
    },
    /// Context-dependent add anchored after `after`:
    /// - `Some(Series(_))` -> opens the Series Picker modal;
    /// - `Some(File(_))` with a browsable AniDB franchise -> opens the Episode
    ///   Browser pre-focused on that show/file;
    /// - `Some(File(_))` (unlinked) or `None` (`[Add File]`) -> opens the File
    ///   Browser.
    AddAfter(Option<PlaylistEntryId>),
    /// Open the searchable Series Picker modal to add a Series entry after
    /// `after` (`None` = append from `[Add Series]`).
    AddSeriesAfter(Option<PlaylistEntryId>),
    /// Series Picker modal: a franchise was chosen; open the Episode Browser
    /// in series-only add mode anchored after `after`.
    SeriesPickerChosen {
        /// The chosen AniDB-linked franchise.
        key: FranchiseKey,
        /// Insert after this playlist entry (`None` = append at the end).
        after: Option<PlaylistEntryId>,
    },
    /// Open the Nyaa search/active-import modal, anchored after this row.
    OpenNyaa(Option<PlaylistEntryId>),
    /// Episode browser (`f`, or `Enter` on an unlinked/unnumbered file): add a
    /// standalone file entry (by hash) to the playlist after `after`.
    EpisodeChosen {
        /// The chosen file's ed2k hash.
        hash: Ed2kHash,
        /// Insert after this playlist entry (`None` = append at the end).
        after: Option<PlaylistEntryId>,
    },
    /// Episode browser (`Enter` in Add mode on an AniDB-linked episode): add a
    /// series entry starting at `(series, episode, hash)` with `N = 1`.
    SeriesChosen {
        /// The chosen AniDB season.
        series: AniDbSeriesId,
        /// The chosen episode within `series`.
        episode: EpisodeKey,
        /// The chosen concrete file variant.
        hash: Ed2kHash,
        /// Insert after this playlist entry (`None` = append at the end).
        after: Option<PlaylistEntryId>,
    },
    /// Episode browser (`Enter` in Retarget mode): move an existing series
    /// entry's cursor to a different season, episode, or file variant.
    SeriesRetargeted {
        /// The series playlist entry being retargeted.
        entry_id: SeriesPlaylistId,
        /// The newly chosen AniDB season.
        series: AniDbSeriesId,
        /// The newly chosen episode (`None` for an unnumbered file).
        episode: Option<EpisodeKey>,
        /// The chosen concrete file variant.
        hash: Ed2kHash,
    },
    /// Episode browser (`w`): cycle the group watched flag for one file
    /// (a `Single`/`Child` row) or a whole episode's copies (a `Header`
    /// row) — design.md #10. The toggle direction comes from the
    /// episode's any-copy state: any copy watched -> unmark all, none
    /// watched -> mark all.
    ToggleEpisodeWatched {
        /// The copies to flip together (one entry for a single file).
        hashes: Vec<Ed2kHash>,
    },
    /// Episode browser (`w` on a *season* row, after confirmation): set
    /// the group watched flag for every known file of the season in one
    /// direction — the fast path for restoring order to a database whose
    /// history predates dessplay (proposal 2026-08-28).
    SetEpisodesWatched {
        /// Every known file of the season.
        hashes: Vec<Ed2kHash>,
        /// The value to set.
        watched: bool,
    },
    /// Reorder a playlist entry to directly follow `after` (`None`: the
    /// head) — `J`/`K` one step, or a finished mouse drag.
    MoveEntry {
        /// The entry being moved.
        id: PlaylistEntryId,
        /// The entry it now follows.
        after: Option<PlaylistEntryId>,
    },
    /// Tombstone an entry.
    RemoveEntry(PlaylistEntryId),
    /// Open the manual-mapping browser for a playlist entry (`M`).
    MapFile(Ed2kHash),
    /// Archive the selected cached file(s) into the library (`A`): one hash
    /// for a standalone file, or every downloaded cached episode queued in a
    /// series entry.
    ArchiveFiles(Vec<Ed2kHash>),
    /// Cycle this entry's series watch state (`w`): Maybe -> Watching ->
    /// NotWatching -> ...
    CycleSeriesWatch(PlaylistEntryId),

    // Modals
    /// Close the topmost modal.
    CloseModal,
    /// Open a yes/no confirmation over the current modal; `then` is
    /// dispatched (exactly as if the originating component had produced
    /// it) only if the user confirms.
    Confirm {
        /// The question, e.g. "Mark all 12 episodes of S1 watched?".
        prompt: String,
        /// What a yes dispatches.
        then: Box<Msg>,
    },
    /// Confirm modal: yes — the dispatcher closes the modal and routes
    /// the wrapped message.
    Confirmed(Box<Msg>),
    /// File browser: one or more files were chosen (Enter picks one;
    /// dragging/pasting files onto the browser can pick several) to hash +
    /// add to playlist.
    FileChosen {
        /// The chosen file paths, in order.
        paths: Vec<PathBuf>,
        /// Insert after this entry (`None` = append at the end).
        after: Option<PlaylistEntryId>,
    },
    /// File browser: the sort toggle was pressed (design.md #8).
    ToggleBrowserSort,
    /// Directory picker: a directory was chosen (settings media root).
    DirChosen(PathBuf),
    /// Settings modal wants a directory picker on top.
    OpenDirPicker,
    /// Settings modal: the "Reset synced state" action row was
    /// activated (the modal path to [`UserAction::ResetSyncedState`]).
    ResetSyncedState,
    /// "Osaka moved out" confirmed: the houseguest's home and record are
    /// wiped.
    HouseguestMovedOut,
    /// "Reset Isako's workshop" confirmed: wipe local workshop state, reset
    /// our own CRDT depot manifest, and start fresh from Day 1.
    FactoryReset,
    /// Settings modal: save these settings + media roots.
    SettingsSaved(Box<Settings>, Vec<PathBuf>),
    /// List edit modal: save this entry, plus the edited progress register
    /// (`Some` only when next_ep/available actually changed — that register
    /// is written separately so it never clobbers a concurrent auto-advance).
    ListEntrySaved(ListEntryId, Box<SeriesListEntry>, Option<Box<NextEpState>>),
    /// Nero-name modal: set (or `None` = clear) the entry's `nero_name`.
    NeroNameSaved(ListEntryId, Option<String>),
    /// AniDB search modal: run this search.
    AniDbSearchRequested(String),
    /// AniDB search modal: link the entry to this series.
    ListEntryLinked(ListEntryId, AniDbSeriesId),
    /// Mapping browser: the user picked a local file for an entry.
    FileMapped {
        /// The playlist entry being mapped.
        file: Ed2kHash,
        /// The chosen local file.
        path: PathBuf,
    },
    /// Local-copy offer modal: dismissed without picking a file (Esc).
    /// A pick goes through [`Msg::FileMapped`] like the mapping browser.
    LocalCopyOfferDismissed(Ed2kHash),
    /// Changelog modal: closed. Carries the marker recording the whole
    /// embedded changelog as seen (computed by the opener; persisting it
    /// on a full-view close too is harmless and keeps one path).
    ChangelogDismissed(crate::changelog::SeenMarker),
    /// Nyaa modal: execute the current query.
    NyaaSearchRequested(String),
    /// Nyaa modal: download the selected inspected results.
    NyaaResultsChosen {
        /// Checked single-file search results in feed order.
        results: Vec<crate::torrent::nyaa::NyaaBrowseResult>,
        /// Playlist anchor captured when search opened.
        after: Option<PlaylistEntryId>,
    },
    /// Nyaa active-import list: cancel the selected download.
    CancelNyaaImport(crate::torrent::engine::TorrentImportId),
    /// Nyaa active-import list: switch to a fresh search field.
    NewNyaaSearch,

    // Navigation / global
    /// Cycle pane focus.
    FocusNext,
    /// Cycle the subtitle mode (Off -> Intermixed -> Separate -> Off).
    CycleSubtitleMode,
    /// Quit DessPlay.
    Quit,
    /// Nothing to do (consumed internally by the component).
    None,
}

impl Msg {
    /// The variant's name, for logging. Deliberately omits payloads:
    /// `SettingsSaved` carries the password.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Msg::SearchChosen(_) => "SearchChosen",
            Msg::Roguelike(_) => "Roguelike",
            Msg::SendChat(_) => "SendChat",
            Msg::Command(_) => "Command",
            Msg::CycleSeriesMode => "CycleSeriesMode",
            Msg::ToggleSeriesSort => "ToggleSeriesSort",
            Msg::ToggleListSort => "ToggleListSort",
            Msg::BrowseFranchise(_) => "BrowseFranchise",
            Msg::EditListEntry(_) => "EditListEntry",
            Msg::EditNeroName(_) => "EditNeroName",
            Msg::NeroNameSaved(..) => "NeroNameSaved",
            Msg::BrowseListEntry(_) => "BrowseListEntry",
            Msg::LinkListEntry(_) => "LinkListEntry",
            Msg::AniDbSearchRequested(_) => "AniDbSearchRequested",
            Msg::ListEntryLinked(..) => "ListEntryLinked",
            Msg::ToggleAway(_) => "ToggleAway",
            Msg::SetNotWatching(_) => "SetNotWatching",
            Msg::PlaySelected(_) => "PlaySelected",
            Msg::PickSeriesEpisode(_) => "PickSeriesEpisode",
            Msg::AdjustSeriesCount { .. } => "AdjustSeriesCount",
            Msg::AddAfter(_) => "AddAfter",
            Msg::AddSeriesAfter(_) => "AddSeriesAfter",
            Msg::SeriesPickerChosen { .. } => "SeriesPickerChosen",
            Msg::OpenNyaa(_) => "OpenNyaa",
            Msg::EpisodeChosen { .. } => "EpisodeChosen",
            Msg::SeriesChosen { .. } => "SeriesChosen",
            Msg::SeriesRetargeted { .. } => "SeriesRetargeted",
            Msg::ToggleEpisodeWatched { .. } => "ToggleEpisodeWatched",
            Msg::SetEpisodesWatched { .. } => "SetEpisodesWatched",
            Msg::MoveEntry { .. } => "MoveEntry",
            Msg::RemoveEntry(_) => "RemoveEntry",
            Msg::MapFile(_) => "MapFile",
            Msg::ArchiveFiles(_) => "ArchiveFiles",
            Msg::CycleSeriesWatch(_) => "CycleSeriesWatch",
            Msg::FileMapped { .. } => "FileMapped",
            Msg::LocalCopyOfferDismissed(_) => "LocalCopyOfferDismissed",
            Msg::ChangelogDismissed(_) => "ChangelogDismissed",
            Msg::NyaaSearchRequested(_) => "NyaaSearchRequested",
            Msg::NyaaResultsChosen { .. } => "NyaaResultsChosen",
            Msg::CancelNyaaImport(_) => "CancelNyaaImport",
            Msg::NewNyaaSearch => "NewNyaaSearch",
            Msg::CloseModal => "CloseModal",
            Msg::Confirm { .. } => "Confirm",
            Msg::Confirmed(_) => "Confirmed",
            Msg::FileChosen { .. } => "FileChosen",
            Msg::ToggleBrowserSort => "ToggleBrowserSort",
            Msg::DirChosen(_) => "DirChosen",
            Msg::OpenDirPicker => "OpenDirPicker",
            Msg::ResetSyncedState => "ResetSyncedState",
            Msg::HouseguestMovedOut => "HouseguestMovedOut",
            Msg::FactoryReset => "FactoryReset",
            Msg::SettingsSaved(..) => "SettingsSaved",
            Msg::ListEntrySaved(..) => "ListEntrySaved",
            Msg::FocusNext => "FocusNext",
            Msg::CycleSubtitleMode => "CycleSubtitleMode",
            Msg::Quit => "Quit",
            Msg::None => "None",
        }
    }
}

/// What a file browser is being opened for. The UI sends this with
/// [`UserAction::Browse`]; the main loop echoes it back alongside the
/// library listing so the answer opens the right browser.
#[derive(Clone, Debug, PartialEq)]
pub enum BrowseRequest {
    /// The playlist-add browser (`a` on an unlinked file, or Enter/`a` on `[Add File]`).
    Add {
        /// Anchor entry; `None` = append at the end.
        after: Option<PlaylistEntryId>,
    },
    /// The manual-mapping browser (`M`).
    Map {
        /// The playlist entry being mapped.
        file: Ed2kHash,
        /// Target filename, for the edit-distance sort.
        target: String,
        /// Series key for the per-series last-used directory.
        series: Option<crate::storage::SeriesKey>,
    },
}

/// Actions leaving the UI toward the main loop / actors.
///
/// `Mutate`'s `Mutation` payload is the largest variant by a wide margin
/// (it carries whole `SeriesListEntry`/`NextEpState` values for List
/// writes) -- deliberately not boxed. These are one-at-a-time UI actions
/// dispatched at human-interaction speed, never stored in bulk, so boxing
/// would only relocate the allocation to every construction site (~60 of
/// them) for no real benefit.
#[derive(Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum UserAction {
    /// Load or advance the locally saved dungeon expedition.
    Roguelike(crate::roguelike_store::Command),
    /// Apply a state mutation through the sync actor.
    Mutate(crate::actors::sync::Mutation),
    /// Open a file browser: the UI has no storage access, so the main
    /// loop gathers the library listing (and the watched set, and the
    /// mapping browser's start directory) and answers with
    /// [`crate::ui::shell::UiInput::Browse`].
    Browse(BrowseRequest),
    /// Hash these files (blocking work) and add them to the playlist in
    /// order after the anchor.
    HashAndAdd {
        /// File paths, in insertion order (always non-empty).
        paths: Vec<PathBuf>,
        /// Anchor entry; `None` = append at the end (or front when the
        /// playlist is empty).
        after: Option<PlaylistEntryId>,
    },
    /// Add a file to the playlist by hash, using the synced file catalog
    /// for its identity (the user may not hold it locally).
    AddByHash {
        /// The file's ed2k hash.
        hash: Ed2kHash,
        /// Anchor entry; `None` = append at the end.
        after: Option<PlaylistEntryId>,
    },
    /// Search Nyaa's anime category.
    SearchNyaa {
        /// Unique local search request.
        request_id: u64,
        /// Free-form query.
        query: String,
    },
    /// Fetch an image URL posted in chat for inline display (design.md,
    /// Inline chat images). Answered with
    /// [`crate::ui::shell::UiInput::ChatImage`].
    FetchChatImage {
        /// The https image URL, as detected in the message text.
        url: String,
    },
    /// Ask the player for a still of the now-playing `file` for the
    /// houseguest's TV (phase 5c D7): written to the TV's own private
    /// screenshot slot, never commentary's, and never sent anywhere.
    /// Answered with [`crate::ui::shell::UiInput::TvPicture`].
    TvPicture {
        /// The question: its number, and the file the still must be of
        /// (held by this client).
        ask: crate::ui::tv_feed::TvAsk,
    },
    /// Start a selected single-file torrent import.
    StartNyaaImport {
        /// Local pending-import identity.
        id: crate::torrent::engine::TorrentImportId,
        /// Inspected search result.
        result: crate::torrent::nyaa::NyaaBrowseResult,
        /// Playlist anchor captured when search opened.
        after: Option<PlaylistEntryId>,
    },
    /// Cancel a pending Nyaa import.
    CancelNyaaImport {
        /// Local pending-import identity.
        id: crate::torrent::engine::TorrentImportId,
    },
    /// Persist settings + media roots.
    SaveSettings(Box<Settings>, Vec<PathBuf>),
    /// Persist local layout drag proportions independently of application settings.
    SaveLayoutSettings(super::layout::LayoutSettings),
    /// Persist the houseguest's record (local, never synced).
    SaveHouseguest(super::houseguest::Ledger),
    /// Persist the Houseguest v2 ("Isako's Workshop") state blob (local,
    /// base64-encoded postcard under SQLite KV `"factory_state"`).
    SaveFactory(String),
    /// Clear the local Houseguest v2 state blob in SQLite and reset our own
    /// `CrdtState::factory_depot` manifest to default (single-writer per user).
    ResetFactory,
    /// Publish this user's Houseguest v2 Slipstream depot manifest to
    /// `CrdtState::factory_depot` via `SyncActor` (coalesced; no immediate
    /// synchronous UI snapshot refresh).
    SyncFactoryDepot(dessplay_core::FactoryDepotManifest),
    /// Send a deflated `<= 32 KiB` Houseguest v2 diagnostic trace batch over
    /// the reliable control stream (`ServerControl::FactoryTraceBatch`).
    SendFactoryTrace(crate::factory::trace::RawTraceChunk),
    /// Ask the server for an AniDB name search (results come back as a
    /// UI input).
    AniDbSearch {
        /// The query.
        query: String,
    },
    /// Manually set a file's group watched flag (design.md #10). The
    /// server owns the watched flag (like `EofReached`), so this is sent
    /// straight to it rather than a CRDT `Mutation`.
    MarkWatched {
        /// The file.
        file: Ed2kHash,
        /// The new value.
        watched: bool,
    },
    /// Persist a manual mapping (playlist entry → local file the user
    /// picked) and resolve it.
    MapFile {
        /// The playlist entry.
        file: Ed2kHash,
        /// The chosen local file.
        path: PathBuf,
        /// Series key for remembering this directory; `None` when the
        /// entry has no metadata yet.
        series: Option<crate::storage::SeriesKey>,
    },
    /// The local-copy offer modal closed without a mapping: the session
    /// replays the deferred missing-file decision (proposal
    /// 2026-08-31-local-copy-offer).
    LocalCopyOfferDismissed {
        /// The missing now-playing file the offer was for.
        file: Ed2kHash,
    },
    /// The changelog modal closed: persist how far the user has read
    /// (the `changelog_seen` settings key — written directly, never via
    /// the whole-struct settings save, so an unrelated save can't
    /// clobber it).
    ChangelogSeen {
        /// The whole embedded changelog, as of this build.
        marker: crate::changelog::SeenMarker,
    },
    /// Archive a cached file into the library under the download root.
    Archive {
        /// The cached file.
        file: Ed2kHash,
        /// Series name for the subdirectory (from metadata).
        series_name: Option<String>,
        /// Original filename.
        filename: String,
    },
    /// Clear the local replicated sync state and restart the client
    /// (`/resync`, or the Settings → Account action row) — the manual
    /// remedy for persistent divergence (docs/sync-state.md, Manual
    /// Reset). Clear-and-re-exec: the session tears down, the sync
    /// database is cleared with the `--reset-sync` routine, and the
    /// process exec's itself; the restart's connect handshake re-adopts
    /// the server's copy. The shared state is losslessly recoverable
    /// from the server; local-only tables (watch history, hash cache,
    /// manual mappings) are untouched, and file availability re-derives
    /// from local files. Deliberately unconfirmed: both entry points
    /// are deliberate acts.
    ResetSyncedState,
    /// Post a local-only system line to the chat log (command feedback,
    /// e.g. an unknown command or a `/skip` with no series info). The
    /// main loop stamps it with the shared clock — the UI has no clock of
    /// its own.
    Notice(String),
    /// Ping absent known users on IRC (design.md #4, `/summon`). The UI
    /// has no view of live IRC channel membership, so the main loop
    /// forwards this to the IRC actor, which resolves each username to a
    /// nick and reports the outcome back as a local system line.
    Summon(Vec<UserId>),
    /// Put text on the system clipboard (chat drag-selection copy). The
    /// UI thread stays side-effect-free; the main loop owns the
    /// clipboard handle.
    CopyToClipboard(String),
    /// Quit the application.
    Quit,
}
