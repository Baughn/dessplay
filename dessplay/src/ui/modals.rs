//! Modal components: centered overlays that capture input while open
//! (ui-architecture.md, Modals). The dispatcher keeps a modal stack;
//! the background keeps rendering and the event loop keeps running.

use std::path::{Path, PathBuf};

use tuirealm::command::{Cmd, CmdResult};
use tuirealm::component::{AppComponent, Component};
use tuirealm::event::{Event, Key, NoUserEvent};
use tuirealm::props::{AttrValue, Attribute, QueryResult};
use tuirealm::ratatui::Frame;
use tuirealm::ratatui::layout::Rect;
use tuirealm::ratatui::style::{Modifier, Style};
use tuirealm::state::State;

use dessplay_core::net::AniDbSearchHit;
use dessplay_core::types::{
    AniDbSeriesId, Ed2kHash, ListEntryId, ListStatus, NextEpState, PlaylistEntryId,
    SeriesListEntry, SeriesPlaylistId,
};

use super::components::plain;

use super::msg::Msg;
use super::props::{self, EpisodeRow};
use super::theme;
#[cfg(test)]
use super::widgets::FormControl;
use super::widgets::{
    Binding, Form, FormEdit, FormEffect, FormError, FormEvent, FormModel, FormNote, FormRow,
    FormTab, KeyPattern, Keymap, LineBuffer, ListCursor, TextField,
};
use crate::config::{Settings, SubtitleMode, format_upload_limit, parse_upload_limit};

/// Like `passive_component!` but without a focus field (modals are
/// always focused while open).
macro_rules! passive_modal {
    ($ty:ty) => {
        impl Component for $ty {
            fn view(&mut self, frame: &mut Frame, area: Rect) {
                self.render(frame, area);
            }
            fn query<'a>(&'a self, _attr: Attribute) -> Option<QueryResult<'a>> {
                None
            }
            fn attr(&mut self, _attr: Attribute, _value: AttrValue) {}
            fn state(&self) -> State {
                State::None
            }
            fn perform(&mut self, _cmd: Cmd) -> CmdResult {
                CmdResult::NoChange
            }
        }
    };
}

mod image_view;
pub(crate) use image_view::ImageModal;
mod log_view;
pub use log_view::LogModal;
pub(crate) mod pane_search;
pub(crate) use pane_search::PaneSearch;
mod roguelike;
pub use roguelike::RoguelikeModal;

/// A one-line text editor for modal fields: a [`TextField`] plus the
/// modal commit protocol. Editing behavior (word motion, word kill,
/// scroll discipline) is the shared vocabulary — identical to the chat
/// input by construction.
struct FieldEditor {
    input: TextField,
}

impl FieldEditor {
    fn new(initial: &str) -> Self {
        Self {
            input: TextField::with_text(initial),
        }
    }

    fn text(&self) -> String {
        self.input.text()
    }

    /// Feed an event; `Some(committed)` when editing ends.
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<bool> {
        match plain(ev) {
            Some(Key::Enter) => return Some(true),
            Some(Key::Esc) => return Some(false),
            _ => {}
        }
        self.input.edit(ev);
        None
    }

    fn view(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        style: Style,
        depth: super::theme::ColorDepth,
    ) {
        self.input
            .render_content_styled(frame, area, true, false, style, depth);
    }
}

// ---- File browser ------------------------------------------------------

/// What the browser selects.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BrowseFor {
    /// A media file (playlist add). Carries the playlist anchor.
    File,
    /// A directory (settings media root).
    Directory,
    /// A replacement file for a missing playlist entry (manual map).
    /// Files in each directory are sorted by edit distance to the
    /// target filename (design.md, Manual File Mapping).
    Map {
        /// The playlist entry being mapped.
        file: Ed2kHash,
        /// The target filename, for the edit-distance sort.
        target: String,
    },
}

/// Distinguishes synthetic navigation rows from real filesystem entries.
enum RowKind {
    /// `[Select]` — confirm the current directory as a media root.
    Select,
    /// `..` — go up one level.
    Parent,
    /// A real file/directory at `path`.
    Entry,
    /// An informational row (e.g. the search-overflow marker); Enter
    /// does nothing.
    Note,
}

struct DirRow {
    name: String,
    path: PathBuf,
    is_dir: bool,
    kind: RowKind,
    /// The file has been watched (personally or by the group): greyed
    /// out, matching the playlist's muting.
    watched: bool,
    /// Unix millis, when known: from the library index for a search row,
    /// or a live stat for a directory-listing row. `None` for synthetic
    /// rows (`[Select]`, `..`, the overflow note) and for a real file
    /// whose mtime couldn't be determined (index miss, or a failed stat).
    /// Backs the `Newest` sort (design.md #8).
    mtime: Option<i64>,
}

/// One indexed file the browser's search spans: absolute path, its
/// display string (media-root name + relative path, e.g.
/// `Anime/Purgatory/Haibane Renmei/ep01.mkv`), its hash, and its indexed
/// mtime (unix millis) for the `Newest` sort.
struct LibraryFile {
    path: PathBuf,
    display: String,
    hash: Ed2kHash,
    mtime: i64,
}

/// A directory implied by the indexed files' ancestors, with the same
/// root-relative display form.
struct LibraryDir {
    path: PathBuf,
    display: String,
}

/// The library index slice a file browser searches: every indexed file
/// under a media root (paths outside the roots — e.g. hash-named
/// download-cache blobs — are dropped), the directories those files
/// imply, and the watched set for greying. Built once per browser open
/// from data the main loop supplies (the UI thread has no storage).
#[derive(Default)]
pub struct BrowserLibrary {
    files: Vec<LibraryFile>,
    dirs: Vec<LibraryDir>,
    /// Path → hash, to grey watched files in the directory listing too.
    by_path: std::collections::HashMap<PathBuf, Ed2kHash>,
    /// Path → indexed mtime millis, for the directory listing's `Newest`
    /// sort (design.md #8) — an already-hashed file's mtime is known
    /// without a fresh stat.
    mtime_by_path: std::collections::HashMap<PathBuf, i64>,
    watched: std::collections::BTreeSet<Ed2kHash>,
}

impl BrowserLibrary {
    /// Index `files` (path + ed2k root) against `roots`. Display strings
    /// keep the root's own name as the leading component so entries from
    /// different media roots stay distinguishable.
    pub fn new(
        roots: &[PathBuf],
        files: Vec<(PathBuf, Ed2kHash, i64)>,
        watched: std::collections::BTreeSet<Ed2kHash>,
    ) -> Self {
        fn root_label(root: &Path) -> String {
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.display().to_string())
        }
        let mut lib_files = Vec::new();
        let mut dirs: std::collections::BTreeMap<PathBuf, String> =
            std::collections::BTreeMap::new();
        let mut by_path = std::collections::HashMap::new();
        let mut mtime_by_path = std::collections::HashMap::new();
        for (path, hash, mtime) in files {
            let Some(root) = roots.iter().find(|root| path.starts_with(root)) else {
                continue;
            };
            let label = root_label(root);
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let display = format!("{label}/{}", rel.display());
            // Every ancestor directory up to (and including) the root is
            // searchable — deep hierarchies are the point of the
            // recursive search.
            for dir in path.ancestors().skip(1) {
                if !dir.starts_with(root) {
                    break;
                }
                let display = match dir.strip_prefix(root) {
                    Ok(rel) if !rel.as_os_str().is_empty() => {
                        format!("{label}/{}", rel.display())
                    }
                    _ => label.clone(),
                };
                dirs.insert(dir.to_path_buf(), display);
            }
            by_path.insert(path.clone(), hash);
            mtime_by_path.insert(path.clone(), mtime);
            lib_files.push(LibraryFile {
                path,
                display,
                hash,
                mtime,
            });
        }
        lib_files.sort_by(|a, b| {
            a.display
                .to_lowercase()
                .cmp(&b.display.to_lowercase())
                .then_with(|| a.display.cmp(&b.display))
        });
        let mut dirs: Vec<LibraryDir> = dirs
            .into_iter()
            .map(|(path, display)| LibraryDir { path, display })
            .collect();
        dirs.sort_by(|a, b| {
            a.display
                .to_lowercase()
                .cmp(&b.display.to_lowercase())
                .then_with(|| a.display.cmp(&b.display))
        });
        Self {
            files: lib_files,
            dirs,
            by_path,
            mtime_by_path,
            watched,
        }
    }

    /// A local path holding `hash` — the first indexed copy that still
    /// exists on disk. The index can hold rows for files moved or
    /// deleted behind the app's back (until the scan prunes them), and
    /// anchoring on a ghost lands the browser in the wrong directory
    /// with the cursor on nothing (2026-07-02).
    fn path_of(&self, hash: Ed2kHash) -> Option<PathBuf> {
        self.files
            .iter()
            .filter(|file| file.hash == hash)
            .map(|file| file.path.clone())
            .find(|path| path.exists())
    }

    /// The library index's mtime for `path` (millis), if it's an indexed
    /// file. `None` for a file the scan hasn't hashed yet — the
    /// directory-listing `Newest` sort falls back to a live stat then.
    fn mtime_of(&self, path: &Path) -> Option<i64> {
        self.mtime_by_path.get(path).copied()
    }

    /// Has this path's file been watched (path known to the index)?
    fn is_watched_path(&self, path: &Path) -> bool {
        self.by_path
            .get(path)
            .is_some_and(|hash| self.watched.contains(hash))
    }
}

/// Search results are capped so a one-letter query over a large library
/// doesn't build tens of thousands of rows per keystroke; the overflow
/// is announced in a trailing note row, never silently dropped.
const SEARCH_CAP: usize = 500;

/// Browse the media roots (or the whole filesystem for directory
/// selection).
pub struct FileBrowser {
    purpose: BrowseFor,
    /// Playlist anchor for file selection (`None` = append).
    pub after: Option<PlaylistEntryId>,
    roots: Vec<PathBuf>,
    /// `None` = listing the roots themselves.
    cwd: Option<PathBuf>,
    entries: Vec<DirRow>,
    cursor: ListCursor,
    /// The library index (search, greying, cursor placement).
    library: BrowserLibrary,
    /// Type-to-search filter; non-empty switches the listing to the
    /// recursive search results.
    filter: LineBuffer,
    /// Alphabetical (or, in Map purpose, edit-distance) vs newest-mtime
    /// first (design.md #8). Not applicable to the directory picker
    /// (`Directory` purpose never toggles it — no bar entry offered).
    sort: super::props::BrowserSort,
}

impl FileBrowser {
    /// Browse for a file to add to the playlist. When the anchor entry
    /// has a local copy, opens in its directory with the cursor on it —
    /// `a` is usually pressed on the just-watched episode to queue the
    /// next one, which then sits a keypress away.
    pub fn for_file(
        roots: Vec<PathBuf>,
        after: Option<PlaylistEntryId>,
        library: BrowserLibrary,
    ) -> Self {
        let mut browser = Self {
            purpose: BrowseFor::File,
            after,
            roots,
            cwd: None,
            entries: Vec::new(),
            cursor: ListCursor::default(),
            library,
            filter: LineBuffer::default(),
            sort: super::props::BrowserSort::default(),
        };
        browser.refresh();
        if let Some(anchor) = after.and_then(PlaylistEntryId::as_file) {
            match browser.library.path_of(anchor) {
                Some(path) => {
                    tracing::debug!(%anchor, path = %path.display(),
                        "add browser anchored on the entry's local copy");
                    browser.cwd = path.parent().map(Path::to_path_buf);
                    browser.refresh();
                    if let Some(index) = browser.entries.iter().position(|row| row.path == path) {
                        browser.cursor.set(index);
                    }
                }
                None => tracing::debug!(%anchor,
                    "add browser: no existing local copy for the anchor; opening at the roots"),
            }
        }
        browser
    }

    /// Browse for a replacement file to map a missing entry to. Opens
    /// at `start` (the series' last-used directory if known, else the
    /// media roots); files are ranked by edit distance to `target`.
    pub fn for_mapping(
        roots: Vec<PathBuf>,
        file: Ed2kHash,
        target: String,
        start: Option<PathBuf>,
        library: BrowserLibrary,
    ) -> Self {
        let mut browser = Self {
            purpose: BrowseFor::Map { file, target },
            after: None,
            roots,
            cwd: start.filter(|dir| dir.is_dir()),
            entries: Vec::new(),
            cursor: ListCursor::default(),
            library,
            filter: LineBuffer::default(),
            sort: super::props::BrowserSort::default(),
        };
        browser.refresh();
        browser
    }

    /// Browse for a directory (media-root picker). Starts at `$HOME`.
    /// No library index: the picker spans the whole filesystem, and its
    /// `s` binding must stay a key, so it has no type-to-search.
    pub fn for_directory() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let mut browser = Self {
            purpose: BrowseFor::Directory,
            after: None,
            roots: vec![home.clone()],
            cwd: Some(home),
            entries: Vec::new(),
            cursor: ListCursor::default(),
            library: BrowserLibrary::default(),
            filter: LineBuffer::default(),
            sort: super::props::BrowserSort::default(),
        };
        browser.refresh();
        browser
    }

    /// Seed the sort preference (design.md #8), e.g. from
    /// `Settings::file_browser_sort` when the browser opens.
    pub fn set_sort(&mut self, sort: super::props::BrowserSort) {
        if self.sort != sort {
            self.sort = sort;
            self.refresh();
        }
    }

    /// The current sort preference, for persisting a toggle back to
    /// settings.
    pub(crate) fn sort(&self) -> super::props::BrowserSort {
        self.sort
    }

    /// `Tab`: toggle Alphabetical <-> Newest and re-list. Not bound in the
    /// directory picker (it has no library index, and `Tab` there is
    /// meaningless — no sort to toggle).
    fn act_toggle_sort(&mut self) -> Option<Msg> {
        self.sort = self.sort.toggled();
        self.refresh();
        Some(Msg::ToggleBrowserSort)
    }

    /// Does this browser support type-to-search? (Everything but the
    /// directory picker.)
    fn searchable(&self) -> bool {
        !matches!(self.purpose, BrowseFor::Directory)
    }

    /// Is the recursive search active (non-empty filter)?
    fn searching(&self) -> bool {
        !self.filter.is_empty()
    }

    /// Rebuild [`Self::entries`] as the recursive search results:
    /// matching directories first (selecting one clears the search and
    /// browses it), then matching files, both as root-relative paths.
    /// Files are ordered alphabetically or (`Newest` sort) by mtime —
    /// directories always stay alphabetical, since a directory has no
    /// single meaningful mtime in the index.
    fn refresh_search(&mut self) {
        let query = super::widgets::search::Query::new(&self.filter.text());
        let mut dir_rows: Vec<DirRow> = Vec::new();
        for dir in &self.library.dirs {
            if query.score(&dir.display).is_some() {
                dir_rows.push(DirRow {
                    name: dir.display.clone(),
                    path: dir.path.clone(),
                    is_dir: true,
                    kind: RowKind::Entry,
                    watched: false,
                    mtime: None,
                });
            }
        }
        let mut file_rows: Vec<DirRow> = Vec::new();
        for file in &self.library.files {
            if query.score(&file.display).is_some() {
                file_rows.push(DirRow {
                    name: file.display.clone(),
                    path: file.path.clone(),
                    is_dir: false,
                    kind: RowKind::Entry,
                    watched: self.library.watched.contains(&file.hash),
                    mtime: Some(file.mtime),
                });
            }
        }
        if self.sort == super::props::BrowserSort::Newest {
            file_rows.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| a.name.cmp(&b.name)));
        }
        dir_rows.sort_by_cached_key(|row| query.score(&row.name));
        file_rows.sort_by_cached_key(|row| query.score(&row.name));
        let mut rows = dir_rows;
        rows.append(&mut file_rows);
        let overflow = rows.len().saturating_sub(SEARCH_CAP);
        if overflow > 0 {
            rows.truncate(SEARCH_CAP);
            rows.push(DirRow {
                name: format!("… {overflow} more — keep typing"),
                path: PathBuf::new(),
                is_dir: false,
                kind: RowKind::Note,
                watched: false,
                mtime: None,
            });
        }
        self.entries = rows;
    }

    fn refresh(&mut self) {
        self.entries.clear();
        self.cursor.reset();
        if self.searching() {
            self.refresh_search();
            return;
        }
        match &self.cwd {
            None => {
                for root in &self.roots {
                    self.entries.push(DirRow {
                        name: root.display().to_string(),
                        path: root.clone(),
                        is_dir: true,
                        kind: RowKind::Entry,
                        watched: false,
                        mtime: None,
                    });
                }
            }
            Some(dir) => {
                let mut rows: Vec<DirRow> = std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.starts_with('.') {
                            return None;
                        }
                        // Follow symlinks: `DirEntry::file_type()` reports the
                        // link itself, so a symlinked directory would otherwise
                        // look like a non-dir. No cycle worry — this lists one
                        // level, it doesn't recurse. The followed metadata (when
                        // we already fetched it for a symlink) also backs mtime
                        // below, so a symlinked file only costs one extra stat.
                        let file_type = entry.file_type().ok()?;
                        let path = entry.path();
                        let followed_meta = file_type
                            .is_symlink()
                            .then(|| std::fs::metadata(&path).ok())
                            .flatten();
                        let is_dir = followed_meta
                            .as_ref()
                            .map(|m| m.is_dir())
                            .unwrap_or_else(|| file_type.is_dir());
                        if matches!(self.purpose, BrowseFor::Directory) && !is_dir {
                            return None;
                        }
                        let watched = self.library.is_watched_path(&path);
                        // "mtime from the library index" (design.md #8) for
                        // an already-hashed file, else a live stat — the
                        // read_dir entry already gives us a cheap one for
                        // the common non-symlink case, so a freshly landed,
                        // not-yet-indexed file still sorts correctly.
                        let mtime = self.library.mtime_of(&path).or_else(|| {
                            followed_meta
                                .or_else(|| entry.metadata().ok())
                                .and_then(|m| m.modified().ok())
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| d.as_millis() as i64)
                        });
                        Some(DirRow {
                            name,
                            path,
                            is_dir,
                            kind: RowKind::Entry,
                            watched,
                            mtime,
                        })
                    })
                    .collect();
                // Directories first, then by name — except in mapping mode
                // (edit distance to the target) or the `Newest` sort
                // (mtime), which override that default file ordering.
                if self.sort == super::props::BrowserSort::Newest {
                    rows.sort_by(|a, b| {
                        b.is_dir.cmp(&a.is_dir).then_with(|| {
                            if a.is_dir {
                                a.name.cmp(&b.name)
                            } else {
                                b.mtime.cmp(&a.mtime).then_with(|| a.name.cmp(&b.name))
                            }
                        })
                    });
                } else {
                    match &self.purpose {
                        BrowseFor::Map { target, .. } => {
                            let target = target.clone();
                            rows.sort_by(|a, b| {
                                b.is_dir.cmp(&a.is_dir).then_with(|| {
                                    if a.is_dir {
                                        a.name.cmp(&b.name)
                                    } else {
                                        strsim::levenshtein(&a.name, &target)
                                            .cmp(&strsim::levenshtein(&b.name, &target))
                                            .then_with(|| a.name.cmp(&b.name))
                                    }
                                })
                            });
                        }
                        _ => {
                            rows.sort_by(|a, b| {
                                b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name))
                            });
                        }
                    }
                }
                // In the media-root picker, surface "confirm this
                // directory" and "go up" as selectable rows at the top, so
                // they're discoverable beyond the bare `s` / Backspace keys.
                if matches!(self.purpose, BrowseFor::Directory) {
                    rows.insert(
                        0,
                        DirRow {
                            name: "..".to_string(),
                            path: dir.clone(),
                            is_dir: true,
                            kind: RowKind::Parent,
                            watched: false,
                            mtime: None,
                        },
                    );
                    rows.insert(
                        0,
                        DirRow {
                            name: "[Select]".to_string(),
                            path: dir.clone(),
                            is_dir: false,
                            kind: RowKind::Select,
                            watched: false,
                            mtime: None,
                        },
                    );
                }
                self.entries = rows;
            }
        }
    }

    fn ascend(&mut self) -> bool {
        match self.cwd.take() {
            None => false,
            Some(dir) => {
                if matches!(self.purpose, BrowseFor::Directory) {
                    // The media-root picker spans the whole filesystem: walk
                    // up to the real parent (so directories outside $HOME are
                    // reachable), stopping only at the filesystem root.
                    self.cwd = Some(dir.parent().map(Path::to_path_buf).unwrap_or(dir));
                } else if !self.roots.contains(&dir)
                    && let Some(parent) = dir.parent()
                {
                    // File/map browsers are confined to the media roots: leaving
                    // a root returns to the roots listing.
                    self.cwd = Some(parent.to_path_buf());
                }
                self.refresh();
                true
            }
        }
    }

    /// The active keymap (per purpose — labels differ, and `s` exists
    /// only in the directory picker), with a dedicated one while the
    /// search filter has text (Esc must clear, not close; Backspace must
    /// delete, not ascend).
    fn keymap(&self) -> &'static Keymap<FileBrowser, Msg> {
        if self.searching() {
            return &BROWSER_SEARCH_KEYMAP;
        }
        match self.purpose {
            BrowseFor::File => &BROWSER_FILE_KEYMAP,
            BrowseFor::Map { .. } => &BROWSER_MAP_KEYMAP,
            BrowseFor::Directory => &BROWSER_DIR_KEYMAP,
        }
    }

    /// Keys for the keybinding bar: derived from the active keymap, plus
    /// the structural type-to-search entry where the editor fall-through
    /// exists.
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        let mut items = if self.searchable() {
            vec![("type", "Search")]
        } else {
            Vec::new()
        };
        items.extend(self.keymap().bar());
        items
    }

    /// Enter: open a directory, act on a synthetic row, or choose a file.
    /// Opening a directory from search results clears the search — the
    /// user has navigated somewhere.
    fn act_enter(&mut self) -> Option<Msg> {
        let row = self.entries.get(self.cursor.visible_index()?)?;
        match row.kind {
            RowKind::Select => return self.cwd.clone().map(Msg::DirChosen),
            RowKind::Parent => {
                self.ascend();
                return Some(Msg::None);
            }
            RowKind::Note => return Some(Msg::None),
            RowKind::Entry => {}
        }
        if row.is_dir {
            self.cwd = Some(row.path.clone());
            self.filter.clear();
            self.refresh();
            return Some(Msg::None);
        }
        match &self.purpose {
            BrowseFor::Map { file, .. } => Some(Msg::FileMapped {
                file: *file,
                path: row.path.clone(),
            }),
            _ => Some(Msg::FileChosen {
                paths: vec![row.path.clone()],
                after: self.after,
            }),
        }
    }

    /// `s` (directory picker): confirm the current directory.
    fn act_select_here(&mut self) -> Option<Msg> {
        self.cwd.clone().map(Msg::DirChosen)
    }

    /// Backspace: up one level; from the roots listing, close.
    fn act_up(&mut self) -> Option<Msg> {
        if self.ascend() {
            Some(Msg::None)
        } else {
            Some(Msg::CloseModal)
        }
    }

    fn act_close(&mut self) -> Option<Msg> {
        Some(Msg::CloseModal)
    }

    /// Esc while searching: clear the search, back to the listing.
    fn act_search_clear(&mut self) -> Option<Msg> {
        self.filter.clear();
        self.refresh();
        Some(Msg::None)
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }
    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        use super::layout::{Presentation, PresentedRow, RichSpan};
        let title = if self.searching() {
            match &self.purpose {
                BrowseFor::File => "Add file".to_string(),
                BrowseFor::Directory => "Pick directory".to_string(),
                BrowseFor::Map { target, .. } => format!("Map “{target}”"),
            }
        } else {
            match (&self.cwd, &self.purpose) {
                (None, _) => "Media roots".to_string(),
                (Some(dir), BrowseFor::File) => format!("Add file — {}", dir.display()),
                (Some(dir), BrowseFor::Directory) => format!("Pick directory — {}", dir.display()),
                (Some(dir), BrowseFor::Map { target, .. }) => {
                    format!("Map “{target}” — {}", dir.display())
                }
            }
        };
        let data = Presentation::default()
            .text("title", title)
            .text("filter-label", "  /")
            .boolean("filter-visible", self.searching())
            .rich(
                "filter",
                self.filter
                    .cursor_spans()
                    .into_iter()
                    .map(|span| RichSpan {
                        text: span.content.into_owned(),
                        style: span.style,
                        ..Default::default()
                    })
                    .collect(),
            );
        let Ok(scene) = renderer.arrange("file-browser", area, &data) else {
            return;
        };
        let rows: Vec<_> = self
            .entries
            .iter()
            .map(|row| {
                let (kind, entry, style) = match row.kind {
                    RowKind::Select => ("select", false, Style::default()),
                    RowKind::Parent => ("parent", false, Style::default()),
                    RowKind::Note => ("note", false, theme::dim()),
                    RowKind::Entry => (
                        "entry",
                        true,
                        if row.is_dir {
                            theme::directory()
                        } else if row.watched {
                            theme::tone_style(props::Tone::Muted)
                        } else {
                            Style::default()
                        },
                    ),
                };
                PresentedRow {
                    key: format!("{kind}/{:?}", row.path),
                    data: Presentation::default()
                        .boolean("entry", entry)
                        .text("marker", if row.is_dir { "▸" } else { "" })
                        .text("name", &row.name)
                        .style("marker", style)
                        .style("name", style),
                    gap_after: false,
                }
            })
            .collect();
        let mut body_visible = false;
        scene.paint_with_slots(frame, |name, frame, area, style| {
            if name == "body" {
                body_visible = true;
                let _ = renderer.paint_cursor_collection(
                    frame,
                    area,
                    "file-row",
                    &rows,
                    &mut self.cursor,
                    rows.len(),
                    style,
                );
            }
        });
        if !body_visible {
            self.cursor.hide_all(rows.len());
        }
    }
}

passive_modal!(FileBrowser);

impl AppComponent<Msg, NoUserEvent> for FileBrowser {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        // Drag-and-drop (bracketed paste) onto the Map or Add File browser:
        // accept existing regular file paths even when they live outside
        // every media root, falling through to type-to-search for ordinary
        // text pastes.
        if let Event::Paste(text) = ev {
            match &self.purpose {
                BrowseFor::Map { file, .. } => {
                    if let Some(paths) = super::app::pasted_file_paths(text) {
                        return match <[PathBuf; 1]>::try_from(paths) {
                            Ok([path]) => Some(Msg::FileMapped { file: *file, path }),
                            Err(paths) => {
                                tracing::debug!(
                                    count = paths.len(),
                                    "map browser: ignoring multi-file paste"
                                );
                                Some(Msg::None)
                            }
                        };
                    }
                }
                BrowseFor::File => {
                    if let Some(paths) = super::app::pasted_file_paths(text) {
                        return Some(Msg::FileChosen {
                            paths,
                            after: self.after,
                        });
                    }
                }
                BrowseFor::Directory => {}
            }
        }
        if let Some(key) = plain(ev)
            && self.cursor.nav(key, self.entries.len())
        {
            return Some(Msg::None);
        }
        if let Some(msg) = self.keymap().dispatch(self, ev) {
            return Some(msg);
        }
        // Type-to-search fall-through: any editing key feeds the filter
        // (never in the directory picker — `s` is a binding there, and
        // the whole-filesystem tree has no index to search).
        if self.searchable() {
            let before = self.filter.text();
            if self.filter.edit(ev) {
                if self.filter.text() != before {
                    self.refresh();
                }
                return Some(Msg::None);
            }
        }
        None
    }
}

/// Playlist-add browser bindings. `Tab` toggles the sort (design.md #8) —
/// safe here: it's never consumed by type-to-search (the filter editor
/// only reacts to `Char`/word-motion/Backspace/Delete/arrows/Home/End),
/// and outside a modal `Tab` is the global focus-cycle key, but a modal
/// always intercepts input before that global handler ever sees it.
static BROWSER_FILE_KEYMAP: Keymap<FileBrowser, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Open/Add")),
        action: FileBrowser::act_enter,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Backspace),
        bar: Some(("Bksp", "Up")),
        action: FileBrowser::act_up,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Cancel")),
        action: FileBrowser::act_close,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Tab),
        bar: Some(("Tab", "Sort")),
        action: FileBrowser::act_toggle_sort,
    },
]);

/// Manual-mapping browser bindings (same keys, mapping labels).
static BROWSER_MAP_KEYMAP: Keymap<FileBrowser, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Open/Map")),
        action: FileBrowser::act_enter,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Backspace),
        bar: Some(("Bksp", "Up")),
        action: FileBrowser::act_up,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Cancel")),
        action: FileBrowser::act_close,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Tab),
        bar: Some(("Tab", "Sort")),
        action: FileBrowser::act_toggle_sort,
    },
]);

/// Bindings while the recursive search has text (File and Map browsers):
/// Esc clears the search instead of closing, and Backspace is left to
/// the filter editor (delete a character) instead of ascending. `Tab`
/// keeps working mid-search — see [`BROWSER_FILE_KEYMAP`].
static BROWSER_SEARCH_KEYMAP: Keymap<FileBrowser, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Open")),
        action: FileBrowser::act_enter,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Clear")),
        action: FileBrowser::act_search_clear,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Tab),
        bar: Some(("Tab", "Sort")),
        action: FileBrowser::act_toggle_sort,
    },
]);

/// Directory-picker bindings: adds `s` ("select here").
static BROWSER_DIR_KEYMAP: Keymap<FileBrowser, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Open")),
        action: FileBrowser::act_enter,
    },
    Binding {
        pattern: KeyPattern::Char('s'),
        bar: Some(("s", "Select here")),
        action: FileBrowser::act_select_here,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Backspace),
        bar: Some(("Bksp", "Up")),
        action: FileBrowser::act_up,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Cancel")),
        action: FileBrowser::act_close,
    },
]);

// ---- Settings ----------------------------------------------------------

/// The six settings tabs, in keyboard-navigation order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsCategory {
    Account,
    Playback,
    Files,
    Irc,
    Commentary,
    Houseguest,
}

impl SettingsCategory {
    const ALL: [Self; 6] = [
        Self::Account,
        Self::Playback,
        Self::Files,
        Self::Irc,
        Self::Commentary,
        Self::Houseguest,
    ];

    fn index(self) -> usize {
        match self {
            Self::Account => 0,
            Self::Playback => 1,
            Self::Files => 2,
            Self::Irc => 3,
            Self::Commentary => 4,
            Self::Houseguest => 5,
        }
    }

    fn caption(self) -> &'static str {
        match self {
            Self::Account => "Account",
            Self::Playback => "Playback",
            Self::Files => "Files",
            Self::Irc => "IRC",
            Self::Commentary => "AI",
            Self::Houseguest => "Houseguest",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Account => "Account & connection",
            Self::Playback => "Playback & display",
            Self::Files => "Files & transfers",
            Self::Irc => "IRC bridge",
            Self::Commentary => "AI commentary",
            Self::Houseguest => "Houseguest",
        }
    }

    fn step(self, right: bool) -> Self {
        let index = self.index();
        let target = if right {
            (index + 1) % Self::ALL.len()
        } else {
            index.checked_sub(1).unwrap_or(Self::ALL.len() - 1)
        };
        Self::ALL[target]
    }
}

/// Stable identity of a settings control. Paths are unique within the draft,
/// so a media root keeps its identity while it is reordered.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SettingId {
    Username,
    Server,
    Password,
    ReadyOnStartup,
    UpdateTrack,
    Player,
    SubtitleMode,
    SubtitleSpeakerNames,
    SubtitleSpeakerColors,
    SubtitleSpeakerOverflow,
    MarqueeMode,
    ChatImages,
    RoguelikeEffects,
    HouseguestMode,
    Houseguest,
    HouseguestResident,
    HouseguestMovedOut,
    FactoryReset,
    MediaRoot(PathBuf),
    AddMediaRoot,
    ResetSyncedState,
    CacheRetention,
    AutoDownload,
    ArchiveSubdirectory,
    AutoArchive,
    TorrentEnabled,
    UploadLimit,
    IrcEnabled,
    IrcServer,
    IrcTls,
    IrcChannel,
    AnthropicToken,
    CommentaryInterval,
}

/// First-run and later settings editing: a [`Form`] over the working
/// settings and media roots. All form behavior (cursor, editor, save
/// keys) is the shared widget; this file only declares the rows.
pub struct SettingsModal {
    form: Form<SettingsForm>,
    selections: [Option<SettingId>; SettingsCategory::ALL.len()],
}

/// The settings form model: working copies, committed on save.
struct SettingsForm {
    /// The working copy.
    pub settings: Settings,
    /// Working media roots (position 0 is the download target).
    pub roots: Vec<PathBuf>,
    category: SettingsCategory,
}

impl SettingsModal {
    /// Open with current values.
    pub fn new(settings: Settings, roots: Vec<PathBuf>) -> Self {
        Self {
            form: Form::new(SettingsForm {
                settings,
                roots,
                category: SettingsCategory::Account,
            }),
            selections: std::array::from_fn(|_| None),
        }
    }

    /// A directory was picked for a new media root.
    pub fn add_root(&mut self, root: PathBuf) {
        if !self.form.model.roots.contains(&root) {
            self.form.model.roots.push(root);
        }
    }

    /// Keys for the keybinding bar (derived from the Form).
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        let mut bar = self.form.bar();
        bar.insert(0, ("←→", "Category"));
        if matches!(self.form.selected_row(), Some(SettingId::MediaRoot(_))) {
            bar.insert(2, ("d", "Remove"));
            bar.insert(3, ("J/K", "Reorder"));
        }
        bar
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        self.form.render(frame, area);
    }

    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        self.form.render_layout(frame, area, renderer);
    }

    /// The one modal that takes the mouse (design.md, Mouse support): a
    /// left press selects the row under the pointer, and dragging a
    /// media root reorders it. Everything else is ignored.
    pub(crate) fn mouse(&mut self, mouse: tuirealm::event::MouseEvent) {
        use tuirealm::event::{MouseButton, MouseEventKind};
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.form.mouse_down(mouse.column, mouse.row)
            }
            MouseEventKind::Drag(MouseButton::Left) => self.form.mouse_drag(mouse.row),
            MouseEventKind::Up(MouseButton::Left) => self.form.mouse_up(),
            _ => {}
        }
    }

    /// Drop a held drag (another modal covered this one).
    pub(crate) fn cancel_drag(&mut self) {
        self.form.cancel_drag();
    }

    fn switch_category(&mut self, right: bool) {
        let current = self.form.model.category;
        self.selections[current.index()] = self.form.selected_row();
        let next = current.step(right);
        self.form.model.category = next;
        if let Some(id) = self.selections[next.index()].clone()
            && self.form.select_row(&id)
        {
            return;
        }
        if let Some(id) = self.form.model.rows().first().map(|row| row.id.clone()) {
            self.form.select_row(&id);
        } else {
            self.form.select_save();
        }
    }
}

impl SettingsForm {
    /// Required values still missing, with their owning category, in Save-hint
    /// order. This single list drives both tab markers and the save gate.
    fn missing_requirements(&self) -> Vec<(SettingsCategory, &'static str)> {
        let mut missing = Vec::new();
        if self.settings.username.is_none() {
            missing.push((SettingsCategory::Account, "a username"));
        }
        if self.settings.password.is_none() {
            missing.push((SettingsCategory::Account, "a password"));
        }
        if self.roots.is_empty() {
            missing.push((SettingsCategory::Files, "a media root"));
        }
        missing
    }

    /// Essentials still missing for a save, in display order.
    #[cfg(test)]
    fn missing_essentials(&self) -> Vec<&'static str> {
        self.missing_requirements()
            .into_iter()
            .map(|(_, label)| label)
            .collect()
    }

    /// Can the current working copy be saved? (username, password, ≥1 root)
    #[cfg(test)]
    fn can_save(&self) -> bool {
        self.missing_requirements().is_empty()
    }

    fn category_missing(&self, category: SettingsCategory) -> bool {
        self.missing_requirements()
            .iter()
            .any(|(owner, _)| *owner == category)
    }

    fn text_required(value: String, label: &str) -> Result<String, FormError> {
        let value = value.trim().to_string();
        if value.is_empty() {
            Err(FormError::Validation(format!("{label} is required")))
        } else {
            Ok(value)
        }
    }

    fn account_rows(&self) -> Vec<FormRow<SettingId>> {
        vec![
            FormRow::text(
                SettingId::Username,
                "Username",
                self.settings.username.clone().unwrap_or_default(),
            ),
            FormRow::text(SettingId::Server, "Server", self.settings.server.clone())
                .annotated("next launch", theme::dim()),
            FormRow::secret(
                SettingId::Password,
                "Password",
                self.settings.password.clone().unwrap_or_default(),
            )
            .annotated("next launch", theme::dim()),
            FormRow::toggle(
                SettingId::ReadyOnStartup,
                "Ready on startup",
                self.settings.ready_on_startup,
            )
            .annotated("next launch", theme::dim())
            .with_gap_after(),
            {
                let row = FormRow::choice(
                    SettingId::UpdateTrack,
                    "Update track",
                    self.settings
                        .launcher_track
                        .as_ref()
                        .map(|launcher| launcher.track)
                        .unwrap_or_default()
                        .label(),
                );
                if self.settings.launcher_track.is_some() {
                    row.annotated("next launcher run", theme::dim())
                } else {
                    row.styled(theme::dim())
                        .annotated("requires installed launcher", theme::dim())
                }
            },
            // The modal path to `/resync` (docs/sync-state.md,
            // Divergence Alarm): applies immediately, no confirm —
            // activating the row is the deliberate act, and the state
            // is losslessly recoverable from the server.
            FormRow::action(SettingId::ResetSyncedState, "Reset synced state")
                .annotated("discard + re-adopt from server", theme::dim()),
        ]
    }

    fn playback_rows(&self) -> Vec<FormRow<SettingId>> {
        let speaker_names_row = FormRow::toggle(
            SettingId::SubtitleSpeakerNames,
            "Speaker names",
            self.settings.subtitle_speaker_names,
        );
        let speaker_row = FormRow::toggle(
            SettingId::SubtitleSpeakerColors,
            "Speaker colors",
            self.settings.subtitle_speaker_colors,
        );
        let overflow_row = FormRow::choice(
            SettingId::SubtitleSpeakerOverflow,
            "Color overflow",
            self.settings.subtitle_speaker_overflow.label(),
        )
        .annotated("limited-color terminals only", theme::dim());
        let speaker_colors_active = self.settings.subtitle_mode == SubtitleMode::SeparatePane;
        vec![
            FormRow::choice(SettingId::Player, "Player", self.settings.player.label())
                .styled(theme::dim())
                .annotated("WIP — not applied", theme::dim()),
            FormRow::choice(
                SettingId::SubtitleMode,
                "Subtitle display",
                self.settings.subtitle_mode.label(),
            ),
            if self.settings.subtitle_mode == SubtitleMode::Off {
                speaker_names_row
                    .styled(theme::dim())
                    .annotated("subtitles are off", theme::dim())
            } else {
                speaker_names_row
            },
            if speaker_colors_active {
                speaker_row
            } else {
                speaker_row
                    .styled(theme::dim())
                    .annotated("separate pane only", theme::dim())
            },
            if speaker_colors_active && self.settings.subtitle_speaker_colors {
                overflow_row
            } else {
                overflow_row.styled(theme::dim())
            },
            FormRow::choice(
                SettingId::MarqueeMode,
                "Commentary marquee",
                self.settings.marquee_mode.label(),
            ),
            FormRow::toggle(
                SettingId::ChatImages,
                "Inline chat images",
                self.settings.chat_images,
            ),
            FormRow::choice(
                SettingId::RoguelikeEffects,
                "Dungeon injury effects",
                self.settings.roguelike_effects.label(),
            ),
        ]
    }

    fn houseguest_rows(&self) -> Vec<FormRow<SettingId>> {
        let classic = self.settings.houseguest_mode.is_classic();
        let visits = FormRow::choice(
            SettingId::Houseguest,
            "Visits",
            self.settings.houseguest.label(),
        );
        let resident = FormRow::toggle(
            SettingId::HouseguestResident,
            "Resident",
            self.settings.houseguest_resident,
        )
        .annotated("stays through playback and typing", theme::dim());
        let moved_out = FormRow::action(SettingId::HouseguestMovedOut, "Osaka moved out");
        let factory_reset = FormRow::action(SettingId::FactoryReset, "Reset Isako's workshop");
        let is_factory = self.settings.houseguest_mode.is_factory();
        vec![
            FormRow::choice(
                SettingId::HouseguestMode,
                "Mode",
                self.settings.houseguest_mode.label(),
            ),
            if classic {
                visits
            } else {
                visits
                    .styled(theme::dim())
                    .annotated("Osaka only", theme::dim())
            },
            if classic && self.settings.houseguest != crate::config::Houseguest::Off {
                resident
            } else {
                resident.styled(theme::dim())
            },
            if classic {
                moved_out
            } else {
                moved_out.styled(theme::dim())
            },
            if is_factory {
                factory_reset
            } else {
                factory_reset.styled(theme::dim())
            },
        ]
    }

    fn files_rows(&self) -> Vec<FormRow<SettingId>> {
        let mut rows = Vec::with_capacity(self.roots.len() + 6);
        for (index, root) in self.roots.iter().enumerate() {
            let row = FormRow::read_only(
                SettingId::MediaRoot(root.clone()),
                "Media root",
                root.display().to_string(),
            )
            .preserving_value_end();
            rows.push(if index == 0 {
                row.annotated(
                    "download target",
                    theme::tone_style(super::props::Tone::Transfer),
                )
            } else {
                row
            });
        }
        rows.push(FormRow::action(SettingId::AddMediaRoot, "Add media root").with_gap_after());
        rows.extend([
            FormRow::choice(
                SettingId::CacheRetention,
                "Cache retention",
                self.settings.cache_retention.label(),
            ),
            FormRow::toggle(
                SettingId::AutoDownload,
                "Auto-download",
                self.settings.auto_download,
            ),
            FormRow::toggle(
                SettingId::ArchiveSubdirectory,
                "Archive subdirectory",
                self.settings.archive_subdirectory,
            ),
            FormRow::toggle(
                SettingId::AutoArchive,
                "Auto-archive watched",
                self.settings.auto_archive,
            ),
            FormRow::toggle(
                SettingId::TorrentEnabled,
                "BitTorrent downloads",
                self.settings.torrent_enabled,
            )
            .annotated("off: immediate · on: next launch", theme::dim()),
            FormRow::text(
                SettingId::UploadLimit,
                "Upload limit",
                format_upload_limit(self.settings.upload_limit),
            )
            .annotated("next launch", theme::dim()),
        ]);
        rows
    }

    fn irc_rows(&self) -> Vec<FormRow<SettingId>> {
        let dormant = (!self.settings.irc_enabled).then_some(theme::dim());
        let style = |row: FormRow<SettingId>| match dormant {
            Some(style) => row.styled(style),
            None => row,
        };
        vec![
            FormRow::toggle(
                SettingId::IrcEnabled,
                "IRC bridge",
                self.settings.irc_enabled,
            )
            .annotated("reconnects IRC", theme::dim()),
            style(
                FormRow::text(
                    SettingId::IrcServer,
                    "IRC server",
                    self.settings.irc_server.clone(),
                )
                .annotated("reconnects IRC", theme::dim()),
            ),
            style(
                FormRow::toggle(SettingId::IrcTls, "IRC TLS", self.settings.irc_tls)
                    .annotated("reconnects IRC", theme::dim()),
            ),
            style(
                FormRow::text(
                    SettingId::IrcChannel,
                    "IRC channel",
                    self.settings.irc_channel.clone(),
                )
                .annotated("reconnects IRC", theme::dim()),
            ),
        ]
    }

    fn commentary_rows(&self) -> Vec<FormRow<SettingId>> {
        let enabled = self.settings.anthropic_token.is_some();
        let interval_row = FormRow::choice(
            SettingId::CommentaryInterval,
            "Comment interval",
            self.settings.commentary_interval.label(),
        );
        vec![
            FormRow::secret(
                SettingId::AnthropicToken,
                "Anthropic API token",
                self.settings.anthropic_token.clone().unwrap_or_default(),
            )
            .annotated("Baughn only", theme::dim()),
            if enabled {
                interval_row
            } else {
                interval_row
                    .styled(theme::dim())
                    .annotated("needs a token", theme::dim())
            },
        ]
    }
}

impl FormModel for SettingsForm {
    type RowId = SettingId;
    type Out = Msg;

    fn movable(&self, id: &SettingId) -> bool {
        matches!(id, SettingId::MediaRoot(_))
    }

    fn move_row(&mut self, id: &SettingId, after: Option<&SettingId>) {
        let SettingId::MediaRoot(path) = id else {
            return;
        };
        let Some(from) = self.roots.iter().position(|root| root == path) else {
            return;
        };
        let root = self.roots.remove(from);
        let to = match after {
            Some(SettingId::MediaRoot(anchor)) => self
                .roots
                .iter()
                .position(|root| root == anchor)
                .map_or(from, |index| index + 1),
            _ => 0,
        };
        self.roots.insert(to, root);
    }

    fn title(&self) -> String {
        format!("Settings — {}", self.category.title())
    }

    fn rows(&self) -> Vec<FormRow<SettingId>> {
        match self.category {
            SettingsCategory::Account => self.account_rows(),
            SettingsCategory::Playback => self.playback_rows(),
            SettingsCategory::Files => self.files_rows(),
            SettingsCategory::Irc => self.irc_rows(),
            SettingsCategory::Commentary => self.commentary_rows(),
            SettingsCategory::Houseguest => self.houseguest_rows(),
        }
    }

    fn apply(&mut self, id: &SettingId, edit: FormEdit) -> Result<FormEffect<Msg>, FormError> {
        match (id, edit) {
            (SettingId::Username, FormEdit::SetText(value)) => {
                self.settings.username = Some(Self::text_required(value, "username")?);
            }
            (SettingId::Server, FormEdit::SetText(value)) => {
                self.settings.server = Self::text_required(value, "server")?;
            }
            (SettingId::Password, FormEdit::SetText(value)) => {
                self.settings.password = Some(Self::text_required(value, "password")?);
            }
            (SettingId::ReadyOnStartup, FormEdit::SetBool(value)) => {
                self.settings.ready_on_startup = value;
            }
            (SettingId::Player, FormEdit::Cycle) => {
                self.settings.player = self.settings.player.next();
            }
            (SettingId::SubtitleMode, FormEdit::Cycle) => {
                self.settings.subtitle_mode = self.settings.subtitle_mode.next();
            }
            (SettingId::UpdateTrack, FormEdit::Cycle) => {
                if let Some(launcher) = &mut self.settings.launcher_track {
                    launcher.track = launcher.track.next();
                }
            }
            (SettingId::SubtitleSpeakerNames, FormEdit::SetBool(value)) => {
                self.settings.subtitle_speaker_names = value;
            }
            (SettingId::SubtitleSpeakerColors, FormEdit::SetBool(value)) => {
                self.settings.subtitle_speaker_colors = value;
            }
            (SettingId::SubtitleSpeakerOverflow, FormEdit::Cycle) => {
                self.settings.subtitle_speaker_overflow =
                    self.settings.subtitle_speaker_overflow.next();
            }
            (SettingId::RoguelikeEffects, FormEdit::Cycle) => {
                self.settings.roguelike_effects = self.settings.roguelike_effects.next();
            }
            (SettingId::HouseguestMode, FormEdit::Cycle) => {
                self.settings.houseguest_mode = self.settings.houseguest_mode.next();
            }
            (SettingId::Houseguest, FormEdit::Cycle) => {
                self.settings.houseguest = self.settings.houseguest.next();
            }
            (SettingId::HouseguestResident, FormEdit::SetBool(value)) => {
                self.settings.houseguest_resident = value;
            }
            (SettingId::MarqueeMode, FormEdit::Cycle) => {
                self.settings.marquee_mode = self.settings.marquee_mode.next();
            }
            (SettingId::ChatImages, FormEdit::SetBool(value)) => {
                self.settings.chat_images = value;
            }
            (SettingId::AddMediaRoot, FormEdit::Activate) => {
                return Ok(FormEffect::Out(Msg::OpenDirPicker));
            }
            (SettingId::HouseguestMovedOut, FormEdit::Activate) => {
                return Ok(FormEffect::Out(Msg::Confirm {
                    prompt: "Osaka moves out: her room and everything she owns go with her. Sure?"
                        .into(),
                    then: Box::new(Msg::HouseguestMovedOut),
                }));
            }
            (SettingId::FactoryReset, FormEdit::Activate) => {
                return Ok(FormEffect::Out(Msg::Confirm {
                    prompt: "Reset Isako's workshop: her machines, timber grove, Living Space, and depot progress start over from Day 1. Sure?"
                        .into(),
                    then: Box::new(Msg::FactoryReset),
                }));
            }
            (SettingId::ResetSyncedState, FormEdit::Activate) => {
                return Ok(FormEffect::Out(Msg::ResetSyncedState));
            }
            (SettingId::CacheRetention, FormEdit::Cycle) => {
                self.settings.cache_retention = self.settings.cache_retention.next();
            }
            (SettingId::AutoDownload, FormEdit::SetBool(value)) => {
                self.settings.auto_download = value;
            }
            (SettingId::ArchiveSubdirectory, FormEdit::SetBool(value)) => {
                self.settings.archive_subdirectory = value;
            }
            (SettingId::AutoArchive, FormEdit::SetBool(value)) => {
                self.settings.auto_archive = value;
            }
            (SettingId::TorrentEnabled, FormEdit::SetBool(value)) => {
                self.settings.torrent_enabled = value;
            }
            (SettingId::UploadLimit, FormEdit::SetText(value)) => {
                self.settings.upload_limit =
                    parse_upload_limit(&value).map_err(FormError::Validation)?;
            }
            (SettingId::IrcEnabled, FormEdit::SetBool(value)) => {
                self.settings.irc_enabled = value;
            }
            (SettingId::IrcServer, FormEdit::SetText(value)) => {
                self.settings.irc_server = Self::text_required(value, "IRC server")?;
            }
            (SettingId::IrcTls, FormEdit::SetBool(value)) => {
                self.settings.irc_tls = value;
            }
            (SettingId::IrcChannel, FormEdit::SetText(value)) => {
                self.settings.irc_channel = Self::text_required(value, "IRC channel")?;
            }
            (SettingId::AnthropicToken, FormEdit::SetText(value)) => {
                // Optional: an empty edit clears the token (and disables
                // the engine), unlike the required text fields.
                let value = value.trim().to_string();
                self.settings.anthropic_token = (!value.is_empty()).then_some(value);
            }
            (SettingId::CommentaryInterval, FormEdit::Cycle) => {
                self.settings.commentary_interval = self.settings.commentary_interval.next();
            }
            (SettingId::MediaRoot(path), FormEdit::Command(c @ ('j' | 'J' | 'k' | 'K'))) => {
                let Some(index) = self.roots.iter().position(|root| root == path) else {
                    return Ok(FormEffect::Handled);
                };
                let down = matches!(c, 'j' | 'J');
                let target = if down {
                    index + 1
                } else {
                    index.wrapping_sub(1)
                };
                if target < self.roots.len() {
                    self.roots.swap(index, target);
                }
            }
            (SettingId::MediaRoot(path), FormEdit::Command('d')) => {
                if let Some(index) = self.roots.iter().position(|root| root == path) {
                    self.roots.remove(index);
                }
            }
            (_, FormEdit::Command(_)) => return Ok(FormEffect::Ignored),
            _ => return Err(FormError::InvalidEdit),
        }
        Ok(FormEffect::Handled)
    }

    fn tabs(&self) -> Vec<FormTab> {
        SettingsCategory::ALL
            .into_iter()
            .map(|category| FormTab {
                key: category.caption().into(),
                label: category.caption().into(),
                selected: category == self.category,
                missing: self.category_missing(category),
            })
            .collect()
    }

    fn notes(&self) -> Vec<FormNote> {
        let note = match self.category {
            SettingsCategory::Irc => Some((
                "irc",
                "IRC is public; bridged chat leaves the encrypted group.",
            )),
            SettingsCategory::Commentary => Some((
                "commentary",
                "Sends recent subtitles and a player screenshot to Anthropic.",
            )),
            _ => None,
        };
        note.into_iter()
            .map(|(key, text)| FormNote {
                key: key.into(),
                text: text.into(),
                style: theme::dim().add_modifier(Modifier::ITALIC),
            })
            .collect()
    }

    fn enter_label(&self) -> &'static str {
        "Edit/Toggle"
    }

    /// The "needs …" gate: drives both the save refusal and the `[Save]`
    /// row's hint, so a refused save explains itself.
    fn save_hint(&self) -> Option<String> {
        let missing: Vec<_> = self
            .missing_requirements()
            .into_iter()
            .map(|(_, label)| label)
            .collect();
        (!missing.is_empty()).then(|| missing.join(", "))
    }

    fn save(&self) -> Msg {
        Msg::SettingsSaved(Box::new(self.settings.clone()), self.roots.clone())
    }
}

passive_modal!(SettingsModal);

impl AppComponent<Msg, NoUserEvent> for SettingsModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        let event = self.form.on(ev);
        if matches!(event, FormEvent::Ignored)
            && !self.form.is_editing()
            && let Some(key) = plain(ev)
            && matches!(key, Key::Left | Key::Right)
        {
            self.switch_category(key == Key::Right);
            return Some(Msg::None);
        }
        match event {
            FormEvent::Handled => Some(Msg::None),
            FormEvent::Out(msg) => Some(msg),
            FormEvent::Cancelled => Some(Msg::CloseModal),
            FormEvent::Ignored => None,
        }
    }
}

// ---- Episode browser ---------------------------------------------------

/// One franchise member ("season").
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Season {
    /// AniDB series identity when this season comes from a franchise
    /// catalog entry (`None` for unlinked / manual-only rows).
    pub series_id: Option<AniDbSeriesId>,
    /// Display title.
    pub title: String,
    /// Known files for this member, grouped into rows by AniDB episode
    /// identity (design.md #31: single copy vs. header + children).
    pub episodes: Vec<EpisodeRow>,
    /// Index of the first not-fully-watched row (design.md #11): where
    /// the `<` marker sits.
    pub first_unwatched: Option<usize>,
    /// Where the cursor opens: `first_unwatched`, refined to the copy
    /// nearest the one actually played for the previous episode
    /// (`props::opening_row`).
    pub opening_row: usize,
    /// Tree depth in the season list (`props::season_tree`): 0 on the
    /// main line, 1 for a side branch indented under its parent.
    pub depth: u8,
    /// Something to watch: a known file nobody has marked watched (group
    /// flag or personal history). Deliberately *not* The List's
    /// held-copy rule: a season row answers "have we seen this?", and a
    /// season whose files merely aren't advertised right now is not
    /// done (user report 2026-08-29). Renders dim otherwise, and the
    /// browser opens on the first season where this is set.
    pub watchable: bool,
}

impl Season {
    /// Build a main-line season from its rows, deriving the marker and
    /// opening cursor from the group view and personal watch history.
    pub fn new(
        title: String,
        episodes: Vec<EpisodeRow>,
        personal_watched: &std::collections::BTreeMap<Ed2kHash, i64>,
        view: &dessplay_core::StateView,
    ) -> Self {
        let first_unwatched = props::first_unwatched(&episodes);
        let opening_row = props::opening_row(&episodes, personal_watched, view);
        let watchable = Self::any_watchable(&episodes);
        Self {
            series_id: None,
            title,
            episodes,
            first_unwatched,
            opening_row,
            depth: 0,
            watchable,
        }
    }

    /// Attach the AniDB series identity for series-entry creation and
    /// pre-focusing in the episode browser.
    pub fn with_series_id(mut self, series_id: AniDbSeriesId) -> Self {
        self.series_id = Some(series_id);
        self
    }

    /// Place the season at `depth` in the tree.
    pub fn at_depth(mut self, depth: u8) -> Self {
        self.depth = depth;
        self
    }

    /// A known file that nobody has watched.
    fn any_watchable(episodes: &[EpisodeRow]) -> bool {
        episodes
            .iter()
            .any(|row| row.hash().is_some() && !row.watched())
    }

    /// Every known file of the season (what `w` on the season row acts on).
    fn hashes(&self) -> Vec<Ed2kHash> {
        self.episodes.iter().filter_map(EpisodeRow::hash).collect()
    }

    /// Every file-bearing row shows watched.
    fn all_watched(&self) -> bool {
        self.episodes
            .iter()
            .filter(|row| row.hash().is_some())
            .all(EpisodeRow::watched)
    }
}

/// Why an [`EpisodeBrowser`] was opened.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EpisodeBrowseFor {
    /// Add a series entry (`Enter`) or standalone file (`f`) to the
    /// playlist after the given anchor.
    Add {
        /// Playlist anchor entry (`None` = append at the end).
        after: Option<PlaylistEntryId>,
    },
    /// Add a series entry only (`Enter`); never offers to add a standalone
    /// file (`f` is unavailable). Used from `[Add Series]` and `a` on a
    /// `Series` playlist entry.
    AddSeries {
        /// Playlist anchor entry (`None` = append at the end).
        after: Option<PlaylistEntryId>,
    },
    /// Retarget an existing playlist series entry (`Enter`).
    Retarget {
        /// The existing playlist series entry to retarget.
        entry_id: SeriesPlaylistId,
    },
}

/// Browse a franchise's seasons and known episodes.
pub struct EpisodeBrowser {
    title: String,
    seasons: Vec<Season>,
    purpose: EpisodeBrowseFor,
    /// `Some(index)` = episode view for that season.
    open: Option<usize>,
    cursor: ListCursor,
}

impl EpisodeBrowser {
    /// The season rows as currently displayed (tests observe refresh
    /// behavior through this).
    #[cfg(test)]
    pub(crate) fn seasons(&self) -> &[Season] {
        &self.seasons
    }

    /// Re-derive the volatile per-copy state — watched marks, holder
    /// lists, the first-unwatched `<` marker, the opening row — from a fresh snapshot,
    /// in place. The dispatcher calls this on every snapshot, so `w`'s
    /// round-trip (and other clients' toggles and downloads) shows
    /// without reopening the browser. Row *structure* stays as built at
    /// open time, and the cursor is untouched — rows are identity-stable
    /// by hash; only what the group knows about them changes.
    pub(crate) fn refresh(
        &mut self,
        view: &dessplay_core::StateView,
        personally_watched: &std::collections::BTreeMap<Ed2kHash, i64>,
    ) {
        // One pass over the availability map, not one scan per copy.
        let mut holders_by_hash: std::collections::BTreeMap<Ed2kHash, Vec<_>> =
            std::collections::BTreeMap::new();
        for ((user, hash), availability) in &view.file_availability {
            if *availability == dessplay_core::types::FileAvailability::Ready {
                holders_by_hash.entry(*hash).or_default().push(user.clone());
            }
        }
        for season in &mut self.seasons {
            for row in &mut season.episodes {
                let (EpisodeRow::Single { copy, .. } | EpisodeRow::Child(copy)) = row else {
                    continue;
                };
                // The muting rule, same as `props::episode_rows`: the
                // group flag or personal history — either counts.
                copy.watched = view.watched.get(&copy.hash) == Some(&true)
                    || personally_watched.contains_key(&copy.hash);
                copy.holders = holders_by_hash.get(&copy.hash).cloned().unwrap_or_default();
            }
            // A header mutes when *any* copy under it (the contiguous
            // Child run that follows) is watched — same any-copy rule as
            // `props::episode_rows` — recomputed after the copies above.
            for i in 0..season.episodes.len() {
                if matches!(season.episodes[i], EpisodeRow::Header { .. }) {
                    let any = season.episodes[i + 1..]
                        .iter()
                        .take_while(|row| matches!(row, EpisodeRow::Child(_)))
                        .any(|row| row.watched());
                    if let EpisodeRow::Header { watched, .. } = &mut season.episodes[i] {
                        *watched = any;
                    }
                }
            }
            season.first_unwatched = props::first_unwatched(&season.episodes);
            season.opening_row = props::opening_row(&season.episodes, personally_watched, view);
            season.watchable = Season::any_watchable(&season.episodes);
        }
    }

    /// Open on a franchise in `Add` mode with default focus.
    pub fn new(title: String, seasons: Vec<Season>) -> Self {
        Self::with_focus(
            title,
            seasons,
            EpisodeBrowseFor::Add { after: None },
            None,
            None,
        )
    }

    /// Open on a franchise with an explicit purpose and optional initial
    /// season/file focus.
    ///
    /// Focus resolution:
    /// 1. If `focus_hash` matches an episode row (preferring `focus_series`
    ///    if both are provided), open directly on that season and row.
    /// 2. Else if `focus_series` matches a season, open directly on that
    ///    season at its `opening_row`.
    /// 3. Else with exactly one season, jump straight to its episode list at
    ///    `opening_row`; otherwise open the season list on the first
    ///    watchable season.
    pub fn with_focus(
        title: String,
        seasons: Vec<Season>,
        purpose: EpisodeBrowseFor,
        focus_series: Option<AniDbSeriesId>,
        focus_hash: Option<Ed2kHash>,
    ) -> Self {
        let mut open = None;
        let mut cursor = ListCursor::default();
        if let Some(target_hash) = focus_hash {
            let find_in = |s_idx: usize| {
                seasons[s_idx]
                    .episodes
                    .iter()
                    .position(|row| row.hash() == Some(target_hash))
            };
            let preferred = focus_series
                .and_then(|sid| seasons.iter().position(|s| s.series_id == Some(sid)))
                .and_then(|s_idx| find_in(s_idx).map(|r_idx| (s_idx, r_idx)));
            let matched = preferred.or_else(|| {
                (0..seasons.len()).find_map(|s_idx| find_in(s_idx).map(|r_idx| (s_idx, r_idx)))
            });
            if let Some((s_idx, r_idx)) = matched {
                open = Some(s_idx);
                cursor.set(r_idx);
            }
        }
        if open.is_none()
            && let Some(sid) = focus_series
            && let Some(s_idx) = seasons.iter().position(|s| s.series_id == Some(sid))
        {
            open = Some(s_idx);
            cursor.set(seasons[s_idx].opening_row);
        }
        if open.is_none() {
            open = (seasons.len() == 1).then_some(0);
            match open {
                Some(0) => cursor.set(seasons[0].opening_row),
                _ => cursor.set(
                    seasons
                        .iter()
                        .position(|season| season.watchable)
                        .unwrap_or(0),
                ),
            }
        }
        Self {
            title,
            seasons,
            purpose,
            open,
            cursor,
        }
    }

    fn keymap(&self) -> &'static Keymap<EpisodeBrowser, Msg> {
        if self.open.is_none() {
            return &EPISODES_SEASON_KEYMAP;
        }
        match self.purpose {
            EpisodeBrowseFor::Add { .. } => &EPISODES_ADD_KEYMAP,
            EpisodeBrowseFor::AddSeries { .. } => &EPISODES_ADD_SERIES_KEYMAP,
            EpisodeBrowseFor::Retarget { .. } => &EPISODES_RETARGET_KEYMAP,
        }
    }

    /// Keys for the keybinding bar (derived from the active keymap).
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        self.keymap().bar()
    }

    /// Enter: open the selected season, or act on the selected episode
    /// according to [`Self::purpose`]. A `Header` row (ambiguous multi-copy
    /// episode) has no single hash to choose and declines.
    fn act_enter(&mut self) -> Option<Msg> {
        match self.open {
            None => {
                if !self.seasons.is_empty() {
                    let index = self.cursor.visible_index()?;
                    self.cursor.set(self.seasons[index].opening_row);
                    self.open = Some(index);
                }
                Some(Msg::None)
            }
            Some(index) => {
                let season = &self.seasons[index];
                let row = season.episodes.get(self.cursor.visible_index()?)?;
                let Some(hash) = row.hash() else {
                    return Some(Msg::None);
                };
                match self.purpose {
                    EpisodeBrowseFor::Add { after } => {
                        if let (Some(series), Some(episode)) = (season.series_id, row.episode_key())
                        {
                            Some(Msg::SeriesChosen {
                                series,
                                episode,
                                hash,
                                after,
                            })
                        } else {
                            Some(Msg::EpisodeChosen { hash, after })
                        }
                    }
                    EpisodeBrowseFor::AddSeries { after } => {
                        let (Some(series), Some(episode)) = (season.series_id, row.episode_key())
                        else {
                            return Some(Msg::None);
                        };
                        Some(Msg::SeriesChosen {
                            series,
                            episode,
                            hash,
                            after,
                        })
                    }
                    EpisodeBrowseFor::Retarget { entry_id } => {
                        let Some(series) = season.series_id else {
                            return Some(Msg::None);
                        };
                        Some(Msg::SeriesRetargeted {
                            entry_id,
                            series,
                            episode: row.episode_key(),
                            hash,
                        })
                    }
                }
            }
        }
    }

    /// `f` in `Add` mode: queue the selected episode as a standalone file
    /// entry rather than a series entry.
    fn act_add_file(&mut self) -> Option<Msg> {
        let EpisodeBrowseFor::Add { after } = self.purpose else {
            return None;
        };
        let index = self.open?;
        let hash = self.seasons[index]
            .episodes
            .get(self.cursor.visible_index()?)?
            .hash()?;
        Some(Msg::EpisodeChosen { hash, after })
    }

    /// Backspace: episodes -> seasons (preserving the season cursor); from
    /// the seasons list, close.
    fn act_back(&mut self) -> Option<Msg> {
        if let Some(prev) = self.open.take() {
            self.cursor.set(prev);
            Some(Msg::None)
        } else {
            Some(Msg::CloseModal)
        }
    }

    fn act_close(&mut self) -> Option<Msg> {
        Some(Msg::CloseModal)
    }

    /// `w`: cycle the group watched flag (design.md #10) — for the
    /// selected file, or, on a `Header` row, for every copy of that
    /// episode at once (the episode is watched when *any* copy is, so
    /// the toggle acts on the set).
    ///
    /// On a *season* row, every known file of the season at once, behind
    /// a confirmation (proposal 2026-08-28): marks unless every row
    /// already shows watched, in which case it unmarks — a toggle either
    /// way, just a big one.
    ///
    /// Marking (the row shows unwatched) also moves the cursor to the
    /// next episode's header/single row — catching up on a run of
    /// episodes is `w w w`, and the next Enter is the natural choice.
    /// Unmarking stays put: the direction is decided by the dispatcher
    /// from the group flags, and a row shown watched only through
    /// personal history is the one edge where "shows watched" and "the
    /// toggle will unmark" disagree — then the cursor stays, which is
    /// the harmless side.
    fn act_toggle_watched(&mut self) -> Option<Msg> {
        let Some(index) = self.open else {
            let season = self.seasons.get(self.cursor.visible_index()?)?;
            let hashes = season.hashes();
            if hashes.is_empty() {
                return None;
            }
            let watched = !season.all_watched();
            let verb = if watched { "Mark" } else { "Unmark" };
            return Some(Msg::Confirm {
                prompt: format!(
                    "{verb} all {} known files of {} as watched?",
                    hashes.len(),
                    season.title
                ),
                then: Box::new(Msg::SetEpisodesWatched { hashes, watched }),
            });
        };
        let episodes = &self.seasons[index].episodes;
        let at = self.cursor.index();
        let row = episodes.get(at)?;
        let hashes: Vec<Ed2kHash> = match row {
            EpisodeRow::Single { copy, .. } | EpisodeRow::Child(copy) => vec![copy.hash],
            EpisodeRow::Header { .. } => episodes[at + 1..]
                .iter()
                .take_while(|row| matches!(row, EpisodeRow::Child(_)))
                .filter_map(EpisodeRow::hash)
                .collect(),
        };
        if hashes.is_empty() {
            return None;
        }
        if !row.watched()
            && let Some(next) = props::next_episode_row(episodes, at)
        {
            self.cursor.set(next);
        }
        Some(Msg::ToggleEpisodeWatched { hashes })
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }
    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        use super::layout::{Presentation, PresentedRow};
        let (title, rows): (String, Vec<PresentedRow>) = match self.open {
            None => (
                self.title.clone(),
                self.seasons
                    .iter()
                    .enumerate()
                    .map(|(index, season)| {
                        let known = season
                            .episodes
                            .iter()
                            .filter(|row| row.hash().is_some())
                            .count();
                        let style = theme::tone_style(if season.watchable {
                            props::Tone::Normal
                        } else {
                            props::Tone::Muted
                        });
                        PresentedRow {
                            key: format!("season/{index}"),
                            data: Presentation::default()
                                .boolean("season", true)
                                .boolean("branch", season.depth > 0)
                                .text("gutter", "└")
                                .text("title", &season.title)
                                .text("count", format!("({known} known files)"))
                                .style("gutter", style)
                                .style("title", style)
                                .style("count", style),
                            gap_after: false,
                        }
                    })
                    .collect(),
            ),
            Some(index) => {
                let season = &self.seasons[index];
                let rows = if season.episodes.is_empty() {
                    vec![PresentedRow {
                        key: "empty".into(),
                        data: Presentation::default()
                            .boolean("empty", true)
                            .text("note", "no known files yet")
                            .style("note", theme::dim()),
                        gap_after: false,
                    }]
                } else {
                    season
                        .episodes
                        .iter()
                        .enumerate()
                        .map(|(i, row)| {
                            episode_presentation(row, Some(i) == season.first_unwatched)
                        })
                        .collect()
                };
                (format!("{} — {}", self.title, season.title), rows)
            }
        };
        let Ok(scene) = renderer.arrange(
            "episode-browser",
            area,
            &Presentation::default().text("title", title),
        ) else {
            return;
        };
        let mut body_visible = false;
        scene.paint_with_slots(frame, |name, frame, area, style| {
            if name == "body" {
                body_visible = true;
                let _ = renderer.paint_cursor_collection(
                    frame,
                    area,
                    "episode-row",
                    &rows,
                    &mut self.cursor,
                    rows.len(),
                    style,
                );
            }
        });
        if !body_visible {
            self.cursor.hide_all(rows.len());
        }
    }

    fn len(&self) -> usize {
        match self.open {
            None => self.seasons.len(),
            Some(index) => self.seasons[index].episodes.len(),
        }
    }
}

/// Semantic tree fields; geometry and alignment belong to the episode-row template.
fn episode_presentation(row: &EpisodeRow, marked: bool) -> super::layout::PresentedRow {
    use super::layout::{Presentation, PresentedRow};
    let (episode, copy, child) = match row {
        EpisodeRow::Single { episode, copy } => (episode.as_deref(), Some(copy), false),
        EpisodeRow::Header { episode, .. } => (Some(episode.as_str()), None, false),
        EpisodeRow::Child(copy) => (None, Some(copy), true),
    };
    let key = copy
        .map(|copy| copy.hash.to_string())
        .unwrap_or_else(|| format!("header/{episode:?}"));
    let style = theme::tone_style(if row.watched() {
        props::Tone::Muted
    } else {
        props::Tone::Normal
    });
    PresentedRow {
        key,
        data: Presentation::default()
            .boolean("file", true)
            .boolean("has-episode", episode.is_some())
            .boolean("child", child)
            .text("marker", if marked { "<" } else { "" })
            .text("episode", episode.unwrap_or(""))
            .text("filename", copy.map_or("", |copy| copy.filename.as_str()))
            .text(
                "holders",
                copy.map(|copy| {
                    copy.holders
                        .iter()
                        .map(|user| user.0.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default(),
            )
            .style("marker", style)
            .style("episode", style)
            .style("filename", style)
            .style("holders", theme::dim()),
        gap_after: false,
    }
}

passive_modal!(EpisodeBrowser);

impl AppComponent<Msg, NoUserEvent> for EpisodeBrowser {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        if let Some(key) = plain(ev)
            && self.cursor.nav(key, self.len())
        {
            return Some(Msg::None);
        }
        self.keymap().dispatch(self, ev)
    }
}

/// Episode-browser bindings on the season list.
static EPISODES_SEASON_KEYMAP: Keymap<EpisodeBrowser, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Open")),
        action: EpisodeBrowser::act_enter,
    },
    Binding {
        pattern: KeyPattern::Char('w'),
        bar: Some(("w", "Watched")),
        action: EpisodeBrowser::act_toggle_watched,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Backspace),
        bar: Some(("Bksp", "Back")),
        action: EpisodeBrowser::act_back,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Close")),
        action: EpisodeBrowser::act_close,
    },
]);

/// Episode-browser bindings on the episode list in `Add` mode.
static EPISODES_ADD_KEYMAP: Keymap<EpisodeBrowser, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Add series")),
        action: EpisodeBrowser::act_enter,
    },
    Binding {
        pattern: KeyPattern::Char('f'),
        bar: Some(("f", "Add file")),
        action: EpisodeBrowser::act_add_file,
    },
    Binding {
        pattern: KeyPattern::Char('w'),
        bar: Some(("w", "Watched")),
        action: EpisodeBrowser::act_toggle_watched,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Backspace),
        bar: Some(("Bksp", "Back")),
        action: EpisodeBrowser::act_back,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Close")),
        action: EpisodeBrowser::act_close,
    },
]);

/// Episode-browser bindings on the episode list in `AddSeries` mode (no `f`).
static EPISODES_ADD_SERIES_KEYMAP: Keymap<EpisodeBrowser, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Add series")),
        action: EpisodeBrowser::act_enter,
    },
    Binding {
        pattern: KeyPattern::Char('w'),
        bar: Some(("w", "Watched")),
        action: EpisodeBrowser::act_toggle_watched,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Backspace),
        bar: Some(("Bksp", "Back")),
        action: EpisodeBrowser::act_back,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Close")),
        action: EpisodeBrowser::act_close,
    },
]);

/// Episode-browser bindings on the episode list in `Retarget` mode.
static EPISODES_RETARGET_KEYMAP: Keymap<EpisodeBrowser, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Select")),
        action: EpisodeBrowser::act_enter,
    },
    Binding {
        pattern: KeyPattern::Char('w'),
        bar: Some(("w", "Watched")),
        action: EpisodeBrowser::act_toggle_watched,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Backspace),
        bar: Some(("Bksp", "Back")),
        action: EpisodeBrowser::act_back,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Close")),
        action: EpisodeBrowser::act_close,
    },
]);

// ---- Series Picker -----------------------------------------------------

/// Searchable modal for picking an AniDB-linked franchise to add as a
/// playlist `Series` entry. Reuses the All-Series browser's franchise row
/// builder ([`props::series_picker_rows_from`]), presentation
/// ([`super::components::franchise_row_presentation`]), and `"series-row"`
/// template inside the shared `"search-dialog"` layout.
pub struct SeriesPickerModal {
    franchises: Vec<dessplay_core::franchise::Franchise>,
    rows: Vec<props::FranchiseRow>,
    sort: props::SeriesSort,
    after: Option<PlaylistEntryId>,
    editor: super::widgets::TextField,
    cursor: ListCursor,
}

impl SeriesPickerModal {
    /// Open on the current franchise list, seeded with the All-Series sort.
    pub fn new(
        franchises: Vec<dessplay_core::franchise::Franchise>,
        sort: props::SeriesSort,
        after: Option<PlaylistEntryId>,
    ) -> Self {
        let rows = props::series_picker_rows_from(&franchises, sort, "");
        let mut cursor = ListCursor::default();
        cursor.clamp(rows.len());
        Self {
            franchises,
            rows,
            sort,
            after,
            editor: super::widgets::TextField::new("Search series…"),
            cursor,
        }
    }

    /// Current sort order (`Title` or `Year`).
    pub fn sort(&self) -> props::SeriesSort {
        self.sort
    }

    /// Current filtered rows (tests observe filtering/refresh through this).
    #[cfg(test)]
    pub(crate) fn rows(&self) -> &[props::FranchiseRow] {
        &self.rows
    }

    /// Refresh the franchise catalog in place on snapshot updates, keeping the
    /// filter text, sort order, and selected franchise identity intact.
    pub(crate) fn refresh(&mut self, franchises: &[dessplay_core::franchise::Franchise]) {
        self.franchises = franchises.to_vec();
        self.rebuild(true);
    }

    fn rebuild(&mut self, preserve_selection: bool) {
        let selected_key = preserve_selection
            .then(|| {
                self.rows
                    .get(self.cursor.visible_index()?)
                    .map(|row| row.key.clone())
            })
            .flatten();
        let query = self.editor.text();
        self.rows = props::series_picker_rows_from(&self.franchises, self.sort, &query);
        self.cursor.set_hidden(&[]);
        if let Some(index) =
            selected_key.and_then(|key| self.rows.iter().position(|row| row.key == key))
        {
            self.cursor.set(index);
        } else {
            self.cursor.reset();
            self.cursor.clamp(self.rows.len());
        }
    }

    /// Keys for the keybinding bar.
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("type", "Search"),
            ("↑↓", "Select"),
            ("Tab", "Sort"),
            ("Enter", "Open"),
            ("Esc", "Close"),
        ]
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }

    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        use super::layout::Presentation;
        let title = match self.sort {
            props::SeriesSort::Title => "Add Series",
            props::SeriesSort::Year => "Add Series (by year)",
        };
        let message = if self.rows.is_empty() {
            if self.editor.text().trim().is_empty() {
                "No series in library yet"
            } else {
                "No matches"
            }
        } else {
            ""
        };
        let data = Presentation::default()
            .text("title", title)
            .text("message", message)
            .boolean("editing", true)
            .boolean("has-message", !message.is_empty())
            .boolean("has-results", !self.rows.is_empty());
        let rows: Vec<_> = self
            .rows
            .iter()
            .map(super::components::franchise_row_presentation)
            .collect();
        let Ok(scene) = renderer.arrange("series-picker", area, &data) else {
            return;
        };
        let mut body_visible = false;
        scene.paint_with_slots(frame, |name, frame, area, style| match name {
            "editor" => self.editor.render_content_styled(
                frame,
                area,
                true,
                false,
                style,
                renderer.color_depth(),
            ),
            "body" => {
                body_visible = true;
                let _ = renderer.paint_cursor_collection(
                    frame,
                    area,
                    "series-row",
                    &rows,
                    &mut self.cursor,
                    rows.len(),
                    style,
                );
            }
            _ => {}
        });
        if !body_visible {
            self.cursor.hide_all(rows.len());
        }
    }
}

passive_modal!(SeriesPickerModal);

impl AppComponent<Msg, NoUserEvent> for SeriesPickerModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        match plain(ev) {
            Some(Key::Esc) => return Some(Msg::CloseModal),
            Some(Key::Enter) => {
                let Some(index) = self.cursor.visible_index() else {
                    return Some(Msg::None);
                };
                let Some(row) = self.rows.get(index) else {
                    return Some(Msg::None);
                };
                return Some(Msg::SeriesPickerChosen {
                    key: row.key.clone(),
                    after: self.after,
                });
            }
            Some(Key::Tab) => {
                self.sort = match self.sort {
                    props::SeriesSort::Title => props::SeriesSort::Year,
                    props::SeriesSort::Year => props::SeriesSort::Title,
                };
                self.rebuild(true);
                return Some(Msg::None);
            }
            Some(key @ (Key::Up | Key::Down | Key::PageUp | Key::PageDown)) => {
                self.cursor.nav(key, self.rows.len());
                return Some(Msg::None);
            }
            _ => {}
        }
        let before = self.editor.text();
        self.editor.edit(ev);
        if before != self.editor.text() {
            self.rebuild(false);
        }
        Some(Msg::None)
    }
}

// ---- Confirmation ------------------------------------------------------

/// A yes/no question over the current modal, carrying the message a yes
/// dispatches. `y`/Enter confirms, `n`/Esc cancels; nothing else is
/// bound, so a stray keystroke can't answer it.
pub struct ConfirmModal {
    prompt: String,
    then: Msg,
}

impl ConfirmModal {
    /// Ask `prompt`; a yes yields `Msg::Confirmed(then)`.
    pub fn new(prompt: String, then: Msg) -> Self {
        Self { prompt, then }
    }

    /// Keys for the keybinding bar.
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        vec![("y/Enter", "Yes"), ("n/Esc", "No")]
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }
    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        let data = super::layout::Presentation::default()
            .text("title", "Confirm")
            .text("prompt", &self.prompt)
            .text("yes", "y / Enter: yes")
            .text("no", "n / Esc: no")
            .style("yes", theme::dim())
            .style("no", theme::dim());
        if let Ok(scene) = renderer.arrange("confirm-dialog", area, &data) {
            scene.paint_with_slots(frame, |_, _, _, _| {});
        }
    }
}

passive_modal!(ConfirmModal);

impl AppComponent<Msg, NoUserEvent> for ConfirmModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        match plain(ev)? {
            Key::Char('y') | Key::Char('Y') | Key::Enter => {
                Some(Msg::Confirmed(Box::new(self.then.clone())))
            }
            Key::Char('n') | Key::Char('N') | Key::Esc => Some(Msg::CloseModal),
            _ => Some(Msg::None),
        }
    }
}

// ---- List entry editor -------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListField {
    Name,
    NeroName,
    Genre,
    Notes,
    Recommender,
    Status,
    StatusNote,
    Source,
    NextEp,
    Available,
    Aliases,
    ManualFiles,
}

impl ListField {
    const ALL: [Self; 12] = [
        Self::Name,
        Self::NeroName,
        Self::Genre,
        Self::Notes,
        Self::Recommender,
        Self::Status,
        Self::StatusNote,
        Self::Source,
        Self::NextEp,
        Self::Available,
        Self::Aliases,
        Self::ManualFiles,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::NeroName => "Nero's name",
            Self::Genre => "Genre",
            Self::Notes => "Notes",
            Self::Recommender => "Recommender",
            Self::Status => "Status",
            Self::StatusNote => "Status note",
            Self::Source => "Source",
            Self::NextEp => "Next ep",
            Self::Available => "Available",
            Self::Aliases => "Aliases",
            Self::ManualFiles => "Manual files",
        }
    }
}

/// Edit one List entry's fields (watchers are edited via import or a
/// later refinement): a [`Form`] over the entry plus its progress
/// register.
///
/// This is also where an entry's identity data is grown by hand
/// (design.md, Series Identity): **Aliases** (`local_aliases`,
/// semicolon-separated series names) and **Manual files**
/// (`manual_files`, semicolon-separated ed2k hex hashes — a token that
/// doesn't parse as a hash is dropped on commit, which the redisplayed
/// row makes visible).
///
/// `next_ep`/`available` ([`NextEpState`]) live in a separate CRDT
/// register from the rest of the entry, so the server's EOF auto-advance
/// and a user's note edits never clobber each other. The form edits a
/// working copy and reports it on save only when it actually changed (see
/// `next_ep_change`), preserving that separation.
pub struct ListEditModal {
    form: Form<ListEditForm>,
}

/// The List-entry form model.
struct ListEditForm {
    /// The entry being edited.
    id: ListEntryId,
    entry: SeriesListEntry,
    /// Working copy of the progress register.
    next_ep: NextEpState,
    /// The progress register as loaded, for change detection on save.
    original_next_ep: NextEpState,
}

impl ListEditModal {
    /// Open on an entry plus its current progress register.
    pub fn new(id: ListEntryId, entry: SeriesListEntry, next_ep: NextEpState) -> Self {
        Self {
            form: Form::new(ListEditForm {
                id,
                entry,
                original_next_ep: next_ep.clone(),
                next_ep,
            }),
        }
    }

    /// Keys for the keybinding bar (derived from the Form).
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        self.form.bar()
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        self.form.render(frame, area);
    }

    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        self.form.render_layout(frame, area, renderer);
    }
}

impl ListEditForm {
    /// The edited progress register, or `None` if the user left both
    /// `next_ep` and `available` untouched (so saving an unrelated field
    /// never writes — and thus never clobbers — the shared register).
    fn next_ep_change(&self) -> Option<NextEpState> {
        (self.next_ep != self.original_next_ep).then(|| self.next_ep.clone())
    }

    fn field_value(&self, field: ListField) -> String {
        match field {
            ListField::Name => self.entry.name.clone(),
            ListField::NeroName => self.entry.nero_name.clone().unwrap_or_default(),
            ListField::Genre => self.entry.genre.clone().unwrap_or_default(),
            ListField::Notes => self.entry.notes.join("; "),
            ListField::Recommender => self.entry.recommender.clone().unwrap_or_default(),
            ListField::Status => format!("{:?}", self.entry.status),
            ListField::StatusNote => self.entry.status_note.clone().unwrap_or_default(),
            ListField::Source => self.entry.source.clone().unwrap_or_default(),
            ListField::NextEp => self.next_ep.next_ep.clone().unwrap_or_default(),
            ListField::Available => if self.next_ep.available { "yes" } else { "no" }.to_string(),
            ListField::Aliases => self
                .entry
                .local_aliases
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("; "),
            ListField::ManualFiles => self
                .entry
                .manual_files
                .iter()
                .map(|hash| hash.to_string())
                .collect::<Vec<_>>()
                .join("; "),
        }
    }

    fn cycle_status(&mut self) {
        use ListStatus::*;
        self.entry.status = match self.entry.status {
            ShortList => Planned,
            Planned => Active,
            Active => CurrentSeason,
            CurrentSeason => Waiting,
            Waiting => Hiatus,
            Hiatus => Finished,
            Finished => Dropped,
            Dropped => ShortList,
        };
    }
}

impl FormModel for ListEditForm {
    type RowId = ListField;
    type Out = Msg;

    fn title(&self) -> String {
        format!("Edit — {}", self.entry.name)
    }

    fn rows(&self) -> Vec<FormRow<ListField>> {
        ListField::ALL
            .iter()
            .copied()
            .map(|field| match field {
                ListField::Status => FormRow::choice(field, field.label(), self.field_value(field)),
                ListField::Available => {
                    FormRow::toggle(field, field.label(), self.next_ep.available)
                }
                _ => FormRow::text(field, field.label(), self.field_value(field)),
            })
            .collect()
    }

    fn apply(&mut self, field: &ListField, edit: FormEdit) -> Result<FormEffect<Msg>, FormError> {
        match (field, edit) {
            (ListField::Status, FormEdit::Cycle) => {
                self.cycle_status();
            }
            (ListField::Available, FormEdit::SetBool(value)) => {
                self.next_ep.available = value;
            }
            (field, FormEdit::SetText(value)) => {
                let value = value.trim().to_string();
                let opt = (!value.is_empty()).then_some(value.clone());
                match field {
                    ListField::Name if !value.is_empty() => self.entry.name = value,
                    ListField::NeroName => self.entry.nero_name = opt,
                    ListField::Genre => self.entry.genre = opt,
                    ListField::Notes => {
                        self.entry.notes = value
                            .split(';')
                            .map(|note| note.trim().to_string())
                            .filter(|note| !note.is_empty())
                            .collect();
                    }
                    ListField::Recommender => self.entry.recommender = opt,
                    ListField::StatusNote => self.entry.status_note = opt,
                    ListField::Source => self.entry.source = opt,
                    ListField::NextEp => self.next_ep.next_ep = opt,
                    ListField::Aliases => {
                        self.entry.local_aliases = value
                            .split(';')
                            .map(|alias| alias.trim().to_string())
                            .filter(|alias| !alias.is_empty())
                            .collect();
                    }
                    ListField::ManualFiles => {
                        // Tokens that don't parse as ed2k hex are dropped; the
                        // redisplayed row shows what stuck.
                        self.entry.manual_files = value
                            .split(';')
                            .filter_map(|token| token.trim().parse().ok())
                            .collect();
                    }
                    ListField::Name | ListField::Status | ListField::Available => {}
                }
            }
            (_, FormEdit::Command(_)) => return Ok(FormEffect::Ignored),
            _ => return Err(FormError::InvalidEdit),
        }
        Ok(FormEffect::Handled)
    }

    fn save(&self) -> Msg {
        Msg::ListEntrySaved(
            self.id,
            Box::new(self.entry.clone()),
            self.next_ep_change().map(Box::new),
        )
    }

    fn enter_label(&self) -> &'static str {
        "Edit/Cycle"
    }

    fn layout_template(&self) -> &'static str {
        "list-edit-form"
    }
}

/// Link a List entry to an AniDB series: type a (partial, informal)
/// name, Enter searches server-side over the titles dump, pick a
/// result, Enter links. Editing the query re-arms search.
pub struct AniDbSearchModal {
    /// The entry being linked.
    pub id: ListEntryId,
    entry_name: String,
    editor: FieldEditor,
    /// The query whose results are displayed (`None` = none yet).
    answered: Option<String>,
    results: Vec<AniDbSearchHit>,
    /// A search is in flight.
    searching: bool,
    cursor: ListCursor,
}

impl AniDbSearchModal {
    /// Open for an entry, prefilled with its name (the caller fires
    /// the initial search for it).
    pub fn new(id: ListEntryId, entry_name: String) -> Self {
        Self {
            id,
            editor: FieldEditor::new(&entry_name),
            entry_name,
            answered: None,
            results: Vec::new(),
            searching: true,
            cursor: ListCursor::default(),
        }
    }

    /// Deliver search results. Stale replies (for a query that is no
    /// longer the editor's text) are dropped.
    pub fn set_results(&mut self, query: &str, results: Vec<AniDbSearchHit>) {
        if query != self.editor.text() {
            return;
        }
        self.answered = Some(query.to_string());
        self.results = results;
        self.searching = false;
        self.cursor.reset();
    }

    /// A real (not in-flight, not stale) "zero matches" answer -- the
    /// confirmation signal for design.md's Series Identity
    /// `anidb_unavailable` marker, distinct from "nobody's searched yet".
    pub fn search_answered_empty(&self) -> bool {
        self.answered.is_some() && self.results.is_empty()
    }

    /// A real (not in-flight, not stale) answer with at least one hit --
    /// clears a stale `anidb_unavailable` marker even without linking.
    pub fn search_answered_with_hits(&self) -> bool {
        self.answered.is_some() && !self.results.is_empty()
    }

    /// Keys for the keybinding bar: the keymap's entries with the
    /// structural results-navigation entry slotted after Enter.
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        let mut items = SEARCH_KEYMAP.bar();
        items.insert(1, ("↑↓", "Pick"));
        items
    }

    /// Enter on fresh results links; otherwise it (re-)searches.
    fn act_enter(&mut self) -> Option<Msg> {
        let query = self.editor.text();
        if self.answered.as_deref() == Some(query.as_str())
            && let Some(hit) = self.results.get(self.cursor.visible_index()?)
        {
            return Some(Msg::ListEntryLinked(self.id, hit.series));
        }
        if query.trim().is_empty() {
            return Some(Msg::None);
        }
        self.searching = true;
        self.answered = None;
        Some(Msg::AniDbSearchRequested(query))
    }

    fn act_close(&mut self) -> Option<Msg> {
        Some(Msg::CloseModal)
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }
    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        use super::layout::{Presentation, PresentedRow};
        let message = if self.searching {
            "searching…"
        } else if self.answered.is_some() && self.results.is_empty() {
            "no matches"
        } else {
            ""
        };
        let data = Presentation::default()
            .text("title", format!("Link to AniDB — {}", self.entry_name))
            .text("message", message)
            .boolean("editing", true)
            .boolean("has-message", !message.is_empty())
            .boolean("has-results", message.is_empty());
        let rows: Vec<_> = self
            .results
            .iter()
            .map(|hit| PresentedRow {
                key: hit.series.0.to_string(),
                data: Presentation::default()
                    .text("title", &hit.title)
                    .text("matched", format!("({})", hit.matched))
                    .boolean("alias", hit.matched != hit.title)
                    .text("series", format!("a{}", hit.series.0))
                    .style("matched", theme::dim())
                    .style("series", theme::dim()),
                gap_after: false,
            })
            .collect();
        let Ok(scene) = renderer.arrange("anidb-search", area, &data) else {
            return;
        };
        let mut body_visible = false;
        scene.paint_with_slots(frame, |name, frame, area, style| match name {
            "editor" => self.editor.view(frame, area, style, renderer.color_depth()),
            "body" => {
                body_visible = true;
                let _ = renderer.paint_cursor_collection(
                    frame,
                    area,
                    "anidb-result",
                    &rows,
                    &mut self.cursor,
                    rows.len(),
                    style,
                );
            }
            _ => {}
        });
        if !body_visible {
            self.cursor.hide_all(rows.len());
        }
    }
}

passive_modal!(AniDbSearchModal);

impl AppComponent<Msg, NoUserEvent> for AniDbSearchModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        if let Some(key) = plain(ev)
            && self.cursor.nav(key, self.results.len())
        {
            return Some(Msg::None);
        }
        if let Some(msg) = SEARCH_KEYMAP.dispatch(self, ev) {
            return Some(msg);
        }
        // Everything else edits the query (which stales any results).
        self.editor.on(ev);
        Some(Msg::None)
    }
}

/// AniDB-search bindings (results navigation is the structural
/// ListCursor; query editing is the fall-through).
static SEARCH_KEYMAP: Keymap<AniDbSearchModal, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Search/Link")),
        action: AniDbSearchModal::act_enter,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Cancel")),
        action: AniDbSearchModal::act_close,
    },
]);

/// Offer plausible local copies for a missing now-playing file (proposal
/// 2026-08-31-local-copy-offer): with auto-download off there is no
/// automatic path to Ready, so when the playlist lands on a file this
/// client doesn't hold, the ranked same-episode / near-name library
/// files are offered for mapping. Enter maps the selected file exactly
/// like the `M` browser ([`Msg::FileMapped`] — filename-trusted, never
/// served); Esc dismisses and keeps today's behavior.
pub struct LocalCopyOfferModal {
    /// The missing now-playing playlist entry.
    pub file: Ed2kHash,
    /// The entry's filename (the match target, shown as the title).
    filename: String,
    /// Ranked candidates, strong evidence first.
    candidates: Vec<dessplay_core::local_copy::CopyCandidate>,
    cursor: ListCursor,
}

impl LocalCopyOfferModal {
    /// Open for a missing entry with its ranked candidates (never empty:
    /// the main loop only opens the modal when candidates exist).
    pub fn new(
        file: Ed2kHash,
        filename: String,
        candidates: Vec<dessplay_core::local_copy::CopyCandidate>,
    ) -> Self {
        Self {
            file,
            filename,
            candidates,
            cursor: ListCursor::default(),
        }
    }

    /// Keys for the keybinding bar.
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        let mut items = OFFER_KEYMAP.bar();
        items.insert(1, ("↑↓", "Pick"));
        items
    }

    fn act_enter(&mut self) -> Option<Msg> {
        let candidate = self.candidates.get(self.cursor.visible_index()?)?;
        Some(Msg::FileMapped {
            file: self.file,
            path: candidate.path.clone(),
        })
    }

    fn act_close(&mut self) -> Option<Msg> {
        Some(Msg::LocalCopyOfferDismissed(self.file))
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }
    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        use super::layout::{Presentation, PresentedRow};
        let data = Presentation::default()
            .text("title", "You don't have this file")
            .text("filename", &self.filename)
            .text(
                "note",
                "You may already have a copy — pick one to play it instead:",
            )
            .style("note", theme::dim());
        let rows: Vec<_> = self
            .candidates
            .iter()
            .map(|candidate| {
                let evidence = match candidate.evidence {
                    dessplay_core::local_copy::CopyEvidence::SameEpisode => "same episode",
                    dessplay_core::local_copy::CopyEvidence::NameMatch => "name match",
                };
                PresentedRow {
                    key: format!("{:?}", candidate.path),
                    data: Presentation::default()
                        .text("filename", &candidate.filename)
                        .text("evidence", evidence)
                        .style("evidence", theme::dim()),
                    gap_after: false,
                }
            })
            .collect();
        if let Ok(scene) = renderer.arrange("copy-dialog", area, &data) {
            let mut body_visible = false;
            scene.paint_with_slots(frame, |name, frame, area, style| {
                if name == "body" {
                    body_visible = true;
                    let _ = renderer.paint_cursor_collection(
                        frame,
                        area,
                        "copy-row",
                        &rows,
                        &mut self.cursor,
                        rows.len(),
                        style,
                    );
                }
            });
            if !body_visible {
                self.cursor.hide_all(rows.len());
            }
        }
    }
}

passive_modal!(LocalCopyOfferModal);

impl AppComponent<Msg, NoUserEvent> for LocalCopyOfferModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        if let Some(key) = plain(ev)
            && self.cursor.nav(key, self.candidates.len())
        {
            return Some(Msg::None);
        }
        OFFER_KEYMAP.dispatch(self, ev).or(Some(Msg::None))
    }
}

/// Local-copy offer bindings: pick or dismiss, nothing else — a stray
/// key must not answer a modal that opens under the user's hands.
static OFFER_KEYMAP: Keymap<LocalCopyOfferModal, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Use file")),
        action: LocalCopyOfferModal::act_enter,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Dismiss")),
        action: LocalCopyOfferModal::act_close,
    },
]);

/// The changelog viewer (design.md, Changelog): pushed at startup with
/// the unseen days ("What's new"), or opened whole via `/changelog`.
/// Read-only — scroll and dismiss are the only verbs, and every other
/// key is swallowed (the startup push lands under the user's hands).
pub struct ChangelogModal {
    days: Vec<crate::changelog::ChangelogDay>,
    /// Persisted when the modal closes. Computed by the opener from the
    /// **full** changelog — never derived from `days`, whose first day
    /// may be the partially-unseen tail of a day already started.
    marker: crate::changelog::SeenMarker,
    /// Startup mode ("What's new") vs the full `/changelog` view.
    whats_new: bool,
    /// Item/source anchor retained through template reload and wrapping changes.
    scroll: super::layout::DocumentScroll,
}

impl ChangelogModal {
    /// Open over `days` (newest first, never empty — openers guard).
    pub fn new(
        days: Vec<crate::changelog::ChangelogDay>,
        marker: crate::changelog::SeenMarker,
        whats_new: bool,
    ) -> Self {
        Self {
            days,
            marker,
            whats_new,
            scroll: Default::default(),
        }
    }

    /// Keys for the keybinding bar.
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        let mut items = CHANGELOG_KEYMAP.bar();
        items.insert(0, ("↑↓", "Scroll"));
        items
    }

    fn act_close(&mut self) -> Option<Msg> {
        Some(Msg::ChangelogDismissed(self.marker))
    }

    fn rows(&self) -> Vec<super::layout::PresentedRow> {
        use super::layout::{Presentation, PresentedRow};
        let mut rows = Vec::new();
        for (day_index, day) in self.days.iter().enumerate() {
            let date = day.date.format("%Y-%m-%d").to_string();
            rows.push(PresentedRow {
                key: format!("{date}/header"),
                data: Presentation::default()
                    .text("date", &date)
                    .boolean("day", true)
                    .style("date", Style::default().add_modifier(Modifier::BOLD)),
                gap_after: day.entries.is_empty() && day_index + 1 < self.days.len(),
            });
            for (index, entry) in day.entries.iter().enumerate() {
                rows.push(PresentedRow {
                    key: format!("{date}/{index}"),
                    data: Presentation::default()
                        .boolean("entry", true)
                        .text("bullet", "-")
                        .text(
                            "category",
                            entry
                                .category
                                .as_ref()
                                .map(|category| format!("{category}:"))
                                .unwrap_or_default(),
                        )
                        .boolean("categorized", entry.category.is_some())
                        .text("body", &entry.text)
                        .style("category", theme::dim()),
                    gap_after: index + 1 == day.entries.len() && day_index + 1 < self.days.len(),
                });
            }
        }
        rows
    }
    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }
    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        let data = super::layout::Presentation::default()
            .text(
                "title",
                if self.whats_new {
                    "What's new"
                } else {
                    "Changelog"
                },
            )
            .text("ok", "[ OK ]")
            .style("ok", theme::highlight_style());
        let rows = self.rows();
        if let Ok(scene) = renderer.arrange("changelog", area, &data) {
            scene.paint_with_slots(frame, |name, frame, area, style| {
                if name == "body" {
                    let _ = renderer.paint_document(
                        frame,
                        area,
                        "changelog-row",
                        &rows,
                        &mut self.scroll,
                        style,
                    );
                }
            });
        }
    }
}

passive_modal!(ChangelogModal);

impl AppComponent<Msg, NoUserEvent> for ChangelogModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        // Scrolling requests measured rows; the renderer retains the source anchor.
        const PAGE: i64 = 10;
        match plain(ev) {
            Some(Key::Up) => self.scroll.advance(-1),
            Some(Key::Down) => self.scroll.advance(1),
            Some(Key::PageUp) => self.scroll.advance(-PAGE),
            Some(Key::PageDown) => self.scroll.advance(PAGE),
            _ => return CHANGELOG_KEYMAP.dispatch(self, ev).or(Some(Msg::None)),
        }
        Some(Msg::None)
    }
}

/// Changelog bindings: dismiss (Enter is the [ OK ] button, Esc the
/// conventional close), nothing else — the startup push opens under the
/// user's hands, so a stray key must not answer it. Both keys do the
/// same harmless thing, so an accidental Enter costs nothing.
static CHANGELOG_KEYMAP: Keymap<ChangelogModal, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "OK")),
        action: ChangelogModal::act_close,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Close")),
        action: ChangelogModal::act_close,
    },
]);

/// Fast path for the group's renaming culture (design.md, The List): a
/// minimal single-field editor for a List entry's `nero_name`, opened
/// with `n` in the Series pane's List mode. Two keystrokes to a rename;
/// the full edit modal stays the place for everything else.
pub struct NeroNameModal {
    /// The entry being renamed.
    pub id: ListEntryId,
    entry_name: String,
    editor: FieldEditor,
}

impl NeroNameModal {
    /// Open for an entry, prefilled with its current `nero_name`.
    pub fn new(id: ListEntryId, entry_name: String, current: Option<&str>) -> Self {
        Self {
            id,
            entry_name,
            editor: FieldEditor::new(current.unwrap_or_default()),
        }
    }

    /// Keys for the keybinding bar.
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        vec![("Enter", "Save"), ("Esc", "Cancel")]
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }
    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        let data = super::layout::Presentation::default()
            .text("title", format!("Nero's name — {}", self.entry_name))
            .text("note", "empty clears the name")
            .style("note", theme::dim());
        if let Ok(scene) = renderer.arrange("name-dialog", area, &data) {
            scene.paint_with_slots(frame, |name, frame, area, style| {
                if name == "editor" {
                    self.editor.view(frame, area, style, renderer.color_depth());
                }
            });
        }
    }
}

passive_modal!(NeroNameModal);

impl AppComponent<Msg, NoUserEvent> for NeroNameModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        match self.editor.on(ev) {
            // Same normalization as the full editor's NeroName row:
            // trimmed, and empty means "no Nero name".
            Some(true) => {
                let value = self.editor.text().trim().to_string();
                Some(Msg::NeroNameSaved(
                    self.id,
                    (!value.is_empty()).then_some(value),
                ))
            }
            Some(false) => Some(Msg::CloseModal),
            None => Some(Msg::None),
        }
    }
}

passive_modal!(ListEditModal);

impl AppComponent<Msg, NoUserEvent> for ListEditModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        match self.form.on(ev) {
            FormEvent::Handled => Some(Msg::None),
            FormEvent::Out(msg) => Some(msg),
            FormEvent::Cancelled => Some(Msg::CloseModal),
            FormEvent::Ignored => None,
        }
    }
}

/// One pending Nyaa import shown when the search modal is reopened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NyaaActiveImport {
    /// Local pending-import identity.
    pub id: crate::torrent::engine::TorrentImportId,
    /// Payload filename.
    pub filename: String,
    /// Current work stage.
    pub stage: crate::actors::file::NyaaImportStage,
    /// Completed bytes in the current stage.
    pub done_bytes: u64,
    /// Total bytes in the current stage.
    pub total_bytes: u64,
}

/// Search Nyaa for a single-file anime torrent or manage active imports.
pub struct NyaaSearchModal {
    after: Option<PlaylistEntryId>,
    editor: FieldEditor,
    answered: Option<String>,
    results: Vec<crate::torrent::nyaa::NyaaBrowseResult>,
    error: Option<String>,
    search: Option<(u64, crate::torrent::nyaa::NyaaSearchProgress)>,
    checked: std::collections::BTreeSet<usize>,
    history: Vec<String>,
    history_pos: Option<usize>,
    draft: String,
    active: Vec<NyaaActiveImport>,
    showing_active: bool,
    cursor: ListCursor,
    active_rows: super::layout::RenderedCollection,
    active_stop_rects: Vec<(crate::torrent::engine::TorrentImportId, Rect)>,
}

impl NyaaSearchModal {
    /// Open on active imports when any exist, otherwise on an empty query.
    pub fn new(
        after: Option<PlaylistEntryId>,
        active: Vec<NyaaActiveImport>,
        history: Vec<String>,
    ) -> Self {
        let showing_active = !active.is_empty();
        Self {
            after,
            editor: FieldEditor::new(""),
            answered: None,
            results: Vec::new(),
            error: None,
            search: None,
            checked: Default::default(),
            history,
            history_pos: None,
            draft: String::new(),
            active,
            showing_active,
            cursor: ListCursor::default(),
            active_rows: super::layout::RenderedCollection::default(),
            active_stop_rects: Vec::new(),
        }
    }

    /// Deliver a search answer, dropping stale or no-longer-visible replies.
    pub fn set_results(
        &mut self,
        request_id: u64,
        query: &str,
        result: Result<Vec<crate::torrent::nyaa::NyaaBrowseResult>, String>,
    ) {
        if self.search.map(|(id, _)| id) != Some(request_id)
            || query != self.editor.text()
            || self.showing_active
        {
            return;
        }
        self.answered = Some(query.to_string());
        match result {
            Ok(results) => {
                self.results = results;
                self.error = None;
            }
            Err(error) => {
                self.results.clear();
                self.error = Some(error);
            }
        }
        self.search = None;
        self.checked.clear();
        self.cursor.reset();
    }

    /// Replace the active-import rows from the UI's authoritative local map.
    pub fn set_active(&mut self, active: Vec<NyaaActiveImport>) {
        self.active = active;
        if self.showing_active && self.active.is_empty() {
            self.showing_active = false;
        }
        let len = self.row_count();
        self.cursor.clamp(len);
    }

    /// Context-sensitive bindings for search versus active-import mode.
    pub fn keybindings(&self) -> Vec<(&'static str, &'static str)> {
        let mut items = if self.showing_active {
            NYAA_ACTIVE_KEYMAP.bar()
        } else {
            NYAA_SEARCH_KEYMAP.bar()
        };
        items.insert(
            1,
            (
                "↑↓",
                if self.has_results() || self.showing_active {
                    "Pick"
                } else {
                    "History"
                },
            ),
        );
        if self.has_results() {
            items.insert(2, ("Space", "Check"));
            items.insert(3, ("Tab", "Edit query"));
        }
        items
    }

    fn has_results(&self) -> bool {
        self.answered.is_some() && !self.results.is_empty()
    }

    fn query_editable(&self) -> bool {
        !self.showing_active && !self.has_results()
    }

    fn showing_history(&self) -> bool {
        !self.showing_active
            && self.search.is_none()
            && self.answered.is_none()
            && (self.editor.text().is_empty() || self.history_pos.is_some())
    }

    fn row_count(&self) -> usize {
        if self.showing_active {
            self.active.len()
        } else if self.showing_history() {
            self.history.len()
        } else {
            self.results.len()
        }
    }

    fn clear_search(&mut self) {
        self.search = None;
        self.answered = None;
        self.results.clear();
        self.checked.clear();
        self.error = None;
        self.cursor = ListCursor::default();
    }

    /// Attach the UI-allocated identity before any asynchronous replies arrive.
    pub fn begin_search(&mut self, request_id: u64) {
        self.search = Some((
            request_id,
            crate::torrent::nyaa::NyaaSearchProgress::Fetching,
        ));
    }

    /// Late progress cannot revive finished, edited, or replaced searches.
    pub fn set_search_progress(
        &mut self,
        request_id: u64,
        progress: crate::torrent::nyaa::NyaaSearchProgress,
    ) {
        if let Some((id, current)) = &mut self.search
            && *id == request_id
        {
            *current = progress;
        }
    }

    fn recall_position(&mut self, pos: Option<usize>) {
        if self.history_pos.is_none() {
            self.draft = self.editor.text();
        }
        self.clear_search();
        self.history_pos = pos;
        self.editor.input.set_text(
            pos.and_then(|i| self.history.get(i))
                .map(String::as_str)
                .unwrap_or(&self.draft),
        );
        self.cursor.set(pos.unwrap_or(0));
    }

    fn recall(&mut self, older: bool) {
        if self.history.is_empty() {
            return;
        }
        let pos = match (self.history_pos, older) {
            (None, true) => Some(0),
            (Some(pos), true) => Some((pos + 1).min(self.history.len() - 1)),
            (Some(0), false) => None,
            (Some(pos), false) => Some(pos - 1),
            (None, false) => return,
        };
        self.recall_position(pos);
    }

    fn act_enter(&mut self) -> Option<Msg> {
        if self.showing_active || self.search.is_some() {
            return Some(Msg::None);
        }
        if self.has_results() {
            let results = if self.checked.is_empty() {
                self.results
                    .get(self.cursor.visible_index()?)
                    .cloned()
                    .into_iter()
                    .collect()
            } else {
                self.checked
                    .iter()
                    .filter_map(|&i| self.results.get(i).cloned())
                    .collect()
            };
            return Some(Msg::NyaaResultsChosen {
                results,
                after: self.after,
            });
        }
        if self.editor.text().trim().is_empty() {
            // Choosing a recent query only recalls it; a second Enter searches.
            if self.showing_history()
                && let Some(index) = self.cursor.visible_index()
                && index < self.history.len()
            {
                self.recall_position(Some(index));
            }
            return Some(Msg::None);
        }
        let query = self.editor.text().trim().to_string();
        self.clear_search();
        self.editor.input.set_text(&query);
        self.history_pos = None;
        self.draft.clear();
        crate::torrent::nyaa::remember_search(&mut self.history, &query);
        Some(Msg::NyaaSearchRequested(query))
    }

    fn act_close(&mut self) -> Option<Msg> {
        Some(Msg::CloseModal)
    }

    fn act_new_search(&mut self) -> Option<Msg> {
        self.showing_active = false;
        self.clear_search();
        self.editor.input.set_text("");
        self.history_pos = None;
        self.draft.clear();
        Some(Msg::NewNyaaSearch)
    }

    /// Handle mouse input in the Nyaa modal (clicking `[Stop]` or a row in
    /// the active-imports view, or scrolling the active list).
    pub fn mouse(&mut self, mouse: tuirealm::event::MouseEvent) -> Option<Msg> {
        use tuirealm::event::{MouseButton, MouseEventKind};
        if !self.showing_active {
            return None;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = tuirealm::ratatui::layout::Position::new(mouse.column, mouse.row);
                if let Some((id, _)) = self
                    .active_stop_rects
                    .iter()
                    .find(|(_, rect)| rect.contains(pos))
                {
                    return Some(Msg::CancelNyaaImport(*id));
                }
                if let Some(index) = self.active_rows.hit(mouse.column, mouse.row) {
                    self.cursor.set(index);
                }
                None
            }
            MouseEventKind::ScrollUp => {
                self.cursor.nav(Key::Up, self.active.len());
                None
            }
            MouseEventKind::ScrollDown => {
                self.cursor.nav(Key::Down, self.active.len());
                None
            }
            _ => None,
        }
    }

    fn act_cancel_import(&mut self) -> Option<Msg> {
        self.active
            .get(self.cursor.visible_index()?)
            .map(|row| Msg::CancelNyaaImport(row.id))
    }

    fn render(&mut self, frame: &mut Frame, area: Rect) {
        if let Ok(bundle) = super::layout::LayoutBundle::builtin() {
            self.render_layout(frame, area, &mut super::layout::Renderer::new(bundle));
        }
    }
    pub(crate) fn render_layout(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        renderer: &mut super::layout::Renderer,
    ) {
        use super::layout::{Presentation, PresentedRow};
        let progress_message = match self.search {
            Some((_, crate::torrent::nyaa::NyaaSearchProgress::Fetching)) => {
                "Fetching Nyaa search results…".to_string()
            }
            Some((_, crate::torrent::nyaa::NyaaSearchProgress::Inspecting { done, total })) => {
                format!("Inspecting torrent metadata: {done}/{total}")
            }
            None => String::new(),
        };
        let message = if self.showing_active {
            ""
        } else if self.search.is_some() {
            &progress_message
        } else if let Some(error) = &self.error {
            error
        } else if self.answered.is_some() && self.results.is_empty() {
            "no single-file matches"
        } else {
            ""
        };
        let mut data = Presentation::default()
            .text(
                "title",
                if self.showing_active {
                    "Nyaa imports"
                } else {
                    "Search Nyaa — Anime"
                },
            )
            .text("message", message)
            .boolean("editing", !self.showing_active)
            .boolean("has-message", !message.is_empty())
            .boolean("has-results", message.is_empty())
            .boolean(
                "has-history",
                self.showing_history() && !self.history.is_empty(),
            )
            .text(
                "history-label",
                "Recent searches — ↑↓ recall, then edit and Enter to search",
            )
            .boolean("has-selection", self.has_results())
            .text(
                "selection",
                format!(
                    "{} checked — Space toggles, Enter downloads, Tab edits query",
                    self.checked.len()
                ),
            );
        if let Some((_, crate::torrent::nyaa::NyaaSearchProgress::Inspecting { done, total })) =
            self.search
        {
            data = data.boolean("has-search-progress", true).progress(
                "search-progress",
                done as u64,
                total as u64,
            );
        }
        let rows: Vec<_> = if self.showing_active {
            self.active
                .iter()
                .map(|row| {
                    let stage = match row.stage {
                        crate::actors::file::NyaaImportStage::Downloading => "downloading",
                        crate::actors::file::NyaaImportStage::Hashing => "hashing",
                    };
                    let pct = row
                        .done_bytes
                        .saturating_mul(100)
                        .checked_div(row.total_bytes)
                        .unwrap_or(0);
                    PresentedRow {
                        key: format!("active/{:?}", row.id),
                        data: Presentation::default()
                            .boolean("active", true)
                            .text("filename", &row.filename)
                            .text("stage", stage)
                            .text("progress", format!("{pct}%"))
                            .text("stop", "[Stop]")
                            .style("stage", theme::dim())
                            .style("progress", theme::dim())
                            .style("stop", theme::tone_style(super::props::Tone::Blocked)),
                        gap_after: false,
                    }
                })
                .collect()
        } else if self.showing_history() {
            self.history
                .iter()
                .enumerate()
                .map(|(index, query)| PresentedRow {
                    key: format!("history/{index}"),
                    data: Presentation::default().text("filename", query),
                    gap_after: false,
                })
                .collect()
        } else {
            self.results
                .iter()
                .enumerate()
                .map(|(index, result)| PresentedRow {
                    key: format!("result/{}", result.chosen.info_hash),
                    data: Presentation::default()
                        .boolean("result", true)
                        .text(
                            "checkbox",
                            if self.checked.contains(&index) {
                                "[x]"
                            } else {
                                "[ ]"
                            },
                        )
                        .text("filename", &result.filename)
                        .text("title", &result.title)
                        .boolean("alias", result.title != result.filename)
                        .text("size", format!("{} MiB", result.size_bytes / (1024 * 1024)))
                        .text("seeders", format!("{} seeders", result.seeders))
                        .style("title", theme::dim())
                        .style("size", theme::dim())
                        .style("seeders", theme::dim()),
                    gap_after: false,
                })
                .collect()
        };
        self.active_rows = super::layout::RenderedCollection::default();
        self.active_stop_rects.clear();
        let Ok(scene) = renderer.arrange("nyaa-search", area, &data) else {
            return;
        };
        let mut body_visible = false;
        let query_editable = self.query_editable();
        let showing_active = self.showing_active;
        let active_ids: Vec<_> = self.active.iter().map(|row| row.id).collect();
        let mut active_rows = super::layout::RenderedCollection::default();
        let mut active_stop_rects = Vec::new();
        scene.paint_with_slots(frame, |name, frame, area, style| match name {
            "editor" => self.editor.input.render_content_styled(
                frame,
                area,
                query_editable,
                false,
                style,
                renderer.color_depth(),
            ),
            "body" => {
                body_visible = true;
                if let Ok((rendered, captured)) = renderer.paint_cursor_collection_with_binding(
                    frame,
                    area,
                    "nyaa-result",
                    &rows,
                    &mut self.cursor,
                    rows.len(),
                    style,
                    showing_active.then_some("stop"),
                ) && showing_active
                {
                    active_rows = rendered;
                    active_stop_rects = captured
                        .into_iter()
                        .filter_map(|(index, rect)| {
                            active_ids.get(index).copied().map(|id| (id, rect))
                        })
                        .collect();
                }
            }
            _ => {}
        });
        if body_visible {
            self.active_rows = active_rows;
            self.active_stop_rects = active_stop_rects;
        } else {
            self.cursor.hide_all(rows.len());
        }
    }
}

passive_modal!(NyaaSearchModal);

impl AppComponent<Msg, NoUserEvent> for NyaaSearchModal {
    fn on(&mut self, ev: &Event<NoUserEvent>) -> Option<Msg> {
        let len = self.row_count();
        if let Some(key) = plain(ev) {
            if self.query_editable() && matches!(key, Key::Up | Key::Down) {
                self.recall(key == Key::Up);
                return Some(Msg::None);
            }
            if self.cursor.nav(key, len) {
                if self.showing_history()
                    && let Some(index) = self.cursor.visible_index()
                    && index < self.history.len()
                {
                    self.recall_position(Some(index));
                }
                return Some(Msg::None);
            }
            if !self.showing_active && self.has_results() {
                if key == Key::Char(' ') {
                    if let Some(index) = self.cursor.visible_index()
                        && index < self.results.len()
                        && !self.checked.remove(&index)
                    {
                        self.checked.insert(index);
                    }
                    return Some(Msg::None);
                }
                if key == Key::Tab {
                    self.clear_search();
                    return Some(Msg::None);
                }
            }
        }
        let keymap = if self.showing_active {
            &NYAA_ACTIVE_KEYMAP
        } else {
            &NYAA_SEARCH_KEYMAP
        };
        if let Some(msg) = keymap.dispatch(self, ev) {
            return Some(msg);
        }
        // Result selection owns input until Tab clears it. Gate the shared editor,
        // including paste and readline commands, rather than individual keys.
        if self.query_editable() {
            let before = self.editor.text();
            self.editor.on(ev);
            if self.editor.text() != before {
                self.clear_search();
                if let Some(pos) = self.history_pos {
                    self.cursor.set(pos);
                }
            }
        }
        Some(Msg::None)
    }
}

static NYAA_SEARCH_KEYMAP: Keymap<NyaaSearchModal, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Plain(Key::Enter),
        bar: Some(("Enter", "Search/Add")),
        action: NyaaSearchModal::act_enter,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Close")),
        action: NyaaSearchModal::act_close,
    },
]);

static NYAA_ACTIVE_KEYMAP: Keymap<NyaaSearchModal, Msg> = Keymap(&[
    Binding {
        pattern: KeyPattern::Char('s'),
        bar: Some(("s", "Search")),
        action: NyaaSearchModal::act_new_search,
    },
    Binding {
        pattern: KeyPattern::Char('d'),
        bar: Some(("d", "Cancel")),
        action: NyaaSearchModal::act_cancel_import,
    },
    Binding {
        pattern: KeyPattern::Plain(Key::Esc),
        bar: Some(("Esc", "Close")),
        action: NyaaSearchModal::act_close,
    },
]);

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    #[test]
    fn authored_name_editor_chrome_and_color_reach_the_text_primitive() {
        use crate::ui::layout::{LayoutBundle, Renderer};
        use tuirealm::ratatui::{Terminal, backend::TestBackend, layout::Rect, style::Color};
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("templates")).unwrap();
        std::fs::write(directory.path().join("templates/name.xml"), r#"<templates version="1"><template name="name-dialog"><slot name="editor" style="height: 1lh; color: red"/></template></templates>"#).unwrap();
        let mut renderer = Renderer::new(LayoutBundle::load(directory.path()).unwrap());
        let mut modal = super::NeroNameModal::new(
            dessplay_core::types::ListEntryId(1),
            "Entry".into(),
            Some("Visible"),
        );
        let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
        terminal
            .draw(|frame| modal.render_layout(frame, Rect::new(3, 2, 20, 4), &mut renderer))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(3, 2)].symbol(), "V");
        assert_eq!(terminal.backend().buffer()[(3, 2)].fg, Color::Red);
    }

    use tuirealm::event::{KeyEvent, KeyModifiers};
    use tuirealm::ratatui::Terminal;
    use tuirealm::ratatui::backend::TestBackend;
    use tuirealm::testing::buffer_to_string;

    use super::props::EpisodeCopy;
    use super::*;
    use dessplay_core::types::UserId;

    /// Render just the browser (a passive modal, so `Component::view` is
    /// `render`) to a buffer string for insta snapshots.
    fn render(browser: &mut EpisodeBrowser, width: u16, height: u16) -> String {
        buffer_to_string(&render_buffer(browser, width, height))
    }

    fn render_buffer(
        browser: &mut EpisodeBrowser,
        width: u16,
        height: u16,
    ) -> tuirealm::ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| browser.render(frame, frame.area()))
            .unwrap()
            .buffer
            .clone()
    }

    fn row_y(buffer: &tuirealm::ratatui::buffer::Buffer, text: &str) -> Option<u16> {
        (0..buffer.area.height).find(|&y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .contains(text)
        })
    }

    fn enter() -> Event<NoUserEvent> {
        Event::Keyboard(KeyEvent {
            code: Key::Enter,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn hash(i: u8) -> Ed2kHash {
        Ed2kHash([i; 16])
    }

    fn down() -> Event<NoUserEvent> {
        Event::Keyboard(KeyEvent {
            code: Key::Down,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn char_key(c: char) -> Event<NoUserEvent> {
        Event::Keyboard(KeyEvent {
            code: Key::Char(c),
            modifiers: KeyModifiers::NONE,
        })
    }

    fn tab() -> Event<NoUserEvent> {
        Event::Keyboard(KeyEvent {
            code: Key::Tab,
            modifiers: KeyModifiers::NONE,
        })
    }

    /// A single-copy episode row, unnumbered and unwatched (the common
    /// shape before Phase 15's grouping/holders/muting apply).
    fn single(hash: Ed2kHash, filename: &str) -> EpisodeRow {
        EpisodeRow::Single {
            episode: None,
            copy: EpisodeCopy {
                hash,
                filename: filename.into(),
                holders: vec![],
                watched: false,
                episode_key: None,
            },
        }
    }

    fn season(title: &str, episodes: Vec<EpisodeRow>) -> Season {
        Season::new(
            title.into(),
            episodes,
            &std::collections::BTreeMap::new(),
            &dessplay_core::CrdtState::new().view(),
        )
    }

    #[test]
    fn enter_cycles_cache_retention_field() {
        let mut modal = SettingsModal::new(crate::config::Settings::default(), vec![]);
        // Default retention is one week.
        assert_eq!(
            modal.form.model.settings.cache_retention,
            crate::config::CacheRetention::default()
        );
        modal.switch_category(true);
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::CacheRetention));
        modal.on(&enter());
        assert_eq!(
            modal.form.model.settings.cache_retention,
            crate::config::CacheRetention::default().next()
        );
    }

    #[test]
    fn enter_toggles_torrent_field() {
        let mut modal = SettingsModal::new(crate::config::Settings::default(), vec![]);
        // Default off; the row's Enter flips it on.
        assert!(!modal.form.model.settings.torrent_enabled);
        modal.switch_category(true);
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::TorrentEnabled));
        modal.on(&enter());
        assert!(modal.form.model.settings.torrent_enabled);
        assert_eq!(modal.form.selected_row(), Some(SettingId::TorrentEnabled));
    }

    #[test]
    fn archive_subdirectory_toggle_is_saved() {
        let mut modal = saveable_settings();
        modal.switch_category(true);
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::ArchiveSubdirectory));
        assert!(modal.form.model.settings.archive_subdirectory);
        modal.on(&enter());
        assert!(!modal.form.model.settings.archive_subdirectory);
        let Some(Msg::SettingsSaved(settings, _)) =
            modal.on(&key(Key::Char('S'), KeyModifiers::SHIFT))
        else {
            panic!("expected settings save");
        };
        assert!(!settings.archive_subdirectory);
    }

    #[test]
    fn auto_archive_toggle_defaults_off_and_is_saved() {
        let mut modal = saveable_settings();
        modal.switch_category(true);
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::AutoArchive));
        assert!(!modal.form.model.settings.auto_archive);
        modal.on(&enter());
        assert!(modal.form.model.settings.auto_archive);
        let Some(Msg::SettingsSaved(settings, _)) =
            modal.on(&key(Key::Char('S'), KeyModifiers::SHIFT))
        else {
            panic!("expected settings save");
        };
        assert!(settings.auto_archive);
    }

    #[test]
    fn enter_opens_season_then_chooses_episode() {
        let seasons = vec![
            season("S1", vec![single(hash(1), "ep1")]),
            season("S2", vec![single(hash(2), "ep2")]),
        ];
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        // Two seasons: starts on the season list; Enter opens season 0.
        assert_eq!(browser.on(&enter()), Some(Msg::None));
        // Now on the episode list; Enter chooses the selected episode.
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::EpisodeChosen {
                hash: hash(1),
                after: None,
            })
        );
    }

    #[test]
    fn directory_picker_prepends_select_and_parent() {
        // The media-root picker surfaces "[Select]" and ".." as the first
        // two rows, with the cursor on "[Select]".
        let browser = FileBrowser::for_directory();
        assert_eq!(browser.cursor.index(), 0);
        assert!(matches!(browser.entries[0].kind, RowKind::Select));
        assert_eq!(browser.entries[0].name, "[Select]");
        assert!(matches!(browser.entries[1].kind, RowKind::Parent));
        assert_eq!(browser.entries[1].name, "..");
        // Enter on "[Select]" confirms the current directory.
        let mut browser = FileBrowser::for_directory();
        assert!(matches!(browser.on(&enter()), Some(Msg::DirChosen(_))));
    }

    #[test]
    fn directory_picker_ascends_above_home() {
        // Regression: the media-root picker must reach directories outside
        // $HOME, so ".." walks up to the real filesystem parent rather than
        // stopping at the (home-only) roots boundary.
        let mut browser = FileBrowser::for_directory();
        let home = dirs::home_dir().unwrap();
        assert_eq!(browser.cwd.as_deref(), Some(home.as_path()));
        assert!(browser.ascend());
        assert_eq!(browser.cwd.as_deref(), home.parent());
    }

    #[cfg(unix)]
    #[test]
    fn directory_picker_follows_symlinked_directories() {
        // A symlink to a directory must list as a navigable directory, not a
        // dead non-dir row.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("real")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real"), tmp.path().join("link")).unwrap();

        let browser = FileBrowser::for_mapping(
            vec![tmp.path().to_path_buf()],
            hash(1),
            "target.mkv".into(),
            Some(tmp.path().to_path_buf()),
            BrowserLibrary::default(),
        );
        let link = browser.entries.iter().find(|r| r.name == "link").unwrap();
        assert!(link.is_dir, "symlinked directory must list as a directory");
    }

    /// A library over one root ("<tmp>/Anime") with a deep file and a
    /// shallow one; hash(1) is watched.
    fn library(root: &Path) -> BrowserLibrary {
        BrowserLibrary::new(
            &[root.to_path_buf()],
            vec![
                (
                    root.join("Purgatory").join("Haibane Renmei").join("e1.mkv"),
                    hash(1),
                    1_000,
                ),
                (root.join("Frieren").join("f1.mkv"), hash(2), 2_000),
            ],
            [hash(1)].into_iter().collect(),
        )
    }

    #[test]
    fn search_lists_directories_first_as_relative_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Anime");
        let mut browser = FileBrowser::for_file(vec![root.clone()], None, library(&root));
        for c in "haibane".chars() {
            browser.on(&key(Key::Char(c), KeyModifiers::NONE));
        }
        // The deep directory matches by substring, case-insensitively,
        // and lists before the matching file; both display as
        // root-relative paths.
        let names: Vec<&str> = browser.entries.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Anime/Purgatory/Haibane Renmei",
                "Anime/Purgatory/Haibane Renmei/e1.mkv",
            ]
        );
        assert!(browser.entries[0].is_dir);
        assert!(!browser.entries[1].is_dir);
        // The watched file is greyed (the playlist's muting, here too).
        assert!(browser.entries[1].watched);
    }

    /// design.md #8: `Tab` toggles Alphabetical <-> Newest in the
    /// directory listing. Names are chosen so alphabetical and
    /// newest-mtime orders disagree (`aaa_old` sorts first alphabetically
    /// but has the older mtime), and with no library index at all — this
    /// is the live-stat fallback path (a freshly landed, not-yet-hashed
    /// file), not the index lookup.
    #[test]
    fn tab_toggles_sort_and_reorders_files_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Anime");
        std::fs::create_dir_all(&root).unwrap();
        let old_path = root.join("aaa_old.mkv");
        let new_path = root.join("zzz_new.mkv");
        std::fs::write(&old_path, b"x").unwrap();
        std::fs::write(&new_path, b"x").unwrap();
        let now = std::time::SystemTime::now();
        std::fs::File::open(&old_path)
            .unwrap()
            .set_modified(now - std::time::Duration::from_secs(3600))
            .unwrap();
        std::fs::File::open(&new_path)
            .unwrap()
            .set_modified(now)
            .unwrap();

        let mut browser =
            FileBrowser::for_file(vec![root.clone()], None, BrowserLibrary::default());
        // No anchor: opens on the roots listing. Descend into the one root.
        browser.on(&enter());
        let names =
            |b: &FileBrowser| -> Vec<String> { b.entries.iter().map(|r| r.name.clone()).collect() };
        assert_eq!(
            names(&browser),
            vec!["aaa_old.mkv", "zzz_new.mkv"],
            "default sort is alphabetical"
        );
        assert_eq!(browser.on(&tab()), Some(Msg::ToggleBrowserSort));
        assert_eq!(
            names(&browser),
            vec!["zzz_new.mkv", "aaa_old.mkv"],
            "Newest sort must put the freshest mtime first"
        );
        assert_eq!(browser.sort(), super::props::BrowserSort::Newest);
        // Toggling again returns to alphabetical.
        browser.on(&tab());
        assert_eq!(names(&browser), vec!["aaa_old.mkv", "zzz_new.mkv"]);
    }

    /// The same toggle re-orders recursive search results too, using the
    /// library index's mtime (not a live stat — these paths never existed
    /// on disk in this test).
    #[test]
    fn tab_toggles_sort_in_search_results() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Anime");
        let library = BrowserLibrary::new(
            std::slice::from_ref(&root),
            vec![
                (root.join("aaa_old.mkv"), hash(1), 1_000),
                (root.join("zzz_new.mkv"), hash(2), 9_000),
            ],
            Default::default(),
        );
        let mut browser = FileBrowser::for_file(vec![root], None, library);
        // `_` matches both filenames but not the implied "Anime" root
        // directory row, keeping this a pure two-file comparison.
        browser.on(&char_key('_'));
        let names =
            |b: &FileBrowser| -> Vec<String> { b.entries.iter().map(|r| r.name.clone()).collect() };
        assert_eq!(
            names(&browser),
            vec!["Anime/aaa_old.mkv", "Anime/zzz_new.mkv"]
        );
        browser.on(&tab());
        assert_eq!(
            names(&browser),
            vec!["Anime/zzz_new.mkv", "Anime/aaa_old.mkv"]
        );
    }

    #[test]
    fn search_esc_clears_and_backspace_deletes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Anime");
        std::fs::create_dir_all(&root).unwrap();
        let mut browser = FileBrowser::for_file(vec![root.clone()], None, library(&root));
        browser.on(&key(Key::Char('f'), KeyModifiers::NONE));
        browser.on(&key(Key::Char('x'), KeyModifiers::NONE));
        // "fx" matches nothing.
        assert!(browser.entries.is_empty());
        // Backspace edits the filter (it must not ascend while searching).
        browser.on(&key(Key::Backspace, KeyModifiers::NONE));
        assert_eq!(
            browser.entries.iter().filter(|r| !r.is_dir).count(),
            1,
            "\"f\" matches the Frieren file"
        );
        // Esc clears the search (it must not close the modal) and
        // returns to the directory listing.
        assert_eq!(
            browser.on(&key(Key::Esc, KeyModifiers::NONE)),
            Some(Msg::None)
        );
        assert!(!browser.searching());
    }

    #[test]
    fn search_enter_on_directory_clears_and_browses_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Anime");
        let deep = root.join("Purgatory").join("Haibane Renmei");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("e1.mkv"), b"x").unwrap();
        let mut browser = FileBrowser::for_file(vec![root.clone()], None, library(&root));
        for c in "haibane".chars() {
            browser.on(&key(Key::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(browser.on(&enter()), Some(Msg::None));
        assert!(!browser.searching());
        assert_eq!(browser.cwd.as_deref(), Some(deep.as_path()));
    }

    #[test]
    fn directory_picker_has_no_type_to_search() {
        // `s` must stay "select here" in the directory picker; typed
        // characters never start a search there.
        let mut browser = FileBrowser::for_directory();
        assert!(
            browser
                .on(&key(Key::Char('x'), KeyModifiers::NONE))
                .is_none()
        );
        assert!(!browser.searching());
    }

    #[test]
    fn add_browser_cursor_starts_on_the_anchor_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Anime");
        let dir = root.join("Frieren");
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["f1.mkv", "f2.mkv"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let library = BrowserLibrary::new(
            std::slice::from_ref(&root),
            vec![(dir.join("f2.mkv"), hash(2), 1_000)],
            Default::default(),
        );
        let browser = FileBrowser::for_file(
            vec![root.clone()],
            Some(PlaylistEntryId::File(hash(2))),
            library,
        );
        // Opened in the anchor's directory, cursor on the anchor itself.
        assert_eq!(browser.cwd.as_deref(), Some(dir.as_path()));
        assert_eq!(browser.entries[browser.cursor.index()].name, "f2.mkv");
    }

    /// Regression (2026-07-02, "Release that Witch ep 5"): the library
    /// index can hold stale rows — a file indexed loose in the root and
    /// later moved into a series directory keeps its old row until the
    /// scan prunes it. Anchor resolution took the first indexed copy by
    /// sort order (the vanished loose one), landing the browser in the
    /// media root with the cursor on nothing. It must skip paths that no
    /// longer exist and anchor on the copy that does.
    #[test]
    fn add_browser_anchor_skips_stale_index_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Videos");
        let dir = root.join("Fangkai Nage Nuwu (2026)");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ep5.mkv"), b"x").unwrap();
        // The stale row sorts first ("Videos/ep5.mkv" < "Videos/Fangkai…")
        // but its file is gone; only the moved copy exists.
        let library = BrowserLibrary::new(
            std::slice::from_ref(&root),
            vec![
                (root.join("ep5.mkv"), hash(5), 1_000),
                (dir.join("ep5.mkv"), hash(5), 2_000),
            ],
            Default::default(),
        );
        let browser = FileBrowser::for_file(
            vec![root.clone()],
            Some(PlaylistEntryId::File(hash(5))),
            library,
        );
        assert_eq!(browser.cwd.as_deref(), Some(dir.as_path()));
        assert_eq!(browser.entries[browser.cursor.index()].name, "ep5.mkv");
    }

    #[test]
    fn add_browser_without_local_anchor_opens_at_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Anime");
        std::fs::create_dir_all(&root).unwrap();
        let browser = FileBrowser::for_file(
            vec![root.clone()],
            Some(PlaylistEntryId::File(hash(9))), // not in the library
            library(&root),
        );
        assert_eq!(browser.cwd, None, "no local copy: the roots listing");
    }

    #[test]
    fn search_overflow_is_announced_not_silent() {
        let root = PathBuf::from("/anime");
        let files: Vec<(PathBuf, Ed2kHash, i64)> = (0..(super::SEARCH_CAP as u32 + 10))
            .map(|i| {
                (
                    root.join(format!("show{i}/ep{i}.mkv")),
                    Ed2kHash({
                        let mut b = [0u8; 16];
                        b[..4].copy_from_slice(&i.to_le_bytes());
                        b
                    }),
                    i as i64,
                )
            })
            .collect();
        let library = BrowserLibrary::new(std::slice::from_ref(&root), files, Default::default());
        let mut browser = FileBrowser::for_file(vec![root], None, library);
        browser.on(&key(Key::Char('e'), KeyModifiers::NONE));
        assert_eq!(browser.entries.len(), super::SEARCH_CAP + 1);
        let last = browser.entries.last().unwrap();
        assert!(matches!(last.kind, RowKind::Note));
        assert!(last.name.contains("more"), "{}", last.name);
        // Enter on the note row does nothing.
        browser.cursor.set(super::SEARCH_CAP);
        assert_eq!(browser.on(&enter()), Some(Msg::None));
    }

    #[test]
    fn map_browser_accepts_dropped_file_outside_media_roots() {
        let media = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let dir_with_space = outside.path().join("My Show");
        std::fs::create_dir_all(&dir_with_space).unwrap();
        let file = dir_with_space.join("ep 01.mkv");
        std::fs::write(&file, b"video").unwrap();
        let canonical = std::fs::canonicalize(&file).unwrap();

        let mut browser = FileBrowser::for_mapping(
            vec![media.path().to_path_buf()],
            hash(7),
            "target.mkv".into(),
            None,
            BrowserLibrary::default(),
        );
        // Even with active filter text, dragging a single file maps it.
        browser.on(&key(Key::Char('x'), KeyModifiers::NONE));
        assert!(browser.searching());

        let escaped = file.display().to_string().replace(' ', "\\ ");
        assert_eq!(
            browser.on(&Event::Paste(escaped)),
            Some(Msg::FileMapped {
                file: hash(7),
                path: canonical,
            })
        );
    }

    #[test]
    fn map_browser_ignores_multi_file_drop_without_polluting_search() {
        let outside = tempfile::tempdir().unwrap();
        let f1 = outside.path().join("ep1.mkv");
        let f2 = outside.path().join("ep2.mkv");
        std::fs::write(&f1, b"a").unwrap();
        std::fs::write(&f2, b"b").unwrap();

        let mut browser = FileBrowser::for_mapping(
            vec![],
            hash(7),
            "target.mkv".into(),
            None,
            BrowserLibrary::default(),
        );
        let pasted = format!("{} {}", f1.display(), f2.display());
        assert_eq!(browser.on(&Event::Paste(pasted)), Some(Msg::None));
        assert!(
            !browser.searching(),
            "multi-file drop must not dump raw paths into the search filter"
        );
    }

    #[test]
    fn map_browser_non_file_paste_still_searches_library() {
        let root = PathBuf::from("/anime");
        let mut browser = FileBrowser::for_mapping(
            vec![root.clone()],
            hash(7),
            "target.mkv".into(),
            None,
            library(&root),
        );
        assert_eq!(browser.on(&Event::Paste("haibane".into())), Some(Msg::None));
        assert!(browser.searching());
        assert!(
            browser
                .entries
                .iter()
                .any(|row| row.name.contains("Haibane Renmei"))
        );
    }

    #[test]
    fn map_browser_vanished_start_dir_falls_back_to_roots() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("does-not-exist");
        let browser = FileBrowser::for_mapping(
            vec![root.path().to_path_buf()],
            hash(7),
            "target.mkv".into(),
            Some(missing),
            BrowserLibrary::default(),
        );
        assert_eq!(browser.cwd, None);
        assert_eq!(browser.entries.len(), 1);
        assert_eq!(browser.entries[0].path, root.path());
    }

    #[test]
    fn add_browser_accepts_dropped_files_outside_media_roots() {
        let media = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let f1 = outside.path().join("a.mkv");
        let f2 = outside.path().join("b.mkv");
        std::fs::write(&f1, b"a").unwrap();
        std::fs::write(&f2, b"b").unwrap();
        let c1 = std::fs::canonicalize(&f1).unwrap();
        let c2 = std::fs::canonicalize(&f2).unwrap();

        let anchor = Some(PlaylistEntryId::File(hash(3)));
        let mut browser = FileBrowser::for_file(
            vec![media.path().to_path_buf()],
            anchor,
            BrowserLibrary::default(),
        );
        let pasted = format!("'{}' '{}'", f1.display(), f2.display());
        assert_eq!(
            browser.on(&Event::Paste(pasted)),
            Some(Msg::FileChosen {
                paths: vec![c1, c2],
                after: anchor,
            })
        );
    }

    #[test]
    fn single_season_chooses_episode_directly() {
        let seasons = vec![season("S1", vec![single(hash(7), "ep")])];
        let mut browser = EpisodeBrowser::new("X".into(), seasons);
        // Single-season shortcut opens episodes immediately; Enter chooses.
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::EpisodeChosen {
                hash: hash(7),
                after: None,
            })
        );
    }

    #[test]
    fn episode_tree_snapshot() {
        // #31/#11: a numbered single copy (watched, muted), a multi-copy
        // episode (one copy watched with a holder, one not), and an
        // unnumbered file with no evidence it's the same episode as
        // anything else.
        let episodes = vec![
            EpisodeRow::Single {
                episode: Some("Episode 1".into()),
                copy: EpisodeCopy {
                    hash: hash(1),
                    filename: "[Judas] Frieren - 01.mkv".into(),
                    holders: vec![UserId::new("Kim")],
                    watched: true,
                    episode_key: None,
                },
            },
            EpisodeRow::Header {
                episode: "Episode 2".into(),
                watched: false,
            },
            EpisodeRow::Child(EpisodeCopy {
                hash: hash(2),
                filename: "[Judas] Frieren - 02.mkv".into(),
                holders: vec![UserId::new("Baughn"), UserId::new("Kim")],
                watched: false,
                episode_key: None,
            }),
            EpisodeRow::Child(EpisodeCopy {
                hash: hash(3),
                filename: "[SubGroup] Frieren - 02.mkv".into(),
                holders: vec![UserId::new("Nero")],
                watched: false,
                episode_key: None,
            }),
            single(hash(4), "extra_clip.mkv"),
        ];
        let seasons = vec![season("S1", episodes)];
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        browser.on(&enter()); // open the (only) season
        insta::assert_snapshot!(render(&mut browser, 80, 20));
    }

    #[test]
    fn episode_row_long_filename_clips_in_a_narrow_terminal() {
        let episodes = vec![EpisodeRow::Single {
            episode: Some("Episode 1".into()),
            copy: EpisodeCopy {
                hash: hash(1),
                filename: "[A-Very-Long-Release-Group-Name] Frieren at the Funeral - 01 (Long Subtitle Here) [1080p][HEVC].mkv".into(),
                holders: vec![UserId::new("Baughn"), UserId::new("Kim"), UserId::new("Nero")],
                watched: false,
                episode_key: None,
            },
        }];
        let seasons = vec![season("S1", episodes)];
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        browser.on(&enter());
        insta::assert_snapshot!(render(&mut browser, 40, 10));
    }

    /// A multi-copy episode row: `Header` then one `Child` per copy.
    fn header_and_children(episode: &str, copies: &[(Ed2kHash, &str)]) -> Vec<EpisodeRow> {
        let mut rows = vec![EpisodeRow::Header {
            episode: episode.into(),
            watched: false,
        }];
        rows.extend(copies.iter().map(|&(hash, filename)| {
            EpisodeRow::Child(EpisodeCopy {
                hash,
                filename: filename.into(),
                holders: vec![],
                watched: false,
                episode_key: None,
            })
        }));
        rows
    }

    /// `refresh` re-derives per-copy watched marks and holders from a
    /// fresh view, recomputes header muting (all copies watched) and the
    /// first-unwatched marker, and leaves row structure alone.
    #[test]
    fn refresh_updates_watched_holders_and_header_muting_in_place() {
        use dessplay_core::CrdtState;
        use dessplay_core::types::{ActorId, FileAvailability, SharedTimestamp, UserId};
        let rows = header_and_children("Episode 2", &[(hash(1), "a.mkv"), (hash(2), "b.mkv")]);
        let mut browser = EpisodeBrowser::new("X".into(), vec![season("S1", rows)]);

        // The fresh view: copy 1 group-watched, copy 2 personally
        // watched, and a holder appears for copy 2.
        let mut state = CrdtState::new();
        state.set_watched(ActorId::SERVER, SharedTimestamp(1), hash(1), true);
        state.set_file_availability(
            ActorId::SERVER,
            SharedTimestamp(2),
            UserId::new("kim"),
            hash(2),
            FileAvailability::Ready,
        );
        let personal = [(hash(2), 1)].into_iter().collect();
        browser.refresh(&state.view(), &personal);

        let season = &browser.seasons()[0];
        assert!(
            season.episodes.iter().all(|row| row.watched()),
            "both copies and the header must mute: {:?}",
            season
                .episodes
                .iter()
                .map(|r| r.watched())
                .collect::<Vec<_>>()
        );
        let EpisodeRow::Child(copy) = &season.episodes[2] else {
            panic!("row structure must be untouched");
        };
        assert_eq!(copy.holders, vec![UserId::new("kim")]);
        assert_eq!(season.first_unwatched, None);
    }

    #[test]
    fn header_row_is_not_selectable_but_children_are() {
        // #31: a multi-copy episode is a Header (no hash to pick) plus one
        // Child per file. Enter on the Header declines; Enter on a Child
        // chooses that specific copy.
        let episodes = header_and_children("Episode 3", &[(hash(1), "a.mkv"), (hash(2), "b.mkv")]);
        let seasons = vec![season("S1", episodes)];
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        browser.on(&enter()); // open the (only) season
        // Cursor starts on the Header row (index 0): Enter declines.
        assert_eq!(browser.on(&enter()), Some(Msg::None));
        browser.on(&down());
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::EpisodeChosen {
                hash: hash(1),
                after: None,
            })
        );
    }

    /// `w` on a copy toggles that file; `w` on a Header toggles the
    /// whole episode — every copy underneath, in one message (user
    /// decision 2026-08-17; a Header previously declined).
    #[test]
    fn w_key_toggles_a_copy_or_the_whole_episode_from_its_header() {
        let episodes = header_and_children("Episode 3", &[(hash(1), "a.mkv"), (hash(2), "b.mkv")]);
        let seasons = vec![season("S1", episodes)];
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        browser.on(&enter()); // open the season
        // On the Header: the episode = both copies.
        assert_eq!(
            browser.on(&char_key('w')),
            Some(Msg::ToggleEpisodeWatched {
                hashes: vec![hash(1), hash(2)]
            })
        );
        browser.on(&down());
        assert_eq!(
            browser.on(&char_key('w')),
            Some(Msg::ToggleEpisodeWatched {
                hashes: vec![hash(1)]
            })
        );
    }

    /// Marking an episode watched moves the cursor to the next
    /// episode's row (`w w w` catches up; Enter then queues the next
    /// one). The last episode has nowhere to go; unmarking stays put.
    #[test]
    fn w_key_moves_the_cursor_to_the_next_episode_when_marking() {
        let mut episodes =
            header_and_children("Episode 3", &[(hash(1), "a.mkv"), (hash(2), "b.mkv")]);
        episodes.push(single(hash(3), "ep4"));
        let mut browser = EpisodeBrowser::new("Frieren".into(), vec![season("S1", episodes)]);
        // On the header of episode 3: `w` marks both copies and lands on
        // episode 4 — the next Enter chooses it.
        assert_eq!(
            browser.on(&char_key('w')),
            Some(Msg::ToggleEpisodeWatched {
                hashes: vec![hash(1), hash(2)]
            })
        );
        assert_eq!(browser.cursor.index(), 3);
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::EpisodeChosen {
                hash: hash(3),
                after: None,
            })
        );
        // Last episode: nowhere further to jump.
        browser.on(&char_key('w'));
        assert_eq!(browser.cursor.index(), 3);
        // From a copy under a header, the jump is past the whole
        // episode, not to its sibling copy.
        browser.cursor.set(1);
        browser.on(&char_key('w'));
        assert_eq!(browser.cursor.index(), 3);

        // A row shown watched: `w` unmarks, and the cursor stays.
        let watched = EpisodeRow::Single {
            episode: None,
            copy: EpisodeCopy {
                hash: hash(1),
                filename: "ep1".into(),
                holders: vec![],
                watched: true,
                episode_key: None,
            },
        };
        let mut browser = EpisodeBrowser::new(
            "Frieren".into(),
            vec![season("S1", vec![watched, single(hash(2), "ep2")])],
        );
        browser.cursor.set(0);
        assert!(browser.on(&char_key('w')).is_some());
        assert_eq!(browser.cursor.index(), 0);
    }

    /// Opening a season from the season list uses the season's opening
    /// row: the copy of the first unwatched episode nearest the file
    /// actually played for the previous one (`props::opening_row`).
    #[test]
    fn opening_a_season_lands_on_the_copy_matching_the_last_played_file() {
        use dessplay_core::CrdtState;
        let mut episodes = vec![EpisodeRow::Single {
            episode: Some("Episode 1".into()),
            copy: EpisodeCopy {
                hash: hash(1),
                filename: "[A] Show - 01.mkv".into(),
                holders: vec![],
                watched: true,
                episode_key: None,
            },
        }];
        episodes.extend(header_and_children(
            "Episode 2",
            &[
                (hash(2), "[B] Show - 02.mkv"),
                (hash(3), "[A] Show - 02.mkv"),
            ],
        ));
        let personal = [(hash(1), 5)].into_iter().collect();
        let view = CrdtState::new().view();
        let s2 = Season::new("S2".into(), episodes, &personal, &view);
        assert_eq!(
            s2.first_unwatched,
            Some(1),
            "the `<` marker stays on the header"
        );
        assert_eq!(s2.opening_row, 3);
        let s1 = Season::new("S1".into(), vec![single(hash(9), "x")], &personal, &view);
        let mut browser = EpisodeBrowser::new("Show".into(), vec![s1, s2]);
        browser.on(&down());
        browser.on(&enter()); // open S2
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::EpisodeChosen {
                hash: hash(3),
                after: None,
            })
        );
    }

    /// `w` on a season row asks before marking every known file of the
    /// season (proposal 2026-08-28); the wrapped message sets the flag in
    /// one direction — mark, since not every row shows watched.
    #[test]
    fn w_on_a_season_row_asks_to_mark_all_of_it() {
        let seasons = vec![
            season("S1", vec![single(hash(1), "ep1"), single(hash(2), "ep2")]),
            season("S2", vec![single(hash(3), "ep3")]),
        ];
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        let Some(Msg::Confirm { prompt, then }) = browser.on(&char_key('w')) else {
            panic!("expected a confirmation");
        };
        assert_eq!(prompt, "Mark all 2 known files of S1 as watched?");
        assert_eq!(
            *then,
            Msg::SetEpisodesWatched {
                hashes: vec![hash(1), hash(2)],
                watched: true,
            }
        );
        // The confirm modal: `n` declines, `y` yields the wrapped message.
        let mut confirm = ConfirmModal::new(prompt.clone(), (*then).clone());
        assert_eq!(confirm.on(&char_key('n')), Some(Msg::CloseModal));
        assert_eq!(confirm.on(&char_key('x')), Some(Msg::None));
        assert_eq!(
            confirm.on(&char_key('y')),
            Some(Msg::Confirmed(then.clone()))
        );
        assert_eq!(confirm.on(&enter()), Some(Msg::Confirmed(then)));
    }

    /// A season whose every file shows watched unmarks instead — and a
    /// season with no files at all declines.
    #[test]
    fn w_on_a_fully_watched_season_offers_to_unmark() {
        let mut watched = single(hash(1), "ep1");
        if let EpisodeRow::Single { copy, .. } = &mut watched {
            copy.watched = true;
        }
        let seasons = vec![season("S1", vec![watched]), season("S2", vec![])];
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        let Some(Msg::Confirm { prompt, then }) = browser.on(&char_key('w')) else {
            panic!("expected a confirmation");
        };
        assert_eq!(prompt, "Unmark all 1 known files of S1 as watched?");
        assert_eq!(
            *then,
            Msg::SetEpisodesWatched {
                hashes: vec![hash(1)],
                watched: false,
            }
        );
        browser.on(&down());
        assert_eq!(browser.on(&char_key('w')), None, "nothing to mark");
    }

    /// The season list opens on the first season with something to
    /// watch — a known file nobody has watched, whether or not anyone
    /// advertises a copy right now — not on row 0 (proposal 2026-08-28).
    #[test]
    fn season_list_opens_on_the_first_watchable_season() {
        let done = |h: u8, name: &str| {
            let mut row = single(hash(h), name);
            if let EpisodeRow::Single { copy, .. } = &mut row {
                copy.watched = true;
            }
            row
        };
        let mut held = single(hash(3), "ep3");
        if let EpisodeRow::Single { copy, .. } = &mut held {
            copy.holders = vec![dessplay_core::types::UserId::new("kim")];
        }
        let seasons = vec![
            season("S1", vec![done(1, "ep1")]),
            season(
                "S2",
                vec![
                    done(2, "ep2"),
                    EpisodeRow::Header {
                        episode: "Episode 3".into(),
                        watched: true,
                    },
                ],
            ),
            // Unwatched but held by nobody right now: still something to watch.
            season("S3", vec![held]),
            season("S4", vec![single(hash(4), "ep4")]),
        ];
        let watchable: Vec<bool> = seasons.iter().map(|s| s.watchable).collect();
        assert_eq!(watchable, vec![false, false, true, true]);
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        assert_eq!(browser.cursor.index(), 2);
        browser.on(&enter());
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::EpisodeChosen {
                hash: hash(3),
                after: None,
            })
        );
    }

    /// The season list as a tree: branches indent under their parent and
    /// seasons with nothing to watch render dim.
    #[test]
    fn season_tree_snapshot() {
        use tuirealm::ratatui::Terminal;
        use tuirealm::ratatui::backend::TestBackend;
        let held = |h: u8, name: &str| {
            let mut row = single(hash(h), name);
            if let EpisodeRow::Single { copy, .. } = &mut row {
                copy.holders = vec![dessplay_core::types::UserId::new("kim")];
            }
            row
        };
        let seasons = vec![
            season("Girls und Panzer", vec![single(hash(1), "ep1")]),
            season(
                "Girls und Panzer: Kore ga Hontou no Anzio-sen desu!",
                vec![held(2, "ova")],
            )
            .at_depth(1),
            season("Girls und Panzer der Film", vec![held(3, "film")]),
        ];
        let mut browser = EpisodeBrowser::new("Girls und Panzer".into(), seasons);
        let mut terminal = Terminal::new(TestBackend::new(70, 9)).unwrap();
        terminal
            .draw(|frame| browser.render(frame, frame.area()))
            .unwrap();
        insta::assert_snapshot!(terminal.backend());
    }

    #[test]
    fn opening_a_season_places_the_cursor_on_the_first_unwatched_row() {
        // #11: episode 1 already watched, episode 2 is not -- the cursor
        // (and, per `first_unwatched`, the `<` marker) should land on
        // episode 2, not row 0.
        let watched_ep1 = EpisodeRow::Single {
            episode: None,
            copy: EpisodeCopy {
                hash: hash(1),
                filename: "ep1".into(),
                holders: vec![],
                watched: true,
                episode_key: None,
            },
        };
        let seasons = vec![season("S1", vec![watched_ep1, single(hash(2), "ep2")])];
        assert_eq!(seasons[0].first_unwatched, Some(1));
        let mut browser = EpisodeBrowser::new("Frieren".into(), seasons);
        // Single-season shortcut: already open, cursor pre-placed.
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::EpisodeChosen {
                hash: hash(2),
                after: None,
            })
        );
    }

    #[test]
    fn centers_long_list_inside_episode_browser() {
        let episodes = (0..20)
            .map(|i| single(hash(i), &format!("episode-{i:02}")))
            .collect();
        let mut browser = EpisodeBrowser::new("Frieren".into(), vec![season("S1", episodes)]);
        browser.cursor.set(10);

        let buffer = render_buffer(&mut browser, 40, 15);

        assert_eq!(row_y(&buffer, "episode-10"), Some(7));
    }

    #[test]
    fn centers_long_list_inside_embedded_search_results() {
        let mut modal = AniDbSearchModal::new(ListEntryId(1), "query".into());
        modal.set_results(
            "query",
            (0..20)
                .map(|i| AniDbSearchHit {
                    series: dessplay_core::types::AniDbSeriesId(i),
                    title: format!("series-{i:02}"),
                    matched: format!("series-{i:02}"),
                })
                .collect(),
        );
        modal.cursor.set(10);

        let mut terminal = Terminal::new(TestBackend::new(60, 25)).unwrap();
        let buffer = terminal
            .draw(|frame| modal.render(frame, frame.area()))
            .unwrap()
            .buffer
            .clone();

        assert_eq!(row_y(&buffer, "series-10"), Some(14));
    }
    #[test]
    #[allow(clippy::unwrap_used)]
    fn file_only_search_reordering_preserves_editor_and_link_target() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join("templates")).unwrap();
        std::fs::write(directory.path().join("templates/result.xml"), r#"<templates version="1"><template name="anidb-result"><column><text bind="series"/><text bind="title"/></column></template></templates>"#).unwrap();
        let mut modal = AniDbSearchModal::new(ListEntryId(1), "query".into());
        modal.set_results(
            "query",
            vec![AniDbSearchHit {
                series: dessplay_core::types::AniDbSeriesId(7),
                title: "Example title".into(),
                matched: "Example title".into(),
            }],
        );
        let mut renderer = super::super::layout::Renderer::new(
            super::super::layout::LayoutBundle::load(directory.path()).unwrap(),
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 25)).unwrap();
        terminal
            .draw(|frame| modal.render_layout(frame, frame.area(), &mut renderer))
            .unwrap();
        let number = row_y(terminal.backend().buffer(), "a7").unwrap();
        assert_eq!(
            row_y(terminal.backend().buffer(), "Example title"),
            Some(number + 1)
        );
        let editor = modal.editor.text();
        renderer.install(super::super::layout::LayoutBundle::builtin().unwrap());
        terminal
            .draw(|frame| modal.render_layout(frame, frame.area(), &mut renderer))
            .unwrap();
        assert_eq!(modal.editor.text(), editor);
        assert!(matches!(
            modal.act_enter(),
            Some(Msg::ListEntryLinked(
                ListEntryId(1),
                dessplay_core::types::AniDbSeriesId(7)
            ))
        ));
    }

    /// A SettingsModal with all the essentials filled in (saveable).
    fn saveable_settings() -> SettingsModal {
        let settings = Settings {
            username: Some("nero".into()),
            password: Some("hunter2".into()),
            ..Default::default()
        };
        SettingsModal::new(settings, vec![PathBuf::from("/anime")])
    }

    fn key(code: Key, modifiers: KeyModifiers) -> Event<NoUserEvent> {
        Event::Keyboard(KeyEvent { code, modifiers })
    }

    #[test]
    fn missing_essentials_lists_each_gap() {
        // A blank modal is missing all three; the hint names them in order.
        let blank = SettingsModal::new(Settings::default(), vec![]);
        assert_eq!(
            blank.form.model.missing_essentials(),
            vec!["a username", "a password", "a media root"]
        );
        assert!(blank.form.model.category_missing(SettingsCategory::Account));
        assert!(blank.form.model.category_missing(SettingsCategory::Files));
        assert!(
            !blank
                .form
                .model
                .category_missing(SettingsCategory::Playback)
        );
        assert!(!blank.form.model.category_missing(SettingsCategory::Irc));
        // Fill username + root; only the password remains.
        let settings = Settings {
            username: Some("nero".into()),
            ..Default::default()
        };
        let partial = SettingsModal::new(settings, vec![PathBuf::from("/anime")]);
        assert_eq!(partial.form.model.missing_essentials(), vec!["a password"]);
        // Fully populated: nothing missing, saveable.
        assert!(
            saveable_settings()
                .form
                .model
                .missing_essentials()
                .is_empty()
        );
        assert!(
            !saveable_settings()
                .form
                .model
                .category_missing(SettingsCategory::Account)
        );
    }

    #[test]
    fn media_roots_reorder_with_shift_jk() {
        // design.md and the code agree: media roots reorder with `J`/`K` (and
        // lowercase `j`/`k`), NOT Ctrl-J/Ctrl-K (which collide with LF in
        // terminals lacking the enhanced keyboard protocol). The cursor
        // follows the moved root, mirroring the playlist pane.
        let settings = Settings {
            username: Some("nero".into()),
            password: Some("hunter2".into()),
            ..Default::default()
        };
        let mut modal =
            SettingsModal::new(settings, vec![PathBuf::from("/a"), PathBuf::from("/b")]);
        modal.switch_category(true);
        modal.switch_category(true);
        let selected = SettingId::MediaRoot(PathBuf::from("/a"));
        assert!(modal.form.select_row(&selected));
        // `J` (shifted) moves it down; the cursor carries with it.
        assert_eq!(
            modal.on(&key(Key::Char('J'), KeyModifiers::SHIFT)),
            Some(Msg::None)
        );
        assert_eq!(
            modal.form.model.roots,
            vec![PathBuf::from("/b"), PathBuf::from("/a")]
        );
        assert_eq!(modal.form.selected_row(), Some(selected.clone()));
        // Lowercase `k` moves it back up.
        assert_eq!(
            modal.on(&key(Key::Char('k'), KeyModifiers::NONE)),
            Some(Msg::None)
        );
        assert_eq!(
            modal.form.model.roots,
            vec![PathBuf::from("/a"), PathBuf::from("/b")]
        );
        assert_eq!(modal.form.selected_row(), Some(selected));
    }

    /// Dragging a media root with the mouse previews it at the pointer
    /// and commits on release; the selection follows the root. Pressing
    /// another row only selects it, and a key mid-drag abandons the
    /// drag (design.md, Mouse support).
    #[test]
    fn media_roots_reorder_by_mouse_drag() {
        use tuirealm::event::{MouseButton, MouseEvent, MouseEventKind};
        let mouse = |kind, column, row| MouseEvent {
            kind,
            modifiers: KeyModifiers::NONE,
            column,
            row,
        };
        let render = |modal: &mut SettingsModal| {
            let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
            terminal
                .draw(|frame| modal.render(frame, frame.area()))
                .unwrap()
                .buffer
                .clone()
        };
        let roots = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let mut modal = SettingsModal::new(Settings::default(), roots(&["/aa", "/bb", "/cc"]));
        modal.switch_category(true);
        modal.switch_category(true);
        let buffer = render(&mut modal);
        let (top, bottom) = (
            row_y(&buffer, "/aa").unwrap(),
            row_y(&buffer, "/cc").unwrap(),
        );
        let column = (0..buffer.area.width)
            .find(|&x| buffer[(x, top)].symbol() == "/")
            .unwrap();

        // Grab /cc, drag it well above the list and off to the side: it
        // clamps to the head of the roots, not onto the rows above them.
        modal.mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            column,
            bottom,
        ));
        modal.mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 0, 0));
        let preview = render(&mut modal);
        assert_eq!(row_y(&preview, "/cc"), Some(top), "preview at the pointer");
        assert_eq!(
            modal.form.model.roots,
            roots(&["/aa", "/bb", "/cc"]),
            "uncommitted"
        );
        modal.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, 0));
        assert_eq!(modal.form.model.roots, roots(&["/cc", "/aa", "/bb"]));
        assert_eq!(
            modal.form.selected_row(),
            Some(SettingId::MediaRoot(PathBuf::from("/cc")))
        );

        // A press on a non-movable row just selects it.
        let buffer = render(&mut modal);
        let add = row_y(&buffer, "Add media root").unwrap();
        modal.mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, add));
        modal.mouse(mouse(MouseEventKind::Drag(MouseButton::Left), column, top));
        modal.mouse(mouse(MouseEventKind::Up(MouseButton::Left), column, top));
        assert_eq!(modal.form.selected_row(), Some(SettingId::AddMediaRoot));
        assert_eq!(modal.form.model.roots, roots(&["/cc", "/aa", "/bb"]));

        // A key mid-drag abandons it.
        render(&mut modal);
        modal.mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, top));
        modal.mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            column,
            top + 2,
        ));
        modal.on(&key(Key::Down, KeyModifiers::NONE));
        modal.mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            column,
            top + 2,
        ));
        assert_eq!(modal.form.model.roots, roots(&["/cc", "/aa", "/bb"]));
    }

    #[test]
    fn save_blocked_without_essentials() {
        // Missing password: every save path no-ops rather than emitting a save.
        let settings = Settings {
            username: Some("nero".into()),
            ..Default::default()
        };
        let mut modal = SettingsModal::new(settings, vec![PathBuf::from("/anime")]);
        assert!(!modal.form.model.can_save());
        assert_eq!(
            modal.on(&key(Key::Char('S'), KeyModifiers::SHIFT)),
            Some(Msg::None)
        );
        assert_eq!(
            modal.on(&key(Key::Char('s'), KeyModifiers::CONTROL)),
            Some(Msg::None)
        );
        modal.form.select_save();
        assert_eq!(modal.on(&enter()), Some(Msg::None));
    }

    #[test]
    fn update_track_requires_launcher_and_edits_only_the_saved_draft() {
        use crate::update_track::{LauncherTrack, UpdateTrack};
        let mut disabled = saveable_settings();
        let row = disabled
            .form
            .model
            .rows()
            .into_iter()
            .find(|row| row.id == SettingId::UpdateTrack)
            .unwrap();
        assert_eq!(row.style, theme::dim());
        assert!(disabled.form.select_row(&SettingId::UpdateTrack));
        disabled.on(&enter());
        assert!(disabled.form.model.settings.launcher_track.is_none());

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("update-track");
        let mut initial = saveable_settings().form.model.settings;
        initial.launcher_track = Some(LauncherTrack::load(path.clone()).unwrap());
        for save in [false, true] {
            let mut modal = SettingsModal::new(initial.clone(), vec!["/anime".into()]);
            assert!(modal.form.select_row(&SettingId::UpdateTrack));
            modal.on(&enter());
            assert!(!path.exists(), "editing must not persist before Save");
            if save {
                let Some(Msg::SettingsSaved(saved, _)) =
                    modal.on(&key(Key::Char('S'), KeyModifiers::SHIFT))
                else {
                    panic!("expected settings save");
                };
                assert_eq!(
                    saved.launcher_track.as_ref().unwrap().track,
                    UpdateTrack::Stable
                );
                LauncherTrack::save_change(
                    initial.launcher_track.as_ref(),
                    saved.launcher_track.as_ref(),
                )
                .unwrap();
                assert_eq!(
                    LauncherTrack::load(path.clone()).unwrap().track,
                    UpdateTrack::Stable
                );
            } else {
                modal.on(&key(Key::Esc, KeyModifiers::NONE));
                assert!(!path.exists(), "cancel must leave the track unchanged");
            }
        }
    }

    #[test]
    fn category_switching_remembers_semantic_selection() {
        let mut modal = saveable_settings();
        assert!(modal.form.select_row(&SettingId::Password));
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::SubtitleMode));
        modal.switch_category(true);
        modal.switch_category(false);
        assert_eq!(modal.form.selected_row(), Some(SettingId::SubtitleMode));
        modal.switch_category(false);
        assert_eq!(modal.form.selected_row(), Some(SettingId::Password));
    }

    #[test]
    fn category_arrows_stay_in_an_active_editor() {
        let mut modal = saveable_settings();
        assert!(modal.form.select_row(&SettingId::Username));
        modal.on(&enter());
        assert!(modal.form.is_editing());
        assert_eq!(
            modal.on(&key(Key::Left, KeyModifiers::NONE)),
            Some(Msg::None)
        );
        assert!(modal.form.is_editing());
        assert_eq!(modal.form.model.category, SettingsCategory::Account);
    }

    #[test]
    fn every_category_projects_unique_semantic_rows() {
        let mut modal = saveable_settings();
        for category in SettingsCategory::ALL {
            modal.form.model.category = category;
            let rows = modal.form.model.rows();
            for (index, row) in rows.iter().enumerate() {
                assert!(
                    rows[index + 1..].iter().all(|other| other.id != row.id),
                    "duplicate row identity in {category:?}"
                );
            }
        }
    }

    /// The Houseguest tab holds her settings, and "Osaka moved out" asks
    /// before anything is wiped.
    #[test]
    fn osaka_moving_out_asks_first() {
        let mut modal = SettingsModal::new(Settings::default(), vec![]);
        modal.form.model.category = SettingsCategory::Houseguest;
        let ids: Vec<SettingId> = modal.form.model.rows().into_iter().map(|r| r.id).collect();
        assert_eq!(
            ids,
            [
                SettingId::HouseguestMode,
                SettingId::Houseguest,
                SettingId::HouseguestResident,
                SettingId::HouseguestMovedOut,
                SettingId::FactoryReset,
            ]
        );
        assert_eq!(
            modal.form.model.settings.houseguest_mode,
            crate::config::HouseguestMode::FactoryOnPlay,
            "default houseguest mode is Isako (while playing)"
        );
        assert!(
            modal
                .form
                .model
                .apply(&SettingId::HouseguestMode, FormEdit::Cycle)
                .is_ok()
        );
        assert_eq!(
            modal.form.model.settings.houseguest_mode,
            crate::config::HouseguestMode::FactoryAlways
        );
        // Cycle through Off -> Classic to exercise Osaka's controls.
        assert!(
            modal
                .form
                .model
                .apply(&SettingId::HouseguestMode, FormEdit::Cycle)
                .is_ok()
        );
        assert!(
            modal
                .form
                .model
                .apply(&SettingId::HouseguestMode, FormEdit::Cycle)
                .is_ok()
        );
        assert_eq!(
            modal.form.model.settings.houseguest_mode,
            crate::config::HouseguestMode::Classic
        );
        assert!(
            modal.form.model.settings.houseguest_resident,
            "on by default"
        );
        assert!(
            modal
                .form
                .model
                .apply(&SettingId::HouseguestResident, FormEdit::SetBool(false))
                .is_ok()
        );
        assert!(!modal.form.model.settings.houseguest_resident);
        let effect = modal
            .form
            .model
            .apply(&SettingId::HouseguestMovedOut, FormEdit::Activate);
        let Ok(FormEffect::Out(Msg::Confirm { then, .. })) = effect else {
            panic!("expected a confirmation");
        };
        assert_eq!(*then, Msg::HouseguestMovedOut);
    }

    /// "Reset Isako's workshop" asks for confirmation before wiping anything,
    /// and confirming produces `Msg::FactoryReset`.
    #[test]
    fn resetting_isakos_workshop_asks_first() {
        let mut modal = SettingsModal::new(
            Settings {
                houseguest_mode: crate::config::HouseguestMode::FactoryOnPlay,
                ..Settings::default()
            },
            vec![],
        );
        modal.form.model.category = SettingsCategory::Houseguest;
        let effect = modal
            .form
            .model
            .apply(&SettingId::FactoryReset, FormEdit::Activate);
        let Ok(FormEffect::Out(Msg::Confirm { then, prompt })) = effect else {
            panic!("expected a confirmation before resetting Isako's workshop");
        };
        assert!(
            prompt.contains("Day 1"),
            "confirmation prompt should explain the Day-1 reset: {prompt}"
        );
        assert_eq!(*then, Msg::FactoryReset);
    }

    #[test]
    fn dormant_dependent_controls_are_dim_but_remain_controls() {
        let settings = Settings {
            irc_enabled: false,
            subtitle_mode: SubtitleMode::Off,
            ..Settings::default()
        };
        let mut modal = SettingsModal::new(settings, vec![]);
        modal.form.model.category = SettingsCategory::Playback;
        let speaker = modal
            .form
            .model
            .rows()
            .into_iter()
            .find(|row| row.id == SettingId::SubtitleSpeakerColors)
            .expect("speaker row");
        assert_eq!(speaker.style, theme::dim());
        assert!(matches!(speaker.control, FormControl::Toggle { .. }));
        let names = modal
            .form
            .model
            .rows()
            .into_iter()
            .find(|row| row.id == SettingId::SubtitleSpeakerNames)
            .expect("speaker names row");
        assert_eq!(names.style, theme::dim());
        assert!(matches!(names.control, FormControl::Toggle { .. }));

        modal.form.model.category = SettingsCategory::Irc;
        let server = modal
            .form
            .model
            .rows()
            .into_iter()
            .find(|row| row.id == SettingId::IrcServer)
            .expect("IRC server row");
        assert_eq!(server.style, theme::dim());
        assert!(matches!(server.control, FormControl::Text { .. }));
    }

    #[test]
    fn commentary_token_is_optional_and_clears_on_empty_edit() {
        let mut modal = SettingsModal::new(Settings::default(), vec![]);
        modal.form.model.category = SettingsCategory::Commentary;

        // The interval is dormant (dim, annotated) until a token exists.
        let interval = modal
            .form
            .model
            .rows()
            .into_iter()
            .find(|row| row.id == SettingId::CommentaryInterval)
            .expect("interval row");
        assert_eq!(interval.style, theme::dim());

        modal
            .form
            .model
            .apply(
                &SettingId::AnthropicToken,
                FormEdit::SetText("sk-ant-test".into()),
            )
            .ok()
            .unwrap();
        assert_eq!(
            modal.form.model.settings.anthropic_token.as_deref(),
            Some("sk-ant-test")
        );

        modal
            .form
            .model
            .apply(&SettingId::CommentaryInterval, FormEdit::Cycle)
            .ok()
            .unwrap();
        assert_eq!(
            modal.form.model.settings.commentary_interval,
            crate::config::CommentaryInterval::Every(std::time::Duration::from_secs(120))
        );

        // Unlike the required text fields, blanking the token is a valid
        // edit: it clears the setting (and disables the engine).
        modal
            .form
            .model
            .apply(&SettingId::AnthropicToken, FormEdit::SetText("  ".into()))
            .ok()
            .unwrap();
        assert_eq!(modal.form.model.settings.anthropic_token, None);
        // And an empty token never gates saving — the feature is optional.
        assert!(
            !modal
                .form
                .model
                .category_missing(SettingsCategory::Commentary)
        );
    }

    #[test]
    fn removing_selected_root_chooses_the_next_semantic_row() {
        let mut modal = saveable_settings();
        modal.form.model.roots.push(PathBuf::from("/second"));
        modal.switch_category(true);
        modal.switch_category(true);
        assert!(
            modal
                .form
                .select_row(&SettingId::MediaRoot(PathBuf::from("/anime")))
        );
        assert_eq!(modal.on(&char_key('d')), Some(Msg::None));
        assert_eq!(modal.form.model.roots, vec![PathBuf::from("/second")]);
        assert_eq!(
            modal.form.selected_row(),
            Some(SettingId::MediaRoot(PathBuf::from("/second")))
        );
    }

    /// The Account tab's "Reset synced state" action row: activating it
    /// emits the reset message — the modal path to `/resync`
    /// (docs/sync-state.md, Divergence Alarm). Deliberately unconfirmed.
    #[test]
    fn reset_synced_state_row_emits_the_reset_message() {
        let mut modal = saveable_settings();
        assert!(modal.form.select_row(&SettingId::ResetSyncedState));
        assert_eq!(modal.on(&enter()), Some(Msg::ResetSyncedState));
    }

    #[test]
    fn adding_a_root_does_not_retarget_the_add_action_selection() {
        let mut modal = saveable_settings();
        modal.switch_category(true);
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::AddMediaRoot));
        modal.add_root(PathBuf::from("/second"));
        assert_eq!(modal.form.selected_row(), Some(SettingId::AddMediaRoot));
    }

    #[test]
    fn player_placeholder_cycles_and_is_saved() {
        let mut modal = saveable_settings();
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::Player));
        assert_eq!(
            modal.form.model.settings.player,
            crate::config::PlayerKind::Mpv
        );
        assert_eq!(modal.on(&enter()), Some(Msg::None));
        assert_eq!(
            modal.form.model.settings.player,
            crate::config::PlayerKind::Vlc
        );
        let Some(Msg::SettingsSaved(settings, _)) =
            modal.on(&key(Key::Char('S'), KeyModifiers::SHIFT))
        else {
            panic!("expected settings save");
        };
        assert_eq!(settings.player, crate::config::PlayerKind::Vlc);
    }

    #[test]
    fn limited_color_speaker_overflow_cycles_and_is_saved() {
        let mut modal = saveable_settings();
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::SubtitleSpeakerOverflow));
        assert_eq!(
            modal.form.model.settings.subtitle_speaker_overflow,
            crate::config::SubtitleSpeakerOverflow::ReuseColors
        );
        assert_eq!(modal.on(&enter()), Some(Msg::None));
        assert_eq!(
            modal.form.model.settings.subtitle_speaker_overflow,
            crate::config::SubtitleSpeakerOverflow::DisableColors
        );
        let Some(Msg::SettingsSaved(settings, _)) =
            modal.on(&key(Key::Char('S'), KeyModifiers::SHIFT))
        else {
            panic!("expected settings save");
        };
        assert_eq!(
            settings.subtitle_speaker_overflow,
            crate::config::SubtitleSpeakerOverflow::DisableColors
        );
    }

    #[test]
    fn speaker_names_toggle_is_saved() {
        let mut modal = saveable_settings();
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::SubtitleSpeakerNames));
        assert!(!modal.form.model.settings.subtitle_speaker_names);
        assert_eq!(modal.on(&enter()), Some(Msg::None));
        assert!(modal.form.model.settings.subtitle_speaker_names);
        let Some(Msg::SettingsSaved(settings, _)) =
            modal.on(&key(Key::Char('S'), KeyModifiers::SHIFT))
        else {
            panic!("expected settings save");
        };
        assert!(settings.subtitle_speaker_names);
    }

    #[test]
    fn upload_limit_editor_commits_human_rate() {
        let mut modal = saveable_settings();
        modal.switch_category(true);
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::UploadLimit));
        modal.on(&enter());
        for _ in 0.."unlimited".len() {
            modal.on(&key(Key::Backspace, KeyModifiers::NONE));
        }
        for c in "500 KiB/s".chars() {
            modal.on(&char_key(c));
        }
        assert_eq!(modal.on(&enter()), Some(Msg::None));
        assert_eq!(modal.form.model.settings.upload_limit, Some(500 * 1024));
    }

    #[test]
    fn invalid_upload_limit_keeps_editor_open_and_value_unchanged() {
        let mut modal = saveable_settings();
        modal.switch_category(true);
        modal.switch_category(true);
        assert!(modal.form.select_row(&SettingId::UploadLimit));
        modal.on(&enter());
        modal.on(&char_key('x'));
        assert_eq!(modal.on(&enter()), Some(Msg::None));
        assert!(modal.form.is_editing());
        assert_eq!(modal.form.model.settings.upload_limit, None);
    }

    // ---- Changelog ----------------------------------------------------

    fn changelog_days() -> Vec<crate::changelog::ChangelogDay> {
        crate::changelog::parse(
            "## 2026-09-02\n\
             - Added: a changelog, with entries long enough that this one \
             has to wrap onto a continuation row in a narrow modal\n\
             - plain entry without a category\n\
             ## 2026-09-01\n\
             - Fixed: something small\n",
        )
        .unwrap()
    }

    fn changelog_marker() -> crate::changelog::SeenMarker {
        crate::changelog::latest_marker(&changelog_days()).unwrap()
    }

    fn changelog_render(modal: &mut ChangelogModal, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        buffer_to_string(
            &terminal
                .draw(|frame| modal.render(frame, frame.area()))
                .unwrap()
                .buffer
                .clone(),
        )
    }

    #[test]
    fn changelog_renders_days_categories_and_wrapping() {
        let mut modal = ChangelogModal::new(changelog_days(), changelog_marker(), true);
        insta::assert_snapshot!(changelog_render(&mut modal, 60, 18));
    }

    #[test]
    fn changelog_esc_and_enter_dismiss_with_the_marker() {
        // Enter is the visible [ OK ] button; Esc the conventional close.
        for ev in [key(Key::Esc, KeyModifiers::NONE), enter()] {
            let mut modal = ChangelogModal::new(changelog_days(), changelog_marker(), true);
            assert_eq!(
                modal.on(&ev),
                Some(Msg::ChangelogDismissed(changelog_marker()))
            );
        }
    }

    #[test]
    fn changelog_swallows_stray_keys() {
        // The startup push lands under the user's hands: a stray letter
        // (a pane keybinding, half a chat message) must do nothing.
        let mut modal = ChangelogModal::new(changelog_days(), changelog_marker(), true);
        assert_eq!(modal.on(&char_key('w')), Some(Msg::None));
        assert_eq!(modal.on(&char_key('q')), Some(Msg::None));
        assert_eq!(modal.on(&tab()), Some(Msg::None));
    }

    #[test]
    fn changelog_scroll_clamps_at_both_ends() {
        let mut modal = ChangelogModal::new(changelog_days(), changelog_marker(), false);
        // Over-scroll far past the end, then render: the clamp brings the
        // offset back within the content.
        for _ in 0..30 {
            modal.on(&down());
        }
        let screen = changelog_render(&mut modal, 60, 18);
        assert!(screen.contains("2026-09-01"), "clamped view:\n{screen}");
        // And back up past the top: saturates at zero.
        for _ in 0..40 {
            modal.on(&key(Key::Up, KeyModifiers::NONE));
        }
        let screen = changelog_render(&mut modal, 60, 18);
        assert!(screen.contains("2026-09-02"), "top view:\n{screen}");
    }

    #[test]
    fn episode_browser_add_mode_enter_emits_series_and_f_emits_file() {
        let ep1 = EpisodeRow::Single {
            episode: Some("Episode 1".into()),
            copy: EpisodeCopy {
                hash: hash(1),
                filename: "Frieren - 01.mkv".into(),
                holders: vec![],
                watched: false,
                episode_key: Some(dessplay_core::types::EpisodeKey::regular(1)),
            },
        };
        let anchor = Some(PlaylistEntryId::File(hash(9)));
        let s1 = season("Frieren", vec![ep1]).with_series_id(AniDbSeriesId(7));
        let mut browser = EpisodeBrowser::with_focus(
            "Frieren".into(),
            vec![s1],
            EpisodeBrowseFor::Add { after: anchor },
            None,
            None,
        );
        assert!(browser.keybindings().iter().any(|(k, _)| *k == "f"));
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::SeriesChosen {
                series: AniDbSeriesId(7),
                episode: dessplay_core::types::EpisodeKey::regular(1),
                hash: hash(1),
                after: anchor,
            })
        );
        assert_eq!(
            browser.on(&char_key('f')),
            Some(Msg::EpisodeChosen {
                hash: hash(1),
                after: anchor,
            })
        );
    }

    #[test]
    fn episode_browser_retarget_mode_emits_retargeted_and_declines_f() {
        let ep2 = EpisodeRow::Single {
            episode: Some("Episode 2".into()),
            copy: EpisodeCopy {
                hash: hash(2),
                filename: "Frieren - 02.mkv".into(),
                holders: vec![],
                watched: false,
                episode_key: Some(dessplay_core::types::EpisodeKey::regular(2)),
            },
        };
        let entry_id = SeriesPlaylistId(55);
        let s1 = season("Frieren", vec![ep2]).with_series_id(AniDbSeriesId(7));
        let mut browser = EpisodeBrowser::with_focus(
            "Frieren".into(),
            vec![s1],
            EpisodeBrowseFor::Retarget { entry_id },
            Some(AniDbSeriesId(7)),
            Some(hash(2)),
        );
        assert!(!browser.keybindings().iter().any(|(k, _)| *k == "f"));
        assert_eq!(browser.on(&char_key('f')), None);
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::SeriesRetargeted {
                entry_id,
                series: AniDbSeriesId(7),
                episode: Some(dessplay_core::types::EpisodeKey::regular(2)),
                hash: hash(2),
            })
        );
    }

    #[test]
    fn episode_browser_prefocuses_season_and_file_and_backspace_preserves_season_cursor() {
        let s1 = season("S1", vec![single(hash(1), "s1e1.mkv")]).with_series_id(AniDbSeriesId(10));
        let s2 = season(
            "S2",
            vec![single(hash(2), "s2e1.mkv"), single(hash(3), "s2e2.mkv")],
        )
        .with_series_id(AniDbSeriesId(20));
        let mut browser = EpisodeBrowser::with_focus(
            "Show".into(),
            vec![s1, s2],
            EpisodeBrowseFor::Add { after: None },
            Some(AniDbSeriesId(20)),
            Some(hash(3)),
        );
        assert_eq!(browser.open, Some(1));
        assert_eq!(browser.cursor.index(), 1);
        // Backspace returns to season list preserving season 1 (S2).
        assert_eq!(
            browser.on(&key(Key::Backspace, KeyModifiers::NONE)),
            Some(Msg::None)
        );
        assert_eq!(browser.open, None);
        assert_eq!(browser.cursor.index(), 1);
    }

    #[test]
    fn episode_browser_add_series_never_offers_or_dispatches_add_file() {
        let anchor = PlaylistEntryId::Series(SeriesPlaylistId(3));
        let numbered = EpisodeRow::Single {
            episode: Some("Episode 01".into()),
            copy: props::EpisodeCopy {
                hash: hash(1),
                filename: "Frieren - 01.mkv".into(),
                watched: false,
                holders: Vec::new(),
                episode_key: Some(dessplay_core::types::EpisodeKey::regular(1)),
            },
        };
        let unnumbered = single(hash(2), "bonus.mkv");
        let s1 = season("Frieren", vec![numbered, unnumbered]).with_series_id(AniDbSeriesId(100));
        let mut browser = EpisodeBrowser::with_focus(
            "Frieren".into(),
            vec![s1],
            EpisodeBrowseFor::AddSeries {
                after: Some(anchor),
            },
            None,
            None,
        );
        // Keybar advertises Enter Add series, never f Add file.
        assert!(
            browser
                .keybindings()
                .iter()
                .any(|(k, l)| *k == "Enter" && *l == "Add series")
        );
        assert!(!browser.keybindings().iter().any(|(k, _)| *k == "f"));
        assert_eq!(browser.on(&char_key('f')), None);
        // Enter on numbered episode emits SeriesChosen with anchor.
        assert_eq!(
            browser.on(&enter()),
            Some(Msg::SeriesChosen {
                series: AniDbSeriesId(100),
                episode: dessplay_core::types::EpisodeKey::regular(1),
                hash: hash(1),
                after: Some(anchor),
            })
        );
        // Enter on unnumbered file never falls back to EpisodeChosen.
        browser.on(&key(Key::Down, KeyModifiers::NONE));
        assert_eq!(browser.on(&enter()), Some(Msg::None));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn series_picker_filters_sorts_refreshes_and_excludes_unlinked_or_empty() {
        use dessplay_core::franchise::{Franchise, FranchiseKey};
        let make = |key: FranchiseKey, title: &str, year: Option<u16>, files: Vec<Ed2kHash>| {
            let series = match &key {
                FranchiseKey::Series(id) => vec![*id],
                FranchiseKey::Name(_) => Vec::new(),
            };
            let members = series.iter().copied().collect();
            Franchise {
                key,
                title: title.into(),
                series,
                members,
                year,
                files,
            }
        };
        let frieren = make(
            FranchiseKey::Series(AniDbSeriesId(100)),
            "Frieren",
            Some(2023),
            vec![hash(1)],
        );
        let akira = make(
            FranchiseKey::Series(AniDbSeriesId(50)),
            "Akira",
            Some(1988),
            vec![hash(2)],
        );
        let empty_anidb = make(
            FranchiseKey::Series(AniDbSeriesId(200)),
            "Empty Show",
            Some(2020),
            Vec::new(),
        );
        let unlinked = make(
            FranchiseKey::Name("Random Fansub".into()),
            "Random Fansub",
            None,
            vec![hash(3)],
        );

        let anchor = PlaylistEntryId::Series(SeriesPlaylistId(9));
        let mut modal = SeriesPickerModal::new(
            vec![frieren.clone(), akira.clone(), empty_anidb, unlinked],
            props::SeriesSort::Title,
            Some(anchor),
        );
        // Only AniDB-linked franchises with files appear, sorted by title.
        let titles: Vec<&str> = modal.rows().iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, vec!["Akira", "Frieren"]);

        // Select Frieren, toggle sort to Year (Akira 1988 < Frieren 2023), selection follows.
        modal.on(&key(Key::Down, KeyModifiers::NONE));
        assert_eq!(
            modal.on(&key(Key::Tab, KeyModifiers::NONE)),
            Some(Msg::None)
        );
        assert_eq!(modal.sort(), props::SeriesSort::Year);
        assert_eq!(
            modal.on(&enter()),
            Some(Msg::SeriesPickerChosen {
                key: FranchiseKey::Series(AniDbSeriesId(100)),
                after: Some(anchor),
            })
        );

        // Typing filters live with fuzzy matching; Esc closes.
        modal.on(&char_key('f'));
        modal.on(&char_key('r'));
        let filtered: Vec<&str> = modal.rows().iter().map(|r| r.title.as_str()).collect();
        assert_eq!(filtered, vec!["Frieren"]);

        // Live refresh adds newly cataloged shows while keeping filter & selection.
        let fruits = make(
            FranchiseKey::Series(AniDbSeriesId(300)),
            "Fruits Basket",
            Some(2019),
            vec![hash(4)],
        );
        modal.refresh(&[frieren, akira, fruits]);
        let refreshed: Vec<&str> = modal.rows().iter().map(|r| r.title.as_str()).collect();
        assert_eq!(refreshed, vec!["Frieren", "Fruits Basket"]);
        assert_eq!(
            modal.on(&enter()),
            Some(Msg::SeriesPickerChosen {
                key: FranchiseKey::Series(AniDbSeriesId(100)),
                after: Some(anchor),
            })
        );

        // Rendering works cleanly with no matches too.
        modal.on(&char_key('z'));
        modal.on(&char_key('z'));
        assert!(modal.rows().is_empty());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let buffer = terminal
            .draw(|frame| modal.render(frame, frame.area()))
            .unwrap()
            .buffer
            .clone();
        let screen: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(screen.contains("Add Series"), "{screen}");
        assert!(screen.contains("No matches"), "{screen}");

        assert_eq!(
            modal.on(&key(Key::Esc, KeyModifiers::NONE)),
            Some(Msg::CloseModal)
        );
    }
}
