# DessPlay Design Document

Last updated: 2027-01-01

A synchronized video player for watch parties. Terminal-first, built for
reliability over flaky connections. Server-coordinated, including relayed
file transfer between peers.

## Table of Contents

1. [User Experience](#user-experience)
2. [Client Roles](#client-roles)
3. [Presence](#presence)
4. [The List (Series Tracker)](#the-list-series-tracker)
5. [TUI Layout](#tui-layout)
6. [Network Protocol](#network-protocol)
7. [File Management](#file-management)
8. [Player Integration](#player-integration)
9. [Data Storage](#data-storage)
10. [Security / Threat Model](#security--threat-model)
11. [Key Definitions](#key-definitions)

For internal architecture (actors, message flow), see [architecture.md](architecture.md).
The reasoning behind individual rules lives in [decisions.md](decisions.md).

---

## User Experience

This section describes the full workflow from a user's perspective.

### First Launch

The installed launcher preserves the caller's working directory in both the
Nix and system-Cargo paths, including the first-install handoff. Relative
command-line paths and startup `.env` lookup use that directory.

1. **Launch DessPlay** from the terminal: `dessplay`
2. **Settings screen** appears (automatically on first run; reopen any time
   later with `F3` or the `/settings` chat command):
   - Enter your username
   - Choose your player (mpv or VLC; WIP placeholder -- mpv is still used)
   - Add media root directories (where your anime/shows live; terminal version only)
3. **Main screen** appears with chat pane, users list, playlist and video library

### Launcher update tracks

The installed launcher follows `master` by default. `stable` points to an ancestor
of (or the same commit as) `master` on the same linear history, with no separate
release branch. Protocol changes and critical fixes advance `stable` on commit;
routine features and non-critical fixes do not.

F3 → Account → **Update track** cycles `master` / `stable`. Save writes the choice
atomically to the file supplied by `--update-track-file`; Cancel leaves it alone.
The control is greyed out and cannot change without that flag. This file is the
single source of truth, outside SQLite and synced state. The installer supplies
`${XDG_CACHE_HOME:-$HOME/.cache}/dessplay/update-track`; a missing file means
`master`, while invalid or unreadable contents are errors. The file contains only
the bookmark name, optionally followed by newlines. Changes apply on the next
launcher invocation, including switches backward to stable or forward to master.

The launcher fetches the selected bookmark explicitly, including in existing
shallow clones, and checks it out detached without forcing local modifications.
Failed updates retain the existing checkout. Cargo builds as needed. If an update
changes `install.sh`, the launcher re-executes it before building, skipping a
second update and retaining arguments, exit status and the caller's directory.
First installation clones master and then uses this same launch path.

### Installed build-cache retention

After a successful release build, the launcher removes obsolete compilation
units from its own checkout's `target/release`. It retains the current executable,
all current dependencies, fingerprints, native build-script outputs, and their
incremental compiler state. An unchanged build remains fully cached after cleanup.
There is no age or size limit on the current build, and no periodic full clean.

Cargo's complete build report, including reused artifacts, selects the retained
units. Cleanup verifies that their fingerprints form a complete dependency graph
and holds Cargo's build/artifact locks during deletion. A failed build does not
trigger cleanup. Contention, a superseded or incomplete report, an unfamiliar
layout, and cleanup errors retain the cache and do not prevent launching.
Units modified since the reported build began are also retained.

The launcher's rustc wrapper records incremental-directory ownership without
changing compiler arguments, relocating caches, or replacing an existing compiler
wrapper. Shared incremental directories survive while any retained unit uses
them. Untracked legacy directories and unrecognized files are retained; legacy
incremental ownership is learned when the compiler next uses those directories.
The policy bounds obsolete build history for the supported installer layout, not
the size of the current build or caches in developer/custom target directories.
Both Nix and system-Cargo launchers use this same sequence.

### Settings Screen

The settings screen is divided into six tabs, selected with Left/Right;
Up/Down moves between controls in the active tab. Capital `S`, the visible
`[Save]` row, or Ctrl-S where the terminal delivers it saves the complete
working copy atomically. Tabs containing a missing required value carry a
`!`, and the Save row names every missing requirement.

- **Account & connection**: Username (defaults to `$USER` on Linux/macOS,
  equivalent on Windows), server (defaults to `dessplay.brage.info`), room
  password, and Ready on startup. When Ready on startup is off the user joins
  Paused; when on they join Ready. Server and password changes apply on the
  next launch. **Update track** selects master or stable for the next launcher
  run (see above). Also carries the **Reset synced state** action row, the
  modal path to `/resync` (see docs/sync-state.md, Manual Reset): it clears
  the local replica and restarts the client, and the restart re-adopts the
  server's copy. There is no confirm step; local-only tables are untouched
  (why: [decisions](decisions.md#reset-synced-state-has-no-confirmation)).
- **Playback & display**: Player, subtitle mode, subtitle speaker names,
  subtitle speaker colors, the limited-terminal color-overflow policy, the
  commentary-marquee display mode, and roguelike injury effects (Full /
  Reduced / Off; default Full).
  Player cycles between mpv and VLC and is persisted, but is explicitly
  marked **WIP -- not applied**: the client still starts mpv regardless of
  this placeholder value. Subtitle mode is off / intermixed / separate pane
  (default off; also cycled live with `F2`). Speaker names default off
  (character names can be spoilers); when enabled, named ASS cues render as
  `Name: dialogue` in both Intermixed and separate-pane modes. Speaker colors
  default on and affect only separate-pane lines; Intermixed is uniformly dim.
  **Color overflow** applies only when the terminal lacks true-color and more
  than ten speakers have been active in the rolling five-minute window:
  **Reuse colors** (the default) keeps the deterministic name hashing into
  the fixed palette, while **Disable colors** renders every speaker
  uniformly dim until the active count returns to ten or fewer.
  **Commentary marquee** chooses how this client shows the synced
  [marquee](#ai-commentary-the-marquee) line: **Marquee** (the default;
  one scrolling pass on the bottom line), **In chat** (each update
  becomes a dim local chat line instead), or **Off**. Local display
  preference, applied live; the register itself is always synced.
- **Files & transfers**: Ordered media roots, cache retention, auto-download,
  archive subdirectory policy, BitTorrent downloads, and upload limit. At
  least one media root is required;
  the topmost is marked `download target`. Roots are chosen with the directory
  picker, removed with `d`, and reordered with `J`/`K` (lowercase also works).
  A blank line after `[Add media root]` separates root management from transfer
  policy.
  Cache retention accepts `0` (delete watched downloads at session end) through
  `infinite`; auto-download defaults on. **Archive subdirectory** defaults
  on: `A` moves a cached file under a sanitized series-name subdirectory; when
  off it moves the file directly into the download root. **Auto-archive
  watched** defaults off: when on, a cached file is archived the moment it
  counts as personally watched (see [Archive](#download-cache-and-retention)),
  so nothing the user actually sat through is left to retention. Both archive
  settings apply live. BitTorrent defaults off; **disabling applies
  immediately** (seeding torrents are removed and pending imports cancelled;
  see [BitTorrent Downloads](#bittorrent-downloads)), while enabling requires
  a restart when the engine was off at startup. Upload limit accepts
  human-readable byte rates such as `500 KiB/s` and `2 MiB/s`, or
  `unlimited`, and applies at restart.
- **IRC bridge**: Enabled (default on), server (default `irc.rizon.net`), TLS
  (default on, selecting port 6697 rather than 6667), and channel (default
  `#dess`). The subordinate values stay editable while disabled. A dim hint
  warns that IRC is **public**: bridged chat leaves the encrypted group. Saving
  changed IRC values reconfigures the bridge live.
- **AI commentary**: an Anthropic API token (optional, annotated
  **"Baughn only"** — nobody else is expected to set one; clearing it
  disables the feature) and a ladder-cycling comment interval (Off /
  2 min / 4 min / 10 min, default Off; dormant until a token
  exists). The token does double duty: it is also pushed to the server
  (on connect, and on any edit — clearing included) as the credential
  for the AI short-title curator, so this field is the whole lifecycle
  interface for that server-side token too (see The List). The middle
  preset is 4:00 rather than 5:00
  (why: [decisions](decisions.md#commentary-prompt-caching-by-interval-preset)).
  Both apply live. The tab's note says plainly that
  recent subtitles and a player screenshot are sent to Anthropic. See
  [AI Commentary](#ai-commentary-the-marquee).
- **Houseguest**: *Visits* (when she arrives, or Off), *Resident* (on by
  default; dim while visits are off), and *Osaka moved out*. See
  [Houseguest](#houseguest).

Rows whose values do not apply immediately carry a dim lifecycle annotation
(`next restart`, `reconnects IRC`, the BitTorrent row's asymmetric
`off: immediate · on: next launch`, or the player's WIP warning). Media
roots, cache retention, auto-download, BitTorrent-off, and the AI
commentary settings reconfigure their owning actor live.

Bare `J`/`K` are used for root reordering rather than Ctrl-J/Ctrl-K,
consistent with the playlist pane
(why: [decisions](decisions.md#bare-letter-keys-instead-of-ctrl-modified-letters)).

Seeder-specific configuration (role, retention) is provided via
command-line flags / environment only -- seeders are headless, never show
the settings screen, and persist no settings (they are run as systemd
services from a NixOS config). See [Client Roles](#client-roles).

### Connecting to Friends

1. DessPlay connects to the rendezvous server (QUIC, TOFU certificate trust)
2. The rendezvous server establishes a shared clock via an NTP-style protocol
3. The server provides the current state snapshot and any pending operations
4. Connected users appear in the **Users pane** (top-right area)
5. Connection happens automatically on launch; no manual action needed

All state synchronization goes through the server. Clients do not directly
sync state with each other. See [network-design.md](network-design.md).

### Adding Files to the Playlist

**From the Series pane:**
1. Press `Tab` to focus the **Series** pane (top-right)
2. The pane has three modes shown as clickable tabs on its top line (`The List`,
   `Recent`, `All` — active mode highlighted, the other two greyed out), cycled
   with `m` (`The List -> Recent -> All`, wrapping around), and **opens on The
   List by default**
   (why: [decisions](decisions.md#series-pane-opens-on-the-list)):
   - **The List** (default): see [The List](#the-list-series-tracker).
   - **Recent Series**: only franchises the user has *watched*, most
     recently watched first (then title). Unwatched series are hidden. Press
     `Ctrl-F` or `/` to search every franchise, including unwatched ones.
     Choosing a franchise selects it in the pane; if it is outside Recent,
     the pane switches to All Series so the selected result remains visible.
   - **All Series**: every franchise, sorted by title or year (toggle with
     `s`). `Ctrl-F` or `/` opens the same search.
3. Related anime are grouped into **franchises** using AniDB's relations graph
   (sequel, prequel, side story, etc.). Each franchise shows as one entry. The
   browser spans the group's **collective library** -- every file any client
   has indexed (see [Media Library Scanning](#media-library-scanning)), not
   just files already in the playlist.
4. Press `Enter` on a franchise:
   - **Single-season franchise**: opens the file browser in the series directory,
     cursor on the next unwatched episode
   - **Multi-season franchise**: opens the **Episode Browser** modal showing
     seasons (franchise members) as a **tree**: the prequel chain in order
     (OVAs that AniDB chains as Sequel/Prequel stay inline), side branches
     (SideStory / Summary / AlternativeVersion members, or a whole chain of
     them) indented under the season they branch from, placed
     **chronologically** (after the last main-line season that aired no
     later than the branch). A season whose every known file is watched
     renders dim; this is watched-ness, not The List's held-copy rule. The
     cursor opens on the first season with an unwatched file
     (why: [decisions](decisions.md#episode-browser-season-tree-shape-and-dimming)).
     Select a season to see its episodes.
5. In the Episode Browser, press `Enter` on an episode or copy to add it as a
   **Series entry** (`N = 1`, starting at that season, episode, and chosen
   variant — or retargeting the franchise's existing series entry if one is
   already on the playlist; unlinked or unnumbered files add as a standalone
   File). Press `f` to add the selected episode/copy as a **standalone File
   entry** instead (individual file adds never auto-convert to series entries).
   If you have the file locally it resolves Ready; if you don't, it is added
   anyway (using the file catalog's identity) and downloads like any other
   missing file. Press `Esc`/`Backspace` to go back (returning to the season
   list preserves the season cursor).
   - Episodes are grouped by AniDB episode identity: most episodes have
     exactly one known file and render as a single line ("Episode 03
     `[Judas] Frieren - 03.mkv` Baughn Nero Kim"); when several files
     claim the same episode number they expand into a lightweight tree --
     a display-only header line plus one selectable child per copy, each
     with its own holders. Holders are the users currently advertising
     that file `Ready`, right-aligned and dim, so "pick the file you
     already have" is a glance away. A file with no parseable episode
     number never merges with another just because it's adjacent
     (why: [decisions](decisions.md#episode-grouping-and-the-any-copy-watched-rule)).
   - Episodes watched personally (85% history) or by the group (the
     watched flag) render muted, matching the playlist pane's convention.
     A multi-copy episode is watched when **any** copy is: its header
     mutes on any watched copy while the copies keep their own per-file
     marks (why: [decisions](decisions.md#episode-grouping-and-the-any-copy-watched-rule)).
     A `<` marker sits on the first unwatched row (skipping
     unwatched duplicates of already-watched episodes), and the browser
     opens (and a season, once selected) with the cursor already there.
   - `w` cycles the group watched flag directly (a `MarkWatched`
     request to the server, mirroring `EofReached`'s watched-flag
     write): handy for marking an episode watched without playing it to
     EOF, or undoing an accidental advance. Setting it to watched also
     runs the same List `next_ep` auto-advance the EOF path gets. On a
     copy it flips that file; on a header row it toggles the whole
     episode — any copy flagged means watched, so `w` unmarks every
     flagged copy, and marks all copies otherwise. No-op only in the
     season list.
6. Sort mode for All Series is persisted across sessions.

**From scratch:**
1. Press `Tab` to focus the **Playlist** pane (bottom-right)
2. Press `a` to insert after the selected entry (or activate the trailing
   `[Add File]` / `[Add Series]` rows at the bottom of the playlist):
   - On a **Series entry** (or `[Add Series]`): opens the searchable **Series
     Picker** modal (reusing the All Series franchise list, filtered to
     AniDB-linked shows with known files; type to search, `Tab` toggles
     title/year sort). Picking a franchise opens the **Episode Browser** in
     series-only mode (`Enter` adds a Series entry; `f` Add file is not
     offered; `Esc`/`Backspace` returns to the Series Picker).
   - On a standalone **File entry** linked to an AniDB franchise with browsable
     episodes: opens the **Episode Browser** pre-focused on that show/file
     (`Enter` adds a Series entry; `f` adds a standalone File entry).
   - On an unlinked **File entry** (or `[Add File]`): opens the **File Browser**
     (starting on the selected entry's local file when it has one, or at the
     media roots;
     why: [decisions](decisions.md#add-browser-opens-on-the-selected-entrys-file)).
3. In the File Browser, navigate your media root directories — directories are
   colorized, and files you (or the group) have watched are greyed out,
   matching the playlist's muting
4. Or **type to search**: any typed text filters the *whole library
   index* recursively (the shared fuzzy matcher over root-relative
   paths, so deep hierarchies don't hide anything). Matching directories
   list first — e.g. `haibane` finds `Anime/Purgatory/Haibane Renmei` —
   then matching files; selecting a directory clears the search and
   browses it. `Esc` clears the search; Backspace edits it. The search
   spans the client's **library index** (see
   [Media Library Scanning](#media-library-scanning)), so files not yet
   indexed are found by navigation, not search. The manual-map browser
   searches the same way; the media-root *directory picker* does not
   (its `s` key stays live, and the whole filesystem has no index).
5. Select file to add. (Enter)

**Playlist entries (Series vs. File):**

Each playlist row is either a **Series entry** (AniDB-linked shows) or a
**standalone File entry** (unlinked files, dragged/pasted files, Nyaa imports,
or explicit `f` adds from the Episode Browser). Every entry takes one cursor
stop in the Playlist pane:

- **Series entry**: tracks a cursor `(season, episode, optional pinned file
  variant)` and an evening episode count **`N`** (default `1`, adjustable with
  `+`/`=` and `-`, clamped to `0..=20`).
  - **`N = 0`**: renders as one dim line (`series title`, `(0)`, next-episode
    hint, watch tag). The show stays parked on the playlist without queueing
    or prefetching any episodes until raised back up or played.
  - **`N = 1`**: renders as one compact line (short series title, episode /
    filename, download / `temp` / watch columns).
  - **`N >= 2`**: renders a header line plus indented episode sub-rows
    (`N + 1` lines) showing the consecutive episodes queued for tonight.
  - **Variant resolution**: slot 0 honours the cursor's pinned `selected_file`
    (so newly cataloged encodes never hijack an active episode). Follow-up
    slots `+1..+(N-1)` walk forward and pick the catalog variant with minimum
    Levenshtein distance to the preceding slot's filename (tiebroken by
    filename, then content hash) using only synced state, stopping at the
    first missing/unreleased episode without skipping gaps.
  - **Selecting & retargeting**: `Enter` on an inactive series entry plays its
    head episode (bumping `N = 0` to `1`; if the cursor has no cataloged file
    yet, it opens the Episode Browser instead of doing nothing). `Enter` on an
    **already-playing** series entry opens the Episode Browser in **retarget**
    mode to pick a different season, episode, or file variant (reloading
    paused if the chosen file differs, and bumping `N = 0` to `1`). `e` opens
    the same picker on any series entry without switching now-playing to a
    non-playing entry (if already playing, reloads paused on file change). `w`
    cycles series commitment even when `N = 0`.
- **Standalone File entry**: a single pinned file; never auto-converted to a
  series entry. (Existing AniDB-linked playlists were collapsed into series
  entries once at the protocol v16 server upgrade, keeping unlinked files as
  standalone entries and setting all-watched shows to `N = 0` at their next
  episode.)
  (why: [decisions](decisions.md#playlist-series-entries-unified-enum-with-split-lww-maps-2026-12-18))

**From Nyaa:**
1. With the Playlist pane focused, press `n`. This requires the
   startup-applied **BitTorrent downloads** setting; when disabled the client
   points to Settings and does not start the engine implicitly.
2. Enter a query. DessPlay searches Nyaa's Anime category (`c=1_0`) and
   inspects the first 20 RSS results' `.torrent` metadata. Only torrents with
   at least one seeder and exactly one safe payload file are listed, with
   filename, exact size, release title, and seeder count.
3. Search progress shows the RSS fetch stage, then a bar counting inspected
   entries (including filtered and failed entries). Empty search dialogs show
   recent local searches; Up/Down recalls older/newer queries for editing and
   restores the draft past the newest entry. Enter on the initial history row
   recalls it without searching. The latest 100 distinct submitted queries are
   retained across restarts, newest first.
4. Results have checkboxes: Space toggles the highlighted row, Enter starts all
   checked results (or the highlighted result when none are checked), and Tab
   returns to query editing. Each selected result downloads concurrently as its
   own single-file import. The search modal closes and the non-blocking
   add-progress overlay shows download and ed2k-hashing stages, with a clickable
   `[Stop]` button on each active Nyaa row to cancel it directly. Reopening with
   `n` shows active imports; `s` starts another search, and `d` (or clicking
   `[Stop]`) cancels the selected import and deletes its partial data.
5. Each shared playlist entry is created only after its payload finishes and
   its ed2k identity is known, inserted after the row selected when the search
   opened. Failed/cancelled imports remain local notices and never create a
   provisional shared entry.

**Sort order:** `Tab` toggles the add/map browser between
alphabetical (the default) and newest-mtime-first, both in a plain
directory listing and as the tie-breaker within fuzzy search results.
Search relevance takes precedence, with directories before files. Newest mtime comes from the
**library index** when the file is already hashed, or a live stat for one
that isn't yet; directories always stay alphabetical. Not available in
the media-root directory picker (no library index there). The mapping
browser's own edit-distance-to-target ranking is what "alphabetical" means
for it -- `Tab` still switches it to newest-mtime-first. The choice is
persisted, like the All Series sort
(why: [decisions](decisions.md#browser-sort-by-newest-mtime)).

**Or paste it in:** pasting (terminal paste, bracketed) one or more paths
to files that exist adds them in order — same as picking them in the
browser, anchored after the playlist's currently selected entry, whichever
pane is focused. Paths may arrive in any of the shapes terminals produce
on drag — bare, shell-escaped (`My\ Show/ep.mkv`), quoted (single or double,
including POSIX `'\''` apostrophe escapes), space- or newline-separated,
or percent-encoded `file://` URLs — each reading is tried and the first
whose every entry names an existing regular file wins. Each path is
canonicalized, so a relative or symlinked form never becomes a
cwd-dependent registration. Files may live anywhere, including outside
every media root: an out-of-root add is registered **in place** as a
manual-mapping row (no copy into the cache), which also makes it servable
across restarts. Moving the file afterwards breaks it exactly like a moved
manual mapping. As added files land in the playlist, the playlist cursor
advances onto the last added entry (unless the user manually moves the
playlist cursor in the meantime), so sequential drops land in order rather
than reversed; the file browser (`a`) advances the cursor the same way.
Concurrent hashes from a multi-file drop publish in the order dropped,
chained one after another regardless of hash completion timing, while
separate adds remain independent so a stuck hash never stalls later ones.
Any other paste (anything containing a non-file token, a directory, or
ordinary text) is treated as ordinary text and lands in the chat input
instead, exactly as if typed
(why: [decisions](decisions.md#paste-to-add-anchoring-and-in-place-registration)).
While a modal is open, a paste goes to its active text editor (e.g. the
settings screen's token field) as if typed — except in the **File Browser**
(both the Add File `a` dialog and the manual-map `M` dialog), where pasting
(dragging) existing regular file paths selects them directly even when they
live outside every media root (in the `M` dialog, a single file maps the
entry and a multi-file paste is ignored rather than polluting the search
filter; in `a`, one or more files add in order anchored at the dialog's
playlist anchor; any non-file paste still goes to type-to-search). Either way
control characters are dropped. The chat display also strips control characters
from inbound synced and IRC-bridged lines
(why: [decisions](decisions.md#control-characters-are-stripped-from-pastes-and-inbound-chat)).

**Reordering:**
1. Focus the **Playlist** pane
2. Use `J` / `K` (lowercase `j` / `k` work too) to move the selected item
   down/up; the cursor follows the moved entry, so repeated presses keep
   carrying the same episode

### File Matching

When someone adds a file, everyone needs to find their local copy:

1. DessPlay searches your media roots for files with the **same filename**
2. If found: file appears normally in your playlist
3. If not found: filename appears **red** in your playlist
   - **Known series** (the file's AniDB series ID matches something in your
     watch history; before metadata arrives, falls back to "you've watched a
     file whose name matches the same series-name parse"): the file is marked
     **Missing** — this blocks playback
     (why: [decisions](decisions.md#a-missing-file-from-a-known-series-blocks))
   - **Unknown series** (no watch history for that series): you are set to
     **Not Watching** — a generated placeholder PNG is loaded into your player
     showing the current state. *Limitation:* the automatic Not-Watching set
     requires an AniDB **series id** to key the synced preference on; a
     missing file whose series has no id keeps blocking, and the manual
     not-watching action (4b) is the escape hatch. The "known series"
     detection itself uses the series id when present and the series name
     otherwise.
4a'. With **auto-download disabled**, a missing now-playing file with
   plausible local copies (same AniDB episode, or a near-identical
   filename with no episode identity) proactively opens the
   **local-copy offer** modal — picking one writes the same manual
   mapping as 4a (see [BitTorrent Downloads](#bittorrent-downloads),
   the auto-download setting, for the full rules).
4a. You can manually map to a different file:
   - Select the red entry, press `M` to open browser
   - Browser opens to the directory most recently used for files from that
     series (the main loop supplies it from `series_map_dirs` when the
     browser is requested; unknown or vanished directories open at the media
     roots)
   - Files are sorted by edit distance to the target filename by default;
     `Tab` switches to newest-mtime-first
   - Or **drag-and-drop (paste) a file** onto the Map dialog: a single
     existing regular file path (in any of the terminal drag shapes accepted
     by paste-to-add) maps the entry directly, even if the file lives
     outside every media root. Multiple files dropped at once are ignored;
     any non-file paste still goes to the browser's type-to-search filter
   - The chosen path is canonicalized at the boundary (as is a dragged-in
     path), so the durable mapping row never depends on the working
     directory. A mapping whose file has vanished falls back to normal
     matching: the entry resolves Missing. A loss observed mid-session (a
     failed serve or load) prunes the durable row; a mapping merely absent
     at startup (e.g. an offline mount) is kept, unregistered, and revives
     if the path returns
     (why: [decisions](decisions.md#manual-mapping-path-canonicalization-and-loss-handling))
4b. You can manually set yourself to "not watching" on a file that's Missing
   (e.g. a known series but you don't have this episode yet). This clears the
   "missing from known series" block
4c. By default: The file is retrieved from peers using a bittorrent-like protocol.
    Downloaded files live in the **download cache** and are evicted according to
    the retention policy; they are never automatically placed in a media root.
    An explicit **archive** action moves a cached file into the download root,
    aka. the topmost media root. By default it uses
    [Series name]/[Original filename]; the Files setting can instead
    place [Original filename] directly in the root. See
    [Download Cache](#download-cache-and-retention).
### User States

Each user has a state describing their readiness. The default value for this
can be set on the settings screen.

This state is **derived** from two independent sources:

1. **Per-series watch preference** (`Map<(UserId, ListEntryId), LwwCell<SeriesPreference>>`,
   `SeriesPreference { state: SeriesWatchState, set_by: Option<UserId> }`):
   a user's commitment to a specific series, keyed by its
   [List](#the-list-series-tracker) entry rather than by AniDB series id.
   AniDB linking is enrichment only (episode metadata, franchise grouping)
   and is never a prerequisite for commitment
   (why: [decisions](decisions.md#commitment-keyed-by-list-entry-not-anidb-id)).
   Resolving the now-playing file to a `ListEntryId` (for
   `/watch`/`/maybe`/`/skip`, the watch-cycle key, and the Users-pane `n`
   action) auto-creates an entry on first use if none already claims the
   file -- see [Series Identity](#series-identity) for the resolution
   order. With **three** `state` values:

   - **Watching** (committed): "I am definitely watching this series." The
     group waits for this user even when they are **absent** -- Lost,
     Departed, or quit. This is the only state that blocks across absence
     (see [Playback Rules](#playback-rules)); unblocking a committed-absent
     user takes a deliberate per-file [acknowledge](#playback-rules).
   - **Maybe** (the default): opportunistic / undecided -- "I'll watch if
     I'm here, but don't hold up the night for me." A **present** Maybe user
     gates playback exactly like a committed one (the group waits for their
     file); an **absent** Maybe user does not block. This is the value for
     every series a user has never explicitly ruled on.
   - **NotWatching** (definite no): the user skips this series and **never**
     gates playback on it, present or absent, and it is not auto-downloaded.

   When the currently playing file belongs to a series, that user's
   commitment to it is one input to their derived state. A user with no
   stored preference for the series is treated as **Maybe** -- the schema
   stores `Watching`/`NotWatching`/`Maybe` explicitly, and an *absent* map
   entry also means Maybe (see [sync-state.md](sync-state.md#series-preference)).

   **Becoming committed** is a deliberate act -- being listed in a
   [List](#the-list-series-tracker) entry's `watchers` set, or a per-series
   action (`/watch`, or the watch-cycle key in the playlist/series pane).
   Both write the `(UserId, ListEntryId)` preference directly; neither needs
   an AniDB link. `Ctrl-R` / "mark ready" does **not** commit: it clears a
   pause or an auto-`NotWatching` back to **Maybe**, never to Watching
   (why: [decisions](decisions.md#ctrl-r-never-commits-to-watching)).

2. **Manual override** (`LwwCell<Option<ManualState>>`): The user can manually
   pause (stepping away), which overrides the series-based state. The override
   is cleared when the user explicitly resumes. `ManualState` is
   `Paused | Away { set_by: UserId }`.

**Away**: any user can mark *another* user as Away (`/afk <name>` or `/away
<name>` in chat, or `a` on a user in the Users pane), and a user can mark
*themselves* away (`/away` with no name). Away behaves like Not Watching for
playback gating, and is displayed with attribution ("away, set by Baughn").
It is cleared by a deliberate "I'm here" action from the marked user's
client -- **attempting to unpause the player, or pressing Enter to send a
chat message** -- back to normal. Merely *typing* a chat line (without
sending it) does not clear it. There is no permission system: any user may
mark any other
(why: [decisions](decisions.md#away-is-cleared-by-activity-not-by-typing)).

**Marking others not-watching**: any user can set *another* user's series
preference to NotWatching -- `n` on a user in the Users pane (the now-playing
series), or `/skip <name>` in chat. Unlike [Acknowledge](#playback-rules) (a
per-file one-shot, re-needed every episode) this is a durable preference
change: playback stays unblocked for the whole series until the subject's
own later write overrides it. The value is plain LWW; there is no
special-casing, unlike Away's clear-by-the-marked-user's-activity rule
(why: [decisions](decisions.md#marking-others-not-watching-is-plain-lww)).
The write is attributed to the setter (`set_by: Some(actor)`), and the
narrator names them ("Baughn set Kim to not-watching Frieren (by Baughn)").
`a`/`n` on the Users pane also work on a [known-but-offline](#presence)
user who hasn't connected yet today, not just a currently-listed one.

Derived states (manual override wins; otherwise the now-playing series'
commitment decides):
- **Ready**: No manual override, and the current series is **Watching**
  (committed)
- **Maybe**: No manual override, and the current series is **Maybe** (the
  default). Gates only while the user is present
- **Paused**: Manual override is set to Paused
- **Away**: Manual override is set to Away (does not block playback)
- **Not Watching**: Current file's series is marked NotWatching (no manual override)

### File State

Each user has a flag describing their *ability* to play the current file.
It can have one of three values:

- **Ready**: The hash matches, the file is loaded, and it can be unpaused as desired.
- **Missing**: The file doesn't exist, or the hash is mismatched, and none of the
  step 4 options from file matching have been performed.
- **Downloading**: The user's client is actively retrieving the file from
  peers. Playback gates on the holder's **playable verdict**. The
  downloading client checks whether any chunk is missing within the **20%
  window ahead of its current playback position** (position 0 before the
  file loads) and advertises the result as its availability variant:
  `Downloading` blocks; `DownloadingPlayable` doesn't. Every other client
  reads the variant; none recomputes the gate
  (why: [decisions](decisions.md#playable-verdict-is-computed-by-the-downloader)).
  The window is approximate: time maps to bytes proportionally, and the
  20% buffer absorbs variable bitrate.

  When the window ahead of the start fills in, the client **loads the
  partial file into the player** and watches with the group. The download
  assembles in place at its final cache path, so its own completion needs
  no reload. A verified copy arriving through any *other* channel (such as
  a browse import placing a fresh inode over that same path) always
  re-issues the load
  (why: [decisions](decisions.md#in-place-completion-needs-no-reload-other-channels-always-reload)).
  If playback catches up to a gap, or a seek lands past the downloaded
  region, the verdict flips back, the user gates, and the group pauses
  until the window refills. A seek re-anchors the verdict and fetch window
  immediately, not at the next position sample. The playback position also
  re-anchors the download's sequential fetch window, so the scheduler
  always fetches exactly the range whose absence would gate.

  The partial is sparse (unfetched regions read as zeros), so the player
  can report a bogus end-of-file mid-episode. A partial's EOF report is
  therefore only believed when the last known position sits within a few
  seconds of the entry's duration; anything earlier is rejected, and the
  flipped verdict gates instead. A rejection is a deferral, never a
  terminal state, and never a spin: the client re-arms EOF reporting and
  seeks the player back to the last position observed **while the file was
  advertised playable**. The same target is never seeked twice without a
  position tick past it in between; when no verified position exists the
  rejection only re-arms. The retry paths are the playable re-offer (window
  refilled ⇒ re-seek, or reload when no verified position was ever seen)
  and the in-place completion, which re-issues the Load when a rejected
  EOF is outstanding, so the genuine end still advances the group once the
  download fills in
  (why: [decisions](decisions.md#phantom-eof-on-a-sparse-partial-2026-08-21)).

  A partial the player cannot open at all (an `.mp4` whose index sits in
  the unfetched tail) is not offered again until ~10% more of the file has
  arrived. While the retry is deferred the client advertises plain
  `Downloading`, so it gates rather than letting the group play on without
  it (why: [decisions](decisions.md#unopenable-partial-retry-gap)). There
  is no download-speed-vs-bitrate rule; the group judges a download by
  watching how fast its percentage moves
  (why: [decisions](decisions.md#bitrate-vs-download-speed-unpause-rule-dropped-2026-08-17)).

### Ready States (UI Display)

Each user has a ready state shown by state & color in the Users pane.
Their ready state is decided by a combination of the above; this only exists in the UI.

| State | Color | Meaning |
|-------|-------|---------|
| Ready | Green | (Ready, or a present Maybe) & Ready |
| Paused | Yellow | Paused & Any (blocks like red; yellow says "a friend paused", not "something is broken") |
| Away | Gray | Away & Any (shows who set it) |
| Not watching | Gray | Not watching & Any |
| Committed, away | Red | Watching (committed) & **absent** (Lost/Departed) -- blocks; acknowledge to play past |
| Downloading | Green | Ready & Downloading [playable from its position] |
| Downloading | Blue | Ready & Downloading [still fetching] |
| Downloading | Red | Paused / Away / Not watching & Downloading |

A present **Maybe** user displays exactly like Ready; both gate on their
file state while present. The per-series distinction lives in the
playlist's right-aligned watch tag, not the Users-pane colour.

An in-progress download is **always** shown: a peer actively downloading
the now-playing file reads as Downloading even if their derived state is
Paused, Away, or Not Watching. The colour carries the rest: green once it
can play and they are Ready, blue while a Ready peer is still fetching, and
red otherwise
(why: [decisions](decisions.md#downloads-are-never-shadowed-in-the-users-pane)).

Departed users (see [Presence](#presence)) are shown on the dim, italic
known-offline line -- **except** a committed (Watching) absent user, who
keeps gating the now-playing file and is surfaced as a "committed, away"
blocker until they return or the group [acknowledges](#playback-rules) past
them. Seeders are not listed as users; they appear on a separate dim
"seeders:" line.

The video player carries a persistent **"Waiting for …" OSD overlay**
whenever someone blocks playback of the now-playing file: every blocker
with a short reason ("Waiting for Kim (downloading 34%), Nero (paused)"),
derived from the same gating derivation as the Users pane. It is shown to
**everyone** — including the blockers themselves — and cleared the moment
nobody blocks. It is an mpv `osd-overlay` (top-right), independent of the
chat OSD, and survives player relaunches
(why: [decisions](decisions.md#waiting-for-osd-shares-the-gating-derivation)).

**How states change:**

- **On join**: User State starts as Ready or Paused (depending on "Ready on startup"
  setting); File State depends on whether the file was found locally
- **Missing file (unknown series)**: User State -> Not Watching; File State -> Missing;
  placeholder text loaded into player. *Suppressed when the file is
  obtainable*: if a present peer (typically the seeder) advertises the
  file Ready, it downloads instead of writing Not Watching, and the
  placeholder shows while it arrives. A residual race (the source's Ready
  not yet synced when the decision fires) can still set Not Watching once;
  the Downloading display masks it and Ctrl-R clears it
  (why: [decisions](decisions.md#auto-notwatching-suppressed-when-the-file-is-obtainable)).
- **Missing file (known series)**: File State -> Missing (blocks playback)
- **Missing file (downloading enabled)**: File State -> Downloading; the
  placeholder shows while the first 20% window verifies, then the partial
  file loads into the player and plays with the group (see
  [File State](#file-state)). Every playlist entry the client is
  downloading also shows its percentage in the Playlist pane
  (why: [decisions](decisions.md#download-progress-visible-without-selection))
- **Manual pause** (in player): Manual override -> Paused
- **Attempt unpause** (in player): Manual override -> None; unpauses if all users permit
- **Mark ready / unready** (`Ctrl-R`, global): toggles your own readiness
  without touching the Users pane. Marking ready clears your manual
  override, latches playback intent Playing, **and** flips the
  now-playing series back to **Maybe** if it was marked Not Watching --
  the path to undo an auto- (or self-) Not Watching. It does **not**
  commit you to Watching; that is a deliberate act (see below). Marking
  unready pauses (manual override Paused, intent Paused).
- **Marked Away** (by another user, or yourself via `/away`): Manual override
  -> Away; cleared when the marked user's client unpauses the player or sends a
  chat message (not by merely typing)
- **Set watch state** on a series (`/watch` / `/maybe` / `/skip`, or the
  watch-cycle key in the playlist/series pane): series preference updated to
  Watching / Maybe / NotWatching. Setting NotWatching also clears a "missing
  from known series" block when applicable.
- **Acknowledge a committed-absent blocker** (`/ack`, or from the blocker
  line): records a **per-file** one-shot that lets the group play past a
  committed (Watching) user who is absent. It is scoped to the current
  now-playing file -- advancing to the next episode re-raises the block, so
  it is re-acknowledged consciously each file (see [Playback Rules](#playback-rules)).

### Playback Rules

1. The video plays iff the shared **playback intent** is Playing **and**
   no interactive user *blocks*. Whether a user blocks depends on their
   commitment to the now-playing series and their presence (seeders never
   gate; a user with no peer entry is ignored):

   - **NotWatching**: never blocks (any presence).
   - **Away**: never blocks (any presence) -- this is also what an
     [acknowledge](#playback-rules) writes.
   - **Maybe** (the default): blocks only while **present** and not
     ready-to-play (a Missing/insufficiently-downloaded file, or a manual
     Paused). An **absent** (Lost/Departed) Maybe user does **not** block
     (why: [decisions](decisions.md#absent-maybe-users-do-not-block)).
   - **Watching** (committed): blocks whenever they are not ready-to-play,
     **including while absent** (Lost or Departed) -- "wait for me even if
     I've been gone a week." A committed-absent user blocks until they
     return ready, or until the group [acknowledges](#playback-rules) past
     them for the current file.
   - **Absent inside an outage grace window** (any commitment): never
     blocks. See [Presence](#presence).

   The intent is a synced register (`LwwCell<PlaybackIntent>`,
   `Playing | Paused`) written by users (play/pause actions) and the server.
   The server forces it to Paused on **any** Lost (committed or not) while
   the video is not playing, when an [outage grace](#presence) window runs
   out, on graceful quit during playback, and on EOF-advance; gating then
   decides
   whether pressing play resumes -- for an absent Maybe user it does, for a
   committed one it does not until acknowledged
   (why: [decisions](decisions.md#playback-intent-is-a-latch)). The
   **timeout-ladder** Lost->Departed promotion does *not* re-force Paused
   (the outage grace window, which outlives it, does the pausing). Only the
   graceful-quit *immediate* departure (which skips Lost) force-pauses
   (why: [decisions](decisions.md#lost-to-departed-promotion-does-not-re-pause)).

   **Acknowledging a committed-absent blocker** is a deliberate per-file
   one-shot: it records `(now-playing file, absent user)` in a synced set
   (`acknowledged_absent`), which suppresses that user's committed-absent
   block *for that file only*. Advancing now-playing (EOF or manual select)
   leaves the old entry behind, so the block re-raises on the next episode
   and is re-acknowledged consciously. The set is grow-only and cleared at
   compaction, like other ephemeral session state (see
   [sync-state.md](sync-state.md#acknowledged-absent))
   (why: [decisions](decisions.md#acknowledge-is-a-per-file-set-not-an-away)).
2. If you press play in your player but someone is Paused or has a Missing file:
   - Your player is immediately re-paused
   - You are marked Ready, and intent is set to Playing (you tried!) --
     playback starts the moment the last blocker clears
3. When someone pauses, everyone pauses: pausing sets both your manual
   override (so others see *who* is blocking resume) and intent to Paused.
   Pressing play clears your own override and sets intent to Playing.
4. When someone seeks, everyone seeks (via seek authority; see [sync-state.md](sync-state.md))
5. **Drift correction** aligns each client to a **position reference** using
   three bands (thresholds configurable in one place; defaults below):
   - **< 150ms**: ignore
   - **150ms - 3s** *sustained* (a few consecutive samples -- one noisy
     sample never triggers): slew -- adjust playback speed proportionally,
     up to ±2% far out and tapering as the gap closes (mpv `speed`
     property, pitch-corrected), until the gap is under **25ms**
   - **> 3s** sustained: hard seek

   The engage (150ms) and release (25ms) thresholds are far apart, and
   mid-correction speed updates are quantized and rate-limited (~1/s)
   (why: [decisions](decisions.md#drift-correction-hysteresis-and-rate-limiting)).

   The position reference is the **seek authority's** position when a *user*
   holds authority (or the server has pinned an outage-rejoin `Anchor` user,
   see [Presence](#presence)) -- **but only when that user is a valid
   same-file source**:
   present and advertising the now-playing file `Ready` or
   `DownloadingPlayable` (a downloader playing the verified window counts;
   when the whole group is downloading a fresh episode they are the only
   valid sources there are). An invalid user authority is treated exactly
   like Server authority below; it is never followed
   (why: [decisions](decisions.md#invalid-user-authority-is-never-followed)).
   Symmetrically, a client that does not hold the real now-playing video
   never *takes* seek authority or publishes a position from its
   placeholder in the first place -- see the `holds_now_playing` gate in
   [Player Integration](#player-integration).

   Under the outage-rejoin `Laggard` authority, the reference is the
   **furthest-behind** eligible peer instead of the furthest-ahead one
   (see [Presence](#presence)).

   The authority is the **Server** for most of an episode -- it is set to
   `Server` on every EOF-advance and manual now-playing change, and only a
   manual seek hands it back to a user -- and the Server has *no position*.
   In that case (and when a user authority is not a valid source) each client
   falls back to following the **furthest-ahead present peer that has the
   now-playing file loaded** (advertises `FileAvailability::Ready` for it):
   the "leader". Following the leader makes laggards catch up *forward* (no
   group rewind); the leader, and anyone tied with or ahead of it, follows no
   one, so the group converges on the front
   (why: [decisions](decisions.md#leader-fallback-under-server-authority)).

   Eligibility -- for both the leader election and validating a user
   authority -- is restricted to peers whose position is **for this file**.
   Two gates, both required: the peer advertises now-playing as
   `FileAvailability::Ready` (or `DownloadingPlayable`), **and** their
   `PlaybackPosition` carries a `file` tag equal to now-playing. The file
   tag is the load-bearing one; `Ready` alone is *not* sufficient because
   it is set on **prefetch**. The tag is a clock-free identity check; it
   excludes absent users, users on a different file, and users watching a
   placeholder (file missing / still downloading / not watching). The tag
   is trustworthy at its source because the player actor attributes
   positions to a file only after mpv's own path echo confirms that file
   is loaded -- see [Events from Player](#events-from-player)
   (why: [decisions](decisions.md#position-file-tag-gates-leader-eligibility)).

   **Saved position.** Each file has at most one group **saved
   position**, synced state written only by the server. The server
   writes it for a file whenever the group stops watching that file:
   - **Switching away**: any change of now-playing away from the file
     (a manual select, an EOF advance, or a merge that changes
     now-playing). The value is computed from positions *before* the
     change takes effect.
   - **The last viewer leaving**: the last present interactive user
     leaves (graceful quit, or Lost) while the file is now-playing.

   The value is the **median** position of every user who has the file
   *loaded*: an interactive user (not a seeder) who advertises the file
   `Ready` or `DownloadingPlayable` and whose `PlaybackPosition` carries
   that file's tag. These are the two leader-eligibility gates above. A
   user counts if they were present just before the change, and in the
   last-viewer case that includes the user who is leaving. With an even
   count, the median is the mean of the two middle values. If the median
   is at or past **85%** of the file's known duration (the same
   threshold as personal watched, see [Watch Tracking](#watch-tracking)),
   the saved position is **0**, so a finished or nearly finished file
   starts from the top next time. With no known duration, the median is
   stored as is. With no loaded users, the existing saved position is
   left unchanged.

   **Resumption.** Every `Load` of the real now-playing video resumes
   at the file's saved position, or at 0 if it has none. The actor seeks
   there on load through the crash-restore path (programmatic,
   echo-suppressed, never a `UserSeek`). Anyone who loads while peers
   are present is then pulled to the live group by ordinary drift
   correction. Raw `PlaybackPosition` samples are never a resume source.
   One register per user holds only that user's latest file, so an
   absent user's sample is arbitrarily stale
   (why: [decisions](decisions.md#saved-position-per-file)).
6. Seeks are debounced (1500ms) -- only broadcast after the user stops scrubbing
7. **EOF** advances playback on the server (the authoritative entity for
   "file ended"): clients whose player reaches end-of-file send an
   `EofReached { file }` report to the server; when the server receives the
   first report matching the current now-playing file from a present, watching
   user -- Ready (committed) or Maybe, but not a seeder and not one whose
   derived state is Not Watching, Away, or (manually) Paused -- it records the
   saved position (0 past 85%), marks the file watched, auto-advances The
   List's `next_ep`, sets playback intent to Paused (the next episode loads
   paused; anyone presses play when ready), takes seek authority, and advances
   now-playing:
   - **Standalone File entry**: remains on the playlist in muted colors as
     play history; now-playing moves to the next playable playlist entry
     (skipping `N = 0` and parked series, clearing now-playing at the end).
   - **Series entry**: advances the series cursor by one episode along
     `Regular episodes -> season S specials (cataloged) -> direct Sequel
     Regular 1 -> its S specials`, skipping `C`/`T`/`P`/Other extras and
     `SideStory`/`Summary` branches (if the finished episode was a manual
     `C`/`T`/`P`/unnumbered pick, the cursor parks).
     - When **`N >= 2`**: decrements `N` by 1 (`N -> N - 1`, stopping at `1`)
       and sets now-playing to the newly resolved head episode (if that
       episode is missing/unreleased, parks the cursor and moves now-playing
       to the next playable playlist entry).
     - When **`N <= 1`**: leaves `N` unchanged (`N = 1` stays `1`; `0` is
       only set manually with `-`) and moves now-playing to the next playable
       playlist entry (or clears now-playing at the end).
   Later duplicate reports no longer match now-playing and are ignored, making
   the transition idempotent. Users can select any entry with Enter to set it
   as now-playing. A manual selection of a **different** file mirrors the
   playback-state half of the EOF transition: it loads the new file **paused
   at its saved position** (0 if it has none; see Saved position above) -- the
   client writes playback intent Paused alongside the now-playing change, and
   the server resets seek authority to Server on the now-playing op -- so the
   group presses play when ready, just like an EOF advance. It does **not**
   mark the abandoned file watched or advance The List
   (why: [decisions](decisions.md#manual-select-does-not-mark-watched)).
   Re-selecting a standalone File that is already now-playing is a no-op and
   does not pause; pressing Enter on an already-playing Series entry opens the
   Episode Browser to retarget it.

### Before Playback Starts

Before unpausing is allowed, DessPlay verifies file contents match: the
local file's ed2k hash is compared across all Ready users, and a mismatch
blocks unpause (File State -> Missing). This prevents sync issues from
different encodes/versions. See [Content Hash](#content-hash).
### Chat

- Daily compaction retains the latest **10,000 synced messages**, plus new
  messages between compactions. The server archives full history. Increasing
  retention does not backfill messages already trimmed from replicated state.
- Type in the chat input (always visible at bottom of chat pane)
- Press Enter to send
- Messages appear in the chat pane AND as OSD in the video player — a
  rolling overlay (top-left, mpv `osd-overlay`) holding the recent
  messages. Each line stays a minimum of 8 seconds and expires
  individually (why: [decisions](decisions.md#osd-chat-lines-expire-individually)).
  Your **own** messages are not echoed to your OSD
- **Username tab-completion**: pressing `Tab` completes the word at the end
  of the input when it is a non-empty, case-insensitive prefix of an online
  username (present or lost peers, seeder-role peers such as the
  [oracle](#oracle) included; departed users excluded). When the buffer is *nothing but* that prefix the completion
  appends `": "` (the IRC "Baughn: " address form); mid-sentence it just
  fills in the name. If several names match, repeated `Tab` (without an
  intervening edit) cycles through them. When the trailing word matches no
  username, `Tab` keeps its normal job of cycling panes
  (why: [decisions](decisions.md#tab-completion-yields-to-pane-cycling)).
- **Mention highlighting**: in the chat log, any word matching an online
  username is drawn in that user's [palette color](#subtitle-display) + bold
  (trailing punctuation like `:` or `,` is matched-through but stays plain).
  Mentions of *your own* username are additionally reversed, so a ping stands
  out at a glance.
- **Scrollback accordion**: while the chat log isn't following the newest
  line, its bottom border (above the input) becomes a zigzag,
  `└╱╲╱╲╱╲┘`, in the border's style. Chat and IRC messages that arrived
  below since the log stopped following (not system, subtitle or
  separator lines) are counted, bold, in its middle: `↓ 3 new`. Clicking
  it follows the newest line again, as does sending a message or pressing
  `End` once the input cursor is already at the end of the line (including
  an empty input; from mid-line, `End` moves the cursor to the end of the
  draft first). A layout
  whose `chat-log-frame` has no bottom border shows none. A minute after
  the first unseen message arrives, the accordion is **poked** and shakes
  (its cells slide a column to and fro for 1.5 s), then again at most
  once a minute and only when more have arrived since the last poke;
  following the newest line resets it. When houseguest visits are on,
  [Osaka](#houseguest) comes to do the poking; otherwise it shakes by
  itself. Not while a modal or other overlay is up or a chat selection is
  held (it waits for those to end). (why: [decisions](decisions.md#scrolled-back-chat-gets-an-accordion-osaka-pokes-2026-09-30))
- **Spoiler tags**: `||spoiler||` (Discord's syntax) hides part of a
  message. Spoilers are a **display concern**: the raw `||...||` text is
  what syncs and archives, and only the display sites decode it. Every
  display surface hides the run:
  - The chat log renders it as deterministically scrambled letters under
    sparse combining marks ("low-grade zalgo"). Everything except
    whitespace and plain ASCII punctuation is replaced class-for-class:
    letters and digits keep their class; CJK, emoji, arrows, and other
    symbols become letters.
  - The player OSD substitutes the same static scramble.
  - The **outbound IRC bridge** sends a static scramble of its own, seeded
    per message and never from the text, bars dropped (see IRC Bridge,
    Outbound).

  In the chat pane, **clicking** the scrambled run plays a ~600ms
  re-randomization tease; a **second click within 5 seconds** reveals the
  original (bars dropped) for the rest of the session, per client. A click
  after the window lapses re-teases with fresh letters. `/reveal` is the
  keyboard equivalent. The OSD and IRC have no reveal. The sender sees
  their own spoilers scrambled too. Inbound IRC and `/me` bodies parse
  spoilers like any chat text; system, subtitle, and narrator lines never
  do. The scramble is seeded by message identity (no RNG): stable across
  repaints, identical between the chat pane and the OSD
  (why: [decisions](decisions.md#spoilers-are-a-display-concern)).
- System messages (joins, disconnects, state changes) appear in chat --
  see [System Messages](#system-messages)
- Text commands start with `/`. Typing `/` shows a grey, filtered list of
  the available commands at the bottom of the chat pane; it narrows as
  more of the command is typed and disappears once the input no longer
  matches one. An unknown command (or one that can't run, e.g. `/skip`
  with no series info yet) posts a local-only system line. The commands:
  - `/quit` (aliases `/exit`, `/q`; also Ctrl-C) -- quit DessPlay
  - `/ready` -- mark yourself ready (same as the "become ready" half of
    `Ctrl-R`: clears your manual override, latches Playing, and flips the
    now-playing series back to Maybe if it was Not Watching -- it does
    **not** commit you to Watching)
  - `/pause` -- mark yourself paused (manual override Paused, intent Paused)
  - `/away [name]` -- mark yourself (or, with a name, another user) as Away
    (alias `/afk <name>`; see User States). Marking yourself Away holds until
    you unpause the player or send another chat message.
  - `/watch` -- **commit** to the now-playing file's series (sets your
    per-series preference to Watching, so the group waits for you even when
    you're absent; resolves to a [List entry](#series-identity), creating one
    automatically if the file doesn't match one yet -- no AniDB link needed)
  - `/maybe` -- set the now-playing file's series to Maybe, the opportunistic
    default (same [List entry](#series-identity) resolution as `/watch`)
  - `/skip` -- stop watching the now-playing file's series (sets your
    per-series preference to NotWatching; same resolution as `/watch`)
  - `/ack` -- acknowledge the current committed-absent blocker(s): a per-file
    one-shot that lets the group play past a committed (Watching) user who is
    Lost/Departed, and latches intent Playing. Re-needed on the next episode.
  - `/summon` -- ping everyone [known but offline](#presence) on IRC in one
    PRIVMSG, with the mandatory Dess-girl link. The client decides "IRC
    bridge disabled" and "everyone's here" itself, with no round trip.
    The IRC actor matches each absent username to a live channel nick by
    edit-distance similarity (e.g. `Nero` -> `Nero200`, excluding `*Dess`
    bridge echoes); it tracks channel membership from
    NAMES/JOIN/PART/QUIT/NICK. A local system line reports who was pinged
    (by the nick actually addressed) and who had no plausible nick
    (why: [decisions](decisions.md#summon-decides-client-side-and-matches-nicks-in-the-irc-actor)).
  - `/me <action>` -- send an IRC-style action ("* Baughn waves"). Unlike
    the other commands this is a real, **synced** chat message (it reaches
    everyone, persists, and shows on the player OSD as "* Baughn waves");
    sending one also clears your own Away. The action is carried inline in
    the message text using the CTCP `ACTION` convention
    (`"\x01ACTION waves\x01"`); only the display sites decode it. In the
    chat log the action phrase renders **grey**; the sender keeps its
    palette colour and mentions still highlight through it
    (why: [decisions](decisions.md#me-actions-ride-inline-as-ctcp-action)).
  - `/reveal` -- reveal the newest still-hidden [spoiler](#chat) on
    screen (the keyboard path for the spoiler click flow; repeat for
    earlier ones). Posts a local notice when nothing on screen is hidden.
  - `/settings` -- open the settings screen (also `F3`)
  - `/rogue` -- play The Waiting Below (also `F4`)
  - `/changelog` -- open the full changelog viewer (see
    [Changelog](#changelog))
  - `/resync` -- clear the local synced state and restart the client
    (also the Settings → Account action row); the restart re-adopts
    the server's copy. This is the manual remedy the advisor suggests when
    divergence persists through three failed auto-heals
    (docs/sync-state.md, Manual Reset). Posts a local notice; no confirm
    modal (why: [decisions](decisions.md#resync-needs-no-confirmation)).
    Local-only tables (watch history, hash cache, manual mappings) are
    untouched; availability re-derives from local files.

### IRC Bridge

Each interactive client (never a seeder -- they have no chat) optionally
mirrors **its own** chat into a shared IRC channel that others can keep
open or log, and surfaces messages from plain-IRC users back into the
chat pane (why: [decisions](decisions.md#irc-bridge-motivation)). It is
**on by default**; defaults are `irc.rizon.net`, TLS (port 6697),
channel `#dess`.

- **Identity.** The client connects as `[Username]Dess` (e.g.
  `BaughnDess`). The username is sanitized to a legal IRC nick (illegal
  characters dropped, a letter forced to lead, length capped) while the
  `Dess` suffix is always preserved. On a nick collision (433) the client
  retries with a disambiguator that **keeps `Dess` terminal**
  (`Baughn2Dess`) (why: [decisions](decisions.md#dess-suffix-stays-terminal)).
- **Outbound.** Only the local user's own chat messages are sent. They
  are tapped at the same `Mutation::Chat` site that feeds the synced
  chat, so events, subtitles, and narrator/system lines are never
  forwarded. A `/me` action goes out as a real IRC CTCP ACTION (the wire
  form is identical to DessPlay's inline `"\x01ACTION …\x01"`, so it
  forwards verbatim). **`||spoiler||` runs are masked at the tap** with a
  static scramble (bars dropped, CTCP framing preserved). The mask is
  seeded from a per-process message counter, never from the message
  text, so its letters differ from the chat/OSD rendering of the same
  message (why: [decisions](decisions.md#irc-spoiler-mask-seeding)).
  Long plain lines are split to fit IRC's 512-byte limit; newlines
  become separate messages. A `/me` **CTCP action is never split**; an
  over-long emote is left to the server's 512-byte truncation
  (why: [decisions](decisions.md#ctcp-actions-are-never-split)).
  `/summon`'s ping is the one other outbound message and is **not**
  tapped from `Mutation::Chat`: it goes out directly as a PRIVMSG and is
  never mirrored into the local chat log or synced; only the summon
  *outcome* (who was pinged) becomes a local system line.
- **Inbound.** Messages from IRC nicks that do **not** end in `Dess` are
  shown locally, rendered like normal chat (per-nick color, mention
  highlight) but with a dim `irc` tag so they aren't mistaken for
  DessPlay peers. These lines are **local-only, never synced**. Messages
  from `*Dess` nicks are dropped. Known cost: a genuine IRC user whose
  nick ends in "dess", e.g. `Goddess`, is also dropped
  (why: [decisions](decisions.md#inbound-irc-lines-are-local-and-dess-nicks-are-dropped)).
- **Presence.** External IRC users' JOIN, PART, QUIT, and KICK events
  appear as local system notices naming the channel, with departure reasons
  when supplied. The same `*Dess` filter applies to the joining/departing
  nick. Initial NAMES rosters do not announce joins; QUIT notices require
  known channel membership, and nick changes silently update that membership.
  Other channels do not affect the roster or produce notices. Presence
  notices are never synced or forwarded back to IRC
  (why: [decisions](decisions.md#irc-presence-notices-2026-09-13)).
- **Lifecycle.** A dedicated [IRC actor](architecture.md#ircactor) owns
  the TLS connection, reconnects with capped backoff, answers PING, and
  is reconfigured live when the IRC settings change (disabling it makes
  it QUIT and idle). Connect/disconnect post local system lines. If the
  bridge is kicked, it reconnects using the rejection backoff. The
  channel is **public and unauthenticated** -- unlike the encrypted QUIC
  group, anything said in DessPlay chat is visible (and bot-loggable) on
  IRC; the settings screen says so.

### Inline Chat Images

An image link posted in chat -- synced DessPlay chat or the IRC bridge,
treated the same -- is fetched and rendered inline in the chat log,
directly under its message. Off-switchable in Settings → Playback &
display ("Inline chat images", **default on**); when off, or on any
failure, the link stays plain text with no error chrome.

- **Detection.** The **first** `https://` URL in a message whose path
  ends in `.png`, `.jpg`, `.jpeg`, `.webp`, or `.gif`
  (case-insensitive; query string and fragment ignored). Plain `http://`
  and extension-less URLs never trigger a fetch (why:
  [decisions](decisions.md#chat-image-fetching-is-https-only-and-hard-capped)).
  A second URL in the same message stays a plain link; a URL posted
  twice renders under its first occurrence only.
- **Fetching.** Every client fetches independently (inbound IRC is
  local-only; there is nothing to sync). The source channel is public
  and unauthenticated, so downloads are hard-capped: https-only
  (redirects included), 5 MB on the wire, 30 s timeout, `image/*`
  content-type when one is sent, decode limits of 8192 px per axis and
  64 MB, format sniffed from magic bytes rather than the remote-chosen
  extension. At most two fetches run at once. An animated GIF shows its
  first frame. Wire bytes are cached under `cache_dir/images/` (names
  are `sha256(url)`), evicted oldest-first past 64 MB.
- **Working set.** Each client keeps at most eight image slots, including
  outstanding requests, independently of chat retention. Candidates come from
  32 messages starting at the scroll anchor followed by the previous 32;
  at the live tail, from the newest 64 messages. Only first occurrences of
  URLs qualify. Offscreen pixels outside this window are released; visiting
  older history loads its images on demand, using the disk cache when present.
  Completed images are at most 1280 px per edge in RGBA8 (at most 50 MiB
  for eight decoded images, excluding terminal encodings and an open viewer).
  In-flight requests retain their slots until delivery, including after moving
  away or disabling images; unwanted results are discarded. Results use reliable
  delivery so full UI queues cannot permanently exhaust the request budget.
- **Display.** The image occupies blank, non-selectable rows reserved
  under its message, at most **one third of the chat log's height**,
  aspect preserved. It scrolls with the log and is cropped at the
  viewport edge -- scrolling reveals it gradually, never rescales it.
  Rendering uses the **terminal's own graphics protocol** when the
  startup query reports one (Kitty, sixel, iTerm2), and otherwise
  **truecolor Unicode half-blocks** (`▀` cells) drawn at the terminal's
  real font aspect ratio (why:
  [decisions](decisions.md#the-detected-graphics-protocol-is-the-default));
  `DESSPLAY_IMAGE_PROTOCOL=halfblocks` opts out of graphics, and
  `kitty`/`sixel`/`iterm2` force a protocol for experiments. Images hide
  while a modal or overlay is up
  (why: [decisions](decisions.md#inline-images-hide-under-modals)), and
  never appear in the under-modal recent-chat tail.
- **Fullscreen viewer.** Left-clicking visible image pixels opens a fullscreen
  modal showing only that image, centered on black and scaled up or down to
  fit the terminal while preserving its aspect ratio. Terminal resize refits
  the image. Any keypress (including global shortcuts) or another mouse click
  anywhere dismisses the viewer and consumes that input. The opening click's
  release, pointer motion, wheel scrolling, and paste do not dismiss it.
  Chat drafts, focus, and scroll position are retained. Only painted pixels
  are clickable, including a partially scrolled image; borders and URL text
  do not open the viewer. There is no keyboard command to open it.
- **Terminal state.** Right after entering the alternate screen the
  client resets left/right margin mode, the scroll region, and origin
  mode (`CSI ?69l`, `CSI r`, `CSI ?6l`), and turns off xterm
  modifyOtherKeys and the Kitty keyboard flags (`CSI >4;0m`,
  `CSI =0u`). Every frame assumes absolute cursor addressing and that
  `CSI s`/`CSI u` save and restore the cursor, and input decoding
  assumes legacy key encoding; those hold only in that state, and a
  terminal keeps it across the alternate-screen switch, so whatever the
  previous program left set would otherwise leak into ours (why:
  [decisions](decisions.md#the-terminal-state-prologue)).

### System Messages

The chat log narrates what the group is doing -- who joined, who paused,
what got put on. These lines are **derived, not synced**: a small
synchronous **chat narrator** in the session layer diffs each new (state
view, peer list) against the previous one and emits a local system line
for each change. Every client narrates the same lines, because every
client diffs the same synced inputs
(why: [decisions](decisions.md#system-messages-are-derived-not-synced)).

**A late joiner does not see past events**: a transition like "Baughn
paused" cannot be reconstructed from a snapshot that holds only the
*current* value. Two things *do* reach late joiners, called out below:
the player crash (a real synced chat message) and the day separators
(recomputed from the persisted chat timestamps).

System lines render like the existing local-only lines: dim, no sender,
interleaved into the chat by shared-clock arrival time (the same
mechanism that already posts command feedback and archive results).

| Event | Derived from | Example line | Delivery |
|-------|--------------|--------------|----------|
| **Player crashed** (died twice in 30s) | the crashing client writes a chat message | "Baughn: my player crashed -- pausing" | **Synced** (a real chat message: persisted, shows the sender, late joiners see it) |
| **Player gave up** (died three times in 30s) | the crashing client writes a chat message | "Baughn: my player keeps crashing -- giving up until someone picks another file" | **Synced** (a real chat message; same rationale as Player crashed) |
| **Seek** (> 5s user scrub) | the explicit `UserSeek` carried by user seek-authority | "Baughn skipped 08:12 → 12:34" (`from` = where the debounced scrub began; `to` = where it settled) | Local (every genuine user seek, including the first in an episode; automatic load-to-zero, drift-correction, and restore seeks never create a `UserSeek`) |
| **New file** (manual select) | now-playing register change, no watched flip | "Now playing: [Frieren] - 02.mkv" | Local (the *what* persists in the playlist pane) |
| **New file** (EOF advance) | now-playing change + prior file's watched flag set | "Up next: [Frieren] - 02.mkv" | Local (ditto) |
| **Joined** | `PeerList`: a peer becomes Present | "Nero joined" | Local |
| **Connection lost** | `PeerList`: a peer becomes Lost | "Nero's connection dropped -- playing on for 3 minutes; pause and seek are locked" (an [outage grace](#presence) window opened), or "Nero's connection dropped -- everyone paused" (it was already paused). Our own drop reads "Your connection dropped -- playing on for 3 minutes" | Local |
| **Grace ran out** | `PeerList`: an absent peer's outage grace window closes | "Nero is still away -- playback paused" (ours: "Still no connection -- paused") | Local |
| **Left** | `PeerList`: a peer becomes Departed (a timeout *or* a graceful `Goodbye`) | "Nero left" | Local |
| **Back** | `PeerList`: Lost -> Present | "Nero is back" (ours: "Reconnected") | Local |
| **Paused** | manual-override map: None -> Paused | "Baughn paused" — or "Baughn is not ready" when nothing was actually playing (pause/unpause words are reserved for real video stops/starts) | Local |
| **Resumed** | manual-override cleared (Paused -> None) | "Baughn unpaused" — or "Baughn is ready" when others still block (playback then starts on the last blocker's clear, which narrates the "unpaused") | Local |
| **Away** | manual-override map -> Away | "Kim is away" / "Baughn marked Kim away" | Local |
| **Not watching** | series-preference map -> NotWatching (now-playing series) | "Kim set to not-watching Frieren (by Kim)" | Local |
| **Watching (committed)** | series-preference map -> Watching (now-playing series) | "Kim is committed to Frieren (by Kim)" | Local |
| **Maybe** | series-preference map -> Maybe (now-playing series) | "Kim set Frieren to maybe (by Kim)" | Local |
| **Acknowledged absent** | `acknowledged_absent` gains `(now-playing, user)` | "Playing past Baughn (committed, away)" | Local |

**Attribution.** Attribution comes from the data, not the writer. The
subject of a per-user / per-`(user, series)` change is the map *key*.
Away carries its setter in the value (`ManualState::Away { set_by }`),
so the line can name both when one user marks another ("Baughn marked
Kim away"). New-file lines are un-attributed; EOF-advance is told apart
from a manual selection by the prior file's watched flag flipping true.
Watch-preference lines are scoped to the **now-playing series** (the
`/watch` / `/maybe` / `/skip` / Ctrl-R surface). The series-preference
value carries `set_by: Option<UserId>` (mirroring `ManualState::Away`):
`None` for every self-directed write and system auto-write (rendered as
the subject, "(by Kim)"), `Some(actor)` for a write targeting *another*
user (`n` on the Users pane, `/skip <name>` -- see
[User States](#user-states)), rendered as the real setter ("(by Baughn)")
(why: [decisions](decisions.md#narrator-attribution-comes-from-the-data)).

**One line per action.** A single user-meaningful action often writes
several registers at once (pressing play clears the manual override
*and* sets intent to Playing; an EOF advance moves now-playing, forces
intent to Paused, *and* sets the watched flag). The narrator emits
**one** line per action, not one per register. In particular, the
server-forced intent -> Paused on Lost / departure / EOF is never
narrated as a bare "paused". Brief presence glitches under 30s never
reach Lost, so they stay silent. Drift-correction slews and automatic
hard seeks never create a `UserSeek`, so they never produce a "skipped
to" line. The 1500ms debounce captures the scrub's initial and final
positions and coalesces it into one authority write. Continuous
`PlaybackPosition` samples are never interpreted as seek events
(why: [decisions](decisions.md#one-narrator-line-per-action)).

**Seeders** are excluded from every presence-derived line, exactly as they
are excluded from the Users pane and playback gating.

**Day separators.** The log marks each new day on a **biblical day boundary at
09:00 local time**, not literal midnight. This is purely a **view
concern**, not an event and not stored anywhere: when rendering the
chat, a separator ("──── Thursday, June 18 ────") is inserted between
two adjacent lines whose 09:00-anchored local date differs. It is
recomputed from the (persisted) chat timestamps, so a late joiner sees
the separators too, and days with no messages produce no separator. The
boundary is local-time and per-client; it is never synced
(why: [decisions](decisions.md#day-boundary-at-0900)).

### Diagnostic Logs

`F11` toggles a live log modal across the full width of the upper two-thirds
of the terminal. The remaining area above the key bar shows a read-only live
tail of recent chat, preserving the normal chat draft and scroll position,
including when subtitles use a separate pane. It can open over another
modal; closing it restores that modal. `Esc` closes the viewer, or cancels an
open dropdown first. Background processing continues normally.

The viewer retains the current session's most recent **2,000 lines**, bounded
also to **2 MiB**. Individual events are limited to **16 KiB** in the viewer,
with a visible truncation marker; the daily file receives the complete event.
Terminal control characters are removed from displayed logs. Older daily files
remain available on disk; the modal does not load previous sessions.

The log follows new lines until the user scrolls back. `↑`/`↓` and
`PgUp`/`PgDn` scroll wrapped rows, `Home` jumps to the oldest retained line,
and `End` resumes live following. Scrollback stays anchored as new lines arrive;
when its anchor expires it advances to the oldest retained line.

`Tab`/`Shift-Tab` select the log, **DessPlay**, or **Rust (other crates)**
control. Each level control opens a dropdown with `Enter`; arrows select and
`Enter` applies. Choices are Startup, off, error, warn, info, debug, and trace.
DessPlay covers the workspace's client, core, and rendezvous targets. Rust
controls all remaining targets. Changes apply immediately to both the viewer
and daily files, for the **current session only**. Each scope's Startup choice
restores its original `RUST_LOG` filter, or `info` when none was supplied,
without changing the other scope. The effective startup filter is displayed.

Default (`info`) logging records each library cache miss's path, operation,
reason (no cached row, changed mtime, changed size, or both), and old/new
fingerprints. Playlist-add and file-resolution hashing report the same evidence,
including unavailable metadata. Nonempty scans record their trigger (startup,
periodic, roots changed, or requested), and library hashes log their start,
completion, or failure; failures are warnings and may retry on a later scan.
Unchanged cache hits remain quiet at the default level.

(why: [decisions](decisions.md#live-diagnostics-and-indexing-reasons-2026-09-05))

### The Waiting Below

`F4` or `/rogue` opens a local, single-player roguelike across the upper
two-thirds of the terminal, with recent party chat below. Closing restores
the previous modal or pane and preserves the chat draft; `F11` can cover and
restore the game. The watch party continues normally. Playing does not
change Ready, Away, or playback state.

Surviving an expedition is a victory, with or without the ember. The surface
stair always permits departure. The difficulty direction favors informed
early retreat; committed ember attempts should usually fail. These are
balance goals, not guaranteed outcomes or fixed win percentages.

Five generated floors contain rooms, looped routes, doors, water, rubble,
finite supplies, equipment, and optional treasuries. Early encounters are
sparse and separated from the entrance; later floors introduce more dangerous
creatures. Optional treasury guards are placed away from a traversable route
between the stairs. Dormant caverns are generated with the original floor.
An expedition has a 25% chance of one healing fountain, on floors two through
four. Explicitly activating it restores anatomy and physiological reserves,
including destroyed eyes or limbs, once.

Taking the ember on floor five requires `g`, with a warning about awakening
the dungeon; walking over it does not collect it. Taking it permanently
awakens all floors and cannot be reversed by dropping it. Each active floor
cycles through warnings, outbreaks, and lulls. Caverns breach to reveal
creatures, rat swarms emerge, and warned ceilings collapse. Rockfalls can
injure the explorer and enemies; blocked passages retain a physically
traversable route to the surface, including access through future cavern
breaches. Creatures and surviving hazards remain during lulls. Creature
counts and escalating wave intensity are bounded; spawned creatures supply
no renewable loot. Stair travel preserves each floor's changes and crisis
progress. Inactive floors freeze.

Actions advance an integer simulation clock. Healthy walking costs 100 time
units; a healthy sprint costs 50 per tile. Uppercase vi keys sprint one tile,
including diagonals, spending breath and making more noise. Sprinting never
bump-attacks. Diagonal movement, attacks, sight, and door access may pass one
blocked side, but cannot squeeze between two walls or closed doors. Creatures
use the same clearance rule. Walking never restores breath; waiting and resting can.
Equipment weight, injuries, terrain, and weapon recovery affect action costs.
Physiology, enemy commitments, and hazards use elapsed action time. Reading,
closing the modal, and reopening the client spend none.

Humanoids and animals share anatomical injury rules: flesh, bones, nerves,
eyes, brain, heart, and lungs can suffer lasting damage. Bleeding, pain,
impaired grip, limping, and reduced breathing capacity affect subsequent
choices. Destroyed anatomy and major structural damage do not heal through
ordinary care. Losing both eyes reduces current sight to one tile; previously
seen terrain remains remembered and nearby sounds still warn of danger.
Damaged limbs retain fallback movement and attacks while vital failure or
blood loss can kill.

Anatomical names follow the creature: rats have forelegs, forepaws, hind
legs, and hind paws. Combat narration identifies the attacker, its effective
weapon or natural action, and the struck region of the defender. Rats jump
up to bite upper-body regions and bite lower limbs directly. Deflections
are distinct from injuries; structural consequences name their owner.
Natural attacks and weaponless fallback attacks have matching windup text.
Unseen targets retain generic contact feedback. Narration consumes no RNG.

Wound details use words instead of tissue values, percentages, local bleeding
rates, sight radii, or breath capacities. Remaining flesh is scratched at
75–99% of the species maximum, wounded at 50–74%, badly wounded at 25–49%,
mangled below 25%, and destroyed at zero; full flesh adds no injury detail.
Severance is a separate permanent loss. Bone damage, fractures and splint
support, nerve damage or lost function, and damaged or destroyed individual
organs remain explicit, with sight, breathing, grip, and movement consequences.
Local bleeding is light at 1–4, ordinary at 5–14, and heavy at 15 or more.
These thresholds affect descriptions only. Separate blood, breath, pain,
total bleeding, nutrition, and supply counters remain numeric.

Knife, spear, and mace differ in reach, speed, exertion, and injury type.
One active weapon and one spare are carried, with armor for head, torso,
arms, hands, legs, and feet. Armor coverage, material, and weight affect
protection and exertion. A total carried weight of 28 or more adds 50 time
to movement. Equipment inspection shows current walking/sprinting time and
sprint breath cost. Supplies collect automatically; equipping and
swapping gear are explicit actions, with replaced equipment left available
on the ground. Moving toward a perceived creature within the active weapon's
usable reach attacks without advancing. With a spear, a movement key thrusts
across one empty tile; sprinting remains movement-only. Explicit directional
attacks remain available, including probing beyond sight. Rats bite and disengage,
pilgrims prepare calls that an injuring hit can interrupt, wardens commit
to marked heavy strikes, and cavern
brutes follow sound. Visible intentions reflect their actual saved schedules.

`r` starts automatic care, at most four steps per second and only after the
previous step has saved. Care prioritizes bleeding, fractures, useful food,
and attainable recovery. Linen controls bleeding and splints support broken
limbs; neither restores missing anatomy. The central recovery panel shows
treatment, condition, supplies remaining, and supplies spent. Input stops
future care without also making an accidental game move. Perceived danger,
new injury, environmental warnings, arrivals, covering or closing the modal,
storage failure, and exhausted recovery also stop it. Care never resumes
itself after reopening. Manual treatment remains optional.

Arrows, vi keys, or numpad digits move; `.`/`5` waits, `a` bandages, `e` eats,
and `<`/`>` uses stairs. `f` followed by a direction attacks using weapon
reach; `c` followed by a direction closes a door. `i` opens equipment,
`x` swaps weapons, `v` opens condition and optional treatment, and `p` opens
the scrollable journal. `?` opens the guide. Inspection is free; treatment
and equipment changes spend time. Pasted text never executes game actions.
After death or escape, `n` starts another expedition; a living expedition
cannot be replaced.

The journal retains 512 structured, time-stamped events. The ordinary view
shows recent events alongside perceived threats and condition. Terrain memory
stores what was last seen; unseen collapses and breaches do not silently
update it. The modal and standalone agent harness receive the same player
observation, without unseen creatures or unremembered terrain. Consecutive
identical recovery messages appear once while recovery keeps advancing.
Distinct treatments and combat events remain visible. The inventory separates
carried equipment from ground items with a blank line.

The map sidebar shows only injured regions, or “No wounds”, with wrapped
text and a blank line before perceived threats. Health and threats have
separate height budgets; when both need more room, threats receive up to
half the rows after the separator, and can use space unneeded by health.
Whole entries that do not fit are replaced by “More wounds: v” or an
omitted-threat count. The condition page retains all regions and scrolls by
wrapped display rows; treatment applies to the selected row's anatomical
region, including continuation rows and after resizing or a committed update.
Recovery uses the same bounded wound summary. Recent journal messages wrap
and retain the newest display rows. Existing saved journal text is preserved.

Playback & display settings offer Full, Reduced, and Off injury effects,
applied live and local to this client. Full uses brief red injury flashes
and restrained decorative title corruption; Reduced uses static injury
emphasis; Off disables both. Controls, condition, and journal remain legible.
The standalone agent harness omits cosmetic effects. Injury mechanics and
journal events are identical in every mode.

Score awards one point per discovered terrain cell and 100 per floor reached
beyond the first. Escaping adds 100, ten per gold brought home, and 10,000
for the ember. Kills are a reported statistic, not a score source. Endings
freeze the score and a deterministic account of the expedition; survivors
receive a line about their later life, influenced by their condition and
expedition. Death and escape publish a persisted chat report containing
outcome, deepest floor, kills, gold, turns, score, later-life account, and
expedition number.

Every action commits the complete expedition, including RNG state and action
schedules, before displaying its result. Saves are per local username and
never synced. A storage failure retains the last committed observation.
The local database v8 upgrade performs a one-time transactional deletion of
`roguelike_runs` and `roguelike_history`, including pending reports, for this
pre-release redesign. Settings, library and watch data, and published chat
remain intact. New saves use envelope version 2; subsequent corrupt or
unsupported saves are preserved and reported as errors. Ordinary sync resets
continue to leave the game and its local history intact.

When another interactive user becomes Present, including returning from Lost
or Departed, a persistent banner appears until `Enter` acknowledges it. The
banner survives covering modals and remains visible in inspection and ending
screens. Self and seeder arrivals are excluded. Ordinary presence narration
continues in the live chat strip.

The local save and pending report commit atomically. Reports retain their
original timestamp and text across retries and are acknowledged only after
the sync replica is saved. Offline reports use ordinary synchronization on
reconnect. Automatic reports do not clear Away or enter the public IRC bridge.

### Changelog

New features and fixes are surfaced in-app. `CHANGELOG.md` at the repo
root is **compiled into the binary** and grouped by **calendar day**:
`## YYYY-MM-DD` headers in strictly descending order, `- ` bullets with
an optional one-word `Category: ` prefix (rendered dim), continuation
lines indented two spaces. The format is validated by a test
(`changelog::tests::embedded_changelog_parses`); at runtime a bad file
degrades to an empty changelog
(why: [decisions](decisions.md#changelog-is-compiled-in-and-day-grouped)).

At startup, entries newer than the persisted **seen marker** open a
**"What's new" modal**. Scroll with `↑`/`↓`/`PgUp`/`PgDn`; `Enter` (the
visible `[ OK ]` button on its bottom row) or `Esc` dismisses; global
keys (including `F11` logs) still work, and other keys are swallowed
(why: [decisions](decisions.md#whats-new-modal-swallows-other-keys)).
Dismissing persists the marker; quitting without dismissing shows the
same entries again next launch. `/changelog` opens the full history any
time. The first run skips the modal and records everything as seen.

The marker is the local `changelog_seen` settings key,
`YYYY-MM-DD:count` — the count of entries seen on the newest seen day,
so entries appended to a day the user already saw are still surfaced
later. It is **not** a field of the typed `Settings` struct
(why: [decisions](decisions.md#changelog-seen-marker-lives-outside-the-settings-struct)).
Purely local, never synced; seeders (headless, no settings) are
unaffected.

**Workflow rule:** every user-visible change adds a `CHANGELOG.md` entry
under today's date at commit time, worded for the player experience, not
the implementation (see CLAUDE.md).

### Houseguest

When the client has been **fully idle** for the configured delay, a
stick-figure Osaka (*Azumanga Daioh*) visits the terminal: she walks the
pane borders, climbs vertical borders, hops off ledge ends, peers over
edges, spaces out, and blinks. The full plan (tidying, furniture,
routine, cameos) is [the proposal](proposals/2026-09-28-houseguest.md);
this section states what is built.

- **Idle** means, continuously for the delay: nothing playing (the
  video actually running — intent Playing, a now-playing file, and
  nobody blocking; a ready mark or a press of play that's still waiting
  on someone doesn't count), no modal, layout tools, or
  hashing/Nyaa-import overlay, no held chat selection, no local input,
  and no new chat or IRC line. For a **resident** (below) playback and
  a held chat selection don't count against it. The terminal must be at
  least 60×18. Her routine (below) decides what the open gate shows: at
  school, her empty home; at night, her already in bed.
- She is a **visual overlay only**, painted over each finished frame; she
  never changes app state
  (why: [decisions](decisions.md#houseguest-is-a-post-render-overlay-2026-09-28)).
- She **never covers** the chat input line and its frame, the Player
  Status block, the keybinding bar, or inline images (plus one cell of
  margin); never writes a protocol-image cell; and never leaves half of
  a wide glyph on screen. A wide glyph straddling the edge of a
  protected area is protected whole.
- **Terrain is read from the rendered frame**: a run of horizontal
  box-drawing glyphs is a floor wherever four rows of open cells sit
  above it; vertical borders let her climb between floors; a ledge's
  real end lets her drop to the floor below; she clambers over a
  divider to a floor on its far side that shares no standing spot with
  hers (climbing at her floor's end, then stepping across at most a
  body's width); and from a floor reaching a screen edge she steps out
  and, a few seconds later, walks back in off another such floor
  (why: [decisions](decisions.md#houseguest-terrain-comes-from-the-rendered-frame-2026-09-28)).
- **A door in space** is her way out when there's no other: when what
  she wants is on a floor no route reaches, or her floor has no way off,
  a pink door appears in her box, she steps through, and it opens
  again wherever she's going (a floor where she fits) and she steps out,
  one time in three saying a door line ("Where was I?", "Huh? How'd I
  get here?", "...What was I doin'?", "I forgot what I forgot.",
  "Handy, these doors."; the rest she comes through quietly). A door in
  space stays within her box, so it covers nothing of the terrain;
  what it ignores is the terrain in between (her external door, which
  she goes out by to school, is placed apart: see *Away at school*)
  (why: [decisions](decisions.md#houseguest-has-a-door-in-space-2026-09-28)).
- **Local key, mouse, or paste input** ends a visit (unless she's
  resident) with a ~3.75 s dissolve: a startled face, a goodbye smile,
  then per-column "rain" rippling out from her, each cell cycling
  spoiler-scramble-class noise
  (`spoiler::rain_glyph`) before settling to the real UI. Every cell has
  settled by 3.6 s and the overlay is gone at 3.75 s; a cell the real UI
  changed since the input shows the real UI at once, and a settled cell
  never shows noise again. Asleep for the night (or up in it), the
  startled face is a sleepy blink.
- A **chat or IRC line** from anyone does not end a visit: in a still
  act she looks up where she is (below); otherwise she stops, turns
  toward the chat pane with a `!` then a `?`, and keeps watching
  until chat has been quiet for 5 s (a second past her 4 s look; each
  line renews it), then carries on
  (why: [decisions](decisions.md#line-art-osaka-passes-text-and-watches-chat-briefly-2026-09-30),
  [5 s](decisions.md#a-chat-lines-watch-is-5-s-2026-10-06)).
  **In a still act she looks up where she is**: sitting, lying or
  gazing on the floor, spacing out, or at a piece she rests at
  (lounging, napping, a day's sleep, homework, watching TV, reading,
  looking out of the window). Her act runs on, its time and what it
  eases her by unchanged: in its own pose she turns to the chat (lying
  down she doesn't turn over, and at her desk, a sill or a strip she
  borrowed she keeps facing it), `!` (a frame, 1.4 s) then `?` (to
  4 s), then watches plain-faced until her watch is over and a frame
  past her `?` at least, so none of them comes and goes inside a frame
  (why: [decisions](decisions.md#in-a-still-act-she-looks-up-where-she-is-2026-10-06)),
  her act's own bubble hidden meanwhile (what she's saying shows
  over it, as over any look), and is at it as before (at a piece,
  turned back to it). What her act's script said under the look (a
  riddle's question and answer) she says once the look is over, line
  by line, or as the act ends if it ends first. A line as she says
  what's wrong with her home doesn't cut that short: her look waits
  until she has said it. Dozing (lying back, napping, asleep by day,
  nodding off over her homework), a line only makes her stir as at
  night ("Mm?", a blink, turning over a moment) and doze on; a stir
  isn't a look, so no watch follows it; and nodding off under a look
  ends it. If the act ends while she watches, she stands and watches
  the rest. Walking, pulling, chores (unpacking, crumpling, a snack,
  petting the cat), her mischief, making, moving a piece, exercise,
  standing about, Setsubun's beans, dashing home for something she
  forgot, and anything over text she stops as before
  (why: [decisions](decisions.md#in-a-still-act-she-looks-up-where-she-is-2026-10-06)).
  **Two more cases.** Asleep for the night, a line only makes her stir
  and sleep on (see *Her night*)
  (why: [decisions](decisions.md#chat-at-night-makes-her-stir-not-wake-2026-10-04)).
  The other is the sata andagi after a snack (see Using her
  furniture): a line that asks her something (it ends in `?`, trailing
  whitespace aside; of each source whose count rose, chat or IRC, its
  newest line does) gets "Sata andagi." said toward the chat, beaming,
  and she plays on, turned to the chat for the rest of it (it isn't
  shortened); her watch runs from the line, so she watches the chat
  after it only if it ended within 5 s of the line. Any
  other line then, or any line during the snack itself, stops her as
  usual
  (why: [decisions](decisions.md#she-answers-a-question-with-a-sata-andagi-2026-10-03)).
  On a pole or in the air (climbing, clambering over a divider,
  falling), she finishes getting onto a floor first; in a door or out
  of the room, she comes back first.
  Where her image hides text (see Line art), she doesn't stop: the
  chat still interrupts what she was at, but she goes on to somewhere
  calm first
  (why: [decisions](decisions.md#a-chat-line-over-text-doesnt-stop-her-there-2026-10-03)).
  In each of these the watch still runs from the line: she watches
  once she has landed, come back or reached the calm spot only if
  that's within 5 s of it, and otherwise lets the line go without
  turning to it
  (why: [5 s](decisions.md#a-chat-lines-watch-is-5-s-2026-10-06)).
- The **newest chat or IRC message** is never touched: its painted text
  is part of the protected set.
- **Moving text.** She keeps a text layer of glyphs she has moved and
  the holes they left. Every frame, before anything of hers is painted,
  each moved glyph is dropped if its source no longer shows what she took
  or its target stopped being free (a free cell is blank, or a hole
  another moved glyph left); dropping repeats until stable. Wide glyphs
  move whole. At most 60 glyphs. Text she moved goes back if her shelf's run
  (shown or not) comes to where it sits, as on a resize. Her body never stands over moved text or
  holes. The goodbye rain re-knits holes and moved glyphs back to the
  real text; a moved wide glyph rains as one brick with the cell after
  it (whatever it covered there, a hole included), shows whole or not
  at all, and settles at once if the real UI changes under either half
  (why: [decisions](decisions.md#a-moved-wide-glyph-rains-whole-2026-10-07)).
- **Activities** keep her busy on the spot: sitting hugging her knees,
  lying on her back (dozing, "zzz") or stomach (feet kicking, "~"),
  jumping jacks ("1, 2!"), toe touches, a big stretch ("nnn~"), gazing up
  at something ("ooh" for its first 3 s, then quietly). Standing still facing the viewer is short and rare; watching the
  chat on her feet, she stands side-on facing it (from a still act she
  watches where she is).
- **Homework and a book on the floor** (phase 5c): with no desk standing
  in her room (a real one, boxed or not, or a paper desk she made;
  judged on the pieces shown, not on whether she can get to one's seat),
  she does her homework lying on the floor: on her front writing on a
  paper out in front of her, or one time in three on her back reading
  the set text held over her face; as long as at a desk, at its times
  (three times as likely at homework time, twice in exams and panic
  week), nodding off where her mood has her as at her desk (dots, then
  asleep: her head on her arms, or the book open over her eyes). It's a
  lesser thing than her own desk (base 6, as lying on her front is;
  homework at a desk is 8), answering *daydreams* 0.3 and *comfort*
  0.1 (on the floor). The first time one ends in a visit, the floor was
  hard on her back: she says "My back...", standing while it shows, and
  her back aches for the rest of the visit (her routine cutting it off
  first doesn't count). With no bookshelf standing, she reads lying on
  her back, the book held over her face, a page turning on the use
  frame (base 6; *fun* 0.5, *daydreams* 0.2; twice as likely on an
  evening before a day off); she may settle from it into a doze under
  the book, open over her eyes. Watching the TV from beside it (not
  from a sofa), she sits cross-legged
  (why: [decisions](decisions.md#homework-on-the-floor-and-the-paper-desk-2026-10-06)).
- **A borrowed line** (phase 5c, HG #72): wanting a read with no
  bookshelf standing, while a line in reach lends a strip (one ending
  beside her as for a pull, at least five glyphs long, with room in the
  text layer for the strip), she borrows one a third of the time and
  reads on her back the rest (one whim decides, so she's offered the one
  or the other). She walks to the line (a line on her own floor if hers
  has one, whatever the levers; the chat a tenth as likely, as for any
  read), takes hold of it, and reels a strip off the end nearest her
  into her hands, hand over hand as for makeshift furniture (up to 6
  glyphs, leaving at least two). She sits right there beside the tear,
  facing it, reading the strip (as long as a read at a bookshelf,
  lingered as one), then slides it back the way it came, a cell a step,
  and the line is whole. She stays put from taking hold to letting go:
  the walk is her one set-off. Reading it she looks up at a chat line
  where she is, without turning from the tear; tearing it off or
  sliding it back, a line stops her.
  **She never leaves it torn:** text is out of its line only while she
  holds it; the moment she doesn't (cut short, her grip lost, someone at
  the keys while it's in the chat, moved on, the stage placing her),
  what of it is out goes back before the frame shows it, and she owes a
  glance at it for dropping it ("...never mind.", as for torn text she
  drops making a piece); nothing dropped once it's slid back, nothing
  owed. A goodbye, her room going, a resize or switching off take her
  text layer with the visit. Nothing of it is kept
  (why: [decisions](decisions.md#a-borrowed-line-to-read-2026-10-06)).
- **Her grip on text** (pulling a line, tearing text for a piece,
  borrowing a strip): from taking hold to letting go, the text is the
  text she took hold of. Bracing, the line must still read as she found
  it; once any of it has moved, every glyph of it must still be out of
  its line in her hands. If it changes or scrolls under her she loses
  her grip that frame and lets go: she never heaves, reels in, reads or
  slides back whatever took its place
  (why: [decisions](decisions.md#a-borrowed-line-to-read-2026-10-06)).
- **A slow blink** on a pose she holds with her eyes open (sitting,
  lounging, watching, reading, writing her homework, gazing or looking
  out; not standing, nor anything that moves, dozes, eats or busies her
  hands): 150 ms every 6–12 s of the act, each gap drawn from the whims
  of the decision that set it, never from either random stream or the
  wall clock. Standing still has its own quicker blink; spacing out, a
  vacant stare, has none. Never while she looks up at a chat line: a
  line come mid-blink ends it at once, and a blink begun under her look
  shows none of itself after. It changes only how she looks: it wakes
  the shell, but it is no event of hers.
- **Tidying**: when a line ends beside where her box could stand on a
  floor — against it or up to three blank cells off — at chest height
  (box rows 1–2), on either side of her, she may
  go and pull it — any pane: chat, Users, Playlist, The List. A "line" is
  a run of glyphs up to a border, a protected cell, or a gap of two blank
  cells, so table columns are independent. She makes for lines on other
  floors along the shortest route of links (climbs, drops). At the line:
  she faces it, braces, then heaves once per cycle
  (600 ms × (1 + glyphs/40)): first reeling in any slack until the line
  reaches her hands, then stepping away while the whole line follows into
  the space she left. She pulls it 2–7 cells past her hands or until she
  runs out of floor, then looks pleased ("hehe"). A line she has moved
  is never pulled again. If the text changes or scrolls under her (see
  *Her grip on text*) she lets go and stares. Her decisions and their reasons are logged at
  debug level (`RUST_LOG=dessplay::ui::houseguest=debug`, or F11's level).
- **Choosing what to do**: each decision scores what's on offer where she
  stands (stand, space out, sneeze, walk, travel, each activity, a pull or
  swap in reach) as base × fit × cooldown and picks at random, weighted,
  among the top four. Ten needs (0–1) set the fit, each rising from empty
  to full over its own time (before her mood scales it, below): *sleepy*
  rises over a visit (fifteen minutes), and a bed answers it best, a nap
  on a sofa well and a doze on the floor a little, so she dozes more as a
  visit goes on (on the floor only while comfort asks too: sleepiness
  alone loses there to spacing out); *restless* starts high, rises over
  five minutes, and moving answers it (wandering on her floor is base 9,
  travelling to another 7); *tidy* rises over 90 s while a line is on
  offer and a pull answers it; *mischief* rises over six minutes and a
  swap answers it; *hungry* rises over twenty minutes and a snack from her
  fridge answers it; *comfort* rises over eight minutes and sitting or
  lying on furniture answers it (a real piece fully, one she made 0.6 as
  well, the floor 0.1); *fun* rises over six minutes and the TV, a book,
  the cat, a parcel, a snack and a swap answer it, each wearing thin with
  use (its tolerance rises by 0.6 a whole use and wears off over ten
  minutes), so she varies what she enjoys; *daydreams* rise over ten
  minutes and spacing out, gazing, lying on her front and drifting off at
  her desk answer them; *nesting* rises only while a rule of her home she
  has felt is broken (see *The rules of her home*); *beauty* rises (over
  twenty minutes) only while she's in a plain room, on a strip where
  nothing pretty shows (decor on its shelf counts for the room below,
  while it shows: a shelf hidden by text is no prettier than none) (or
  on none), and no want answers it: resting
  (sitting, lying, gazing; not exercise) or using her things (not the
  chores of unpacking a parcel or crumpling text) in a pretty room eases
  it as she does them (by the share done, times the room's beauty up to 1;
  the plant and the poster are 1 each), and it turns the shopping channel
  to decor (below). Every want answers at least one need but standing (the
  filler) and sneezing (an accident). An offer's fit is 0.1 + Σ need² ×
  amount × 2 × how well its spot answers that need (and how fresh, for
  fun) — 0.5 for an offer no need wants, and never below 0.5 for a parcel
  or her part-time job, which she takes whatever she feels, or for spacing
  out, worth doing for its own sake. She arrives wide awake (sleepy 0),
  keen to move (restless 0.7), mischief and hunger at 0.2, nesting at 0,
  beauty at 0.3, the rest at 0.5: that's her afternoon. Her routine
  changes some of it (see *Her routine*). Restlessness, tidiness and
  mischief rise as slowly as they do, and wandering's and travelling's
  bases are 9 and 7, for her stillness (phase 5c; they were 90 s, 60 s and
  four minutes, 14 and 10) (why:
  [decisions](decisions.md#her-stillness-ships-2026-10-07)).
  **Her mood for the day** is drawn from her master seed and the game
  day (each visit's, without her clock): ordinary half the time, lazy
  and industrious a fifth each, dreamy a tenth. A second visit the same
  game day comes in the same mood with the same hello, and each morning
  brings a new one. What a day carries to its later visits (the
  beat-line budget, the rare draw, the night's Dream and snack, the meal
  lines) is kept while dessplay runs; a restart the same game day starts
  them afresh
  (why: [decisions](decisions.md#the-day-is-the-unit-2026-10-04)).
  A mood is how fast her needs rise: lazy, comfort ×2, sleepy ×1.5, restless ×0.4, tidy ×0.7; industrious, tidy ×1.6,
  restless ×1.5, comfort ×0.5, sleepy ×0.8, daydreams ×0.6, nesting
  ×1.6; dreamy,
  daydreams ×2.5, restless ×0.7. Her greeting hints at it: "Mm... lazy
  day.", "Okay! Let's tidy up!", "...hm? Oh, hello.". The stage's bar
  shows it.
  Repeating one of her last three choices multiplies by 0.4. A need is
  eased by how much she does of what she chose: an activity or a use by the share of its time she gets through
  before it ends or is interrupted, a pull by how far she pulls it (all
  of it when she runs out of floor), a swap once the letters swap;
  walking and travel as she sets off. The easing lands on her needs as
  they are at that moment (each brought up to it first), not as they
  were when she chose. A choice she never gets to eases
  nothing. Needs only weight choices: nothing is ever ruled out,
  and nothing bad happens when a need is high
  (why: [decisions](decisions.md#houseguest-chooses-by-needs-among-the-top-few-2026-09-28)).
  **Settling in**: a still act she chose that runs its course on calm
  floor may settle further where she is, without walking or turning, as
  often as her mood's odds: spacing out (musing, a riddle, her rare
  musing) or gazing, to sitting; sitting, to lying back or dozing where she sits (her head
  sinking onto her knees); lounging, to a nap from the same seat of the
  same sofa (when napping there is on offer); leaning on her window's
  sill, to sitting in front of it, then to dozing there or watching the
  clouds under it (see *Her window and wall clock*). Its odds: lazy 0.6,
  ordinary and dreamy 0.35, industrious 0.15; from sitting she dozes
  where she sits half the time. Lying back, a doze,
  watching the clouds and a nap are as far as it goes. Like a leftover or a heading it's a
  continuation of what she chose, not a new choice: it skips the roll,
  isn't one of her recent choices, and eases her as its own want
  (dozing where she sits as lying back does). It comes after her
  routine, a beat she owes, a heading and a piece she's moving or made.
  Reading on her back settles into a doze under the book (as lying back
  does, as far as it goes).
  Watching the chat as the act ran out, she settles first and watches on
  in her new pose (a doze, a nap included, wears no look: on a sofa she
  faces as its seat does), unless one of those is waiting: then she
  stands the watch out, and it comes next. Never after what she didn't
  choose (a glance at her clock, Setsubun, the moment after a swap, a
  trial sit), nor what was cut short. **Lingering**: her mood stretches
  the length she draws for a still act she chose (sitting, lying back,
  gazing, dozing where she sits, spacing out (her rare musing too),
  lounging, napping, a day's sleep, reading (on her back too, and the
  doze under the book, and a borrowed strip), looking out, watching TV (it holds a picture)); not
  exercise, lying on her front, chores, a snack, the cat, homework (on
  the floor too; her
  mood moves where it nods off instead), her night or a trial sit:
  lazy ×1.5, ordinary ×1, dreamy and industrious ×0.85, but an
  industrious watch (watching TV, flicking through the channels, the
  shopping channel) isn't shortened (×1). **A
  daydream** (a musing spacing-out) holds as many musings as her mood's
  whim says, the first as ever (or a riddle, which holds no more), each
  next a gap on while it lasts, waiting while she speaks or looks up at
  the chat; those that don't fit before it ends go unsaid; with none she
  only spaces out (lazy none to two, ordinary one to three, dreamy two
  to four, industrious none or one; spacing out lasts 10–28 s before
  her mood lingers over it). Her rare musing and a glance at her clock aren't
  musings of hers: they take a daydream's place at their own odds in
  every mood, a daydream of none included, and hold no more. Her
  musings cool as any line does (ten minutes each, eight of them), so
  back-to-back daydreams use them up and say less. **Nearer spots**: a line to pull, letters to swap and text to make
  a piece of are on her own floor whenever it has any, the nearer
  likelier; a seat is likelier the nearer it is (another floor counts as
  40 columns more), and none is ruled out; where she wanders has no
  weight. Her homework nods off a third of the way in lazy, five sixths
  industrious, halfway otherwise. These values are the stillness band's
  tuning (phase 5c step 8c)
  (why: [decisions](decisions.md#her-stillness-levers-settling-in-lingering-daydreams-nearer-spots-2026-10-06)).
  **The stillness band** is an aim the tuning holds her to (phase 5c),
  read on a fed afternoon: her moving in sight as a share of her time in
  sight, and her set-offs (each start of a walk, a hop or a door) a
  minute in sight, by her mood, the same in every room, quiet or with
  chat: lazy 5–17% and at most 1.5 set-offs a minute, ordinary and
  dreamy 8–26% and 2.25, industrious 12–31% and 3, but for the floors of
  a bare room that keeps her things close (her made pieces, the lines on
  her own floor), lazy 4, ordinary and dreamy 6, industrious 9; and in
  each room, industrious moves at least 1.6× as much as lazy. Walking to a job
  counts as moving; exercise in place and kicking her feet count as
  still; time out of sight (away, a door's hidden beats, her shift)
  counts as neither. Met in every room and mood but two, shipped short
  by the user's word: the bare stage's industrious afternoon with chat
  (8.6% at full strength against its floor of 9) and its spread (1.38),
  her moods reading alike there
  (why: [decisions](decisions.md#her-stillness-band-per-mood-caps-2026-10-06)).
  Something is on offer only when there's a way to do it from where she
  stands (a method that binds: a spot on her floor, a way off it, a
  piece, text in reach), and she does it the way that bound.
  **Heading for another floor**: she keeps in mind what she's making
  for and finds it again by what it is — a piece by what she'd use it
  for, text by its glyphs in the same columns, on its row or up to four
  rows above (chat scrolls up). Each hop she lands from carries on to
  the next without choosing anew. Interrupted on the way (a chat line,
  a startle), she chooses again afterwards, and it's on offer as she set
  off for it and three times as likely; if she chooses something else,
  or it's gone, she lets it go. A piece she made this visit is the
  exception: on her way to it, even after an interruption, it's the
  same trip, not a fresh choice
  (why: [decisions](decisions.md#her-mind-is-a-table-and-a-heading-2026-10-02)).
  **Nothing she loses goes unremarked**: a piece she made, gone before
  she used it ("...my sofa." / "...my bed." / "...my desk."); text she was tearing
  off, put back ("...never mind." one time in four); where she was
  heading, gone or given up for something else; a piece she let be
  after her tries ("Nah." one time in two). Each owes a beat: a glance
  toward it (0.9 s), with its line if any, played once the reflexes let
  her (an errand, watching chat) and before anything else she'd choose;
  an interrupted beat stays owed, and she owes three at most (the
  oldest goes). Going back to a piece she made after an interruption,
  she says "Ah, right!" one time in three.
  **Many of her lines come from pools** (beat lines, door lines,
  musings, riddles), each pool's rolls its own. No pooled line is said
  again within ten minutes of being said, whichever pool it's from; a
  line counts as said whether or not its bubble found room to show,
  except one spoken over in the same instant it's said (another line,
  or the stage putting her somewhere), which never could show: it isn't
  said, and doesn't cool. Her fixed lines (a greeting, "...I'm OK.",
  "Ow!", "Hold 'em by the ends!", "Sata andagi." and the like) are no
  pool's and have no cooldown of their own. A game day (a visit, without
  her clock) has eight beat lines at most, across its visits; the
  other pools have no budget (their chances pace them). No splice (the
  chopsticks, the sata andagi) plays again within ten minutes, nor does
  channel surfing; a riddle is paced by its pool's chance and its
  question's cooldown, the shopping channel by the visits it's due on,
  and the lamp's moment as she settles comes with every sleep in her bed
  (why: [decisions](decisions.md#many-of-her-lines-come-from-pools-and-only-beats-have-a-budget-2026-10-03)).
- **Bubbles and speech**: her bubbles are text in the first of several
  spots around her head, wherever the pose puts it (lying down, it's on
  the floor at one end) — up and to the side it's nearer (the side she
  faces when centred), the other side, centred above, beside her head,
  two rows up — never inside her box, and whose cells are all blank and
  open; with no such spot the bubble isn't shown. Things she *says*
  (≤ 24 characters, ASCII and a few narrow marks, `… ♪ — – ’ ‘ “ ” ·`,
  each one cell wide under the renderer's width, its non-CJK one: a
  bubble is drawn a character a cell; any other character is a compile
  error; why: [decisions](decisions.md#her-lines-may-use-a-few-narrow-marks-2026-10-07))
  show for 1.2 s + 60 ms per character, a frame (1.4 s) at least so a
  line never comes and goes inside one (a stir's turn lasts as long as
  its murmur, and ends with it if another line cuts it short), over her act's
  own bubble: a greeting on first finding her feet ("Nice to meet you.",
  the date's, or her mood's), "...I'm OK."
  after a hard landing (always on her entrance, else half the time), and
  on a third of her spacing-outs a musing ("I wish I were a bird."), or,
  one time in three when she isn't already saying something (it would
  hide the question), a riddle: the question, curious (3 s), her own
  answer at once, pleased ("Bread ya can't eat?" "A fryin' pan!"), then
  "hehe".
- **Mischief undoes itself on a schedule**, fixed when it's made and kept
  apart from whatever she is doing by then, so no interruption can
  strand it; a chat or IRC line arriving undoes all of it at once. One
  piece of mischief is outstanding at a time
  (why: [decisions](decisions.md#houseguest-mischief-undoes-itself-on-a-schedule-2026-09-28)).
  - **Letter swap**: at the end of a whole ASCII word of three or more
    letters beside her box or up to two blank cells off (chest height, the
    two pairs nearest her within reach), she trades two adjacent different letters (`sat` → `sta`),
    giggles ("hehe"), whistles innocently looking up ("~"), and swaps them
    back 7–14 s later. Words count as shown: the letters of a line she
    pulled trade where they now sit, and swapping back returns them there,
    not home
    (why: [decisions](decisions.md#houseguest-swaps-letters-where-they-are-shown-2026-09-28)).
  - **Sneeze**: "a..." then "chu!" — 2–4 glyphs beside her box (up to
    three cells out, on her box rows, never border lines) pop up a row and
    away from her, fall until something stops them (at most four rows),
    and after a moment ("...") she puts them back one every 400 ms. A
    put-back the frame refuses is retried a few times; the goodbye rain
    re-knits anything left.
- **Her part-time job**: once she has a home, on a day off (a weekend or
  a school holiday) from 10:00 to 17:00 of her clock, at most once a
  visit, she may go to work: through her door, as school is, never off
  a screen edge. She walks to where it stands (a hop or a door in space
  between floors on the way, as any walk; landing, she goes on to it),
  and with no door of hers anywhere, or no way to it, goes by a door in
  space where she stands, once she's out of any piece of hers (never in
  her bed or sofa; with nowhere clear of them, work can wait). Moved
  out of a focused pane on her way, the door in space she takes for it
  opens clear of her pieces too; with nowhere clear of them and the
  pane both, work can wait, and she's moved out of the pane by a door
  between floors (the visit goes on). Her room stands furnished while she's gone
  (one to three minutes, the door's gap); a chat or IRC line meanwhile
  doesn't fetch her (mischief is still undone at once). Her door's
  pane focused while she's out doesn't move it. She comes back out of
  it facing the room with a bundle of leeks cradled in her arms ("I'm
  home!"); moved out of a focused pane on her way, she goes to work by
  a door in space there and comes home by her door, or, while its pane
  is still focused, where she went. A trip to work that never got
  through her door (a startle, a chat line or the accordion on her way,
  however far she got) brings no homecoming, and she doesn't go on to
  it after; school beginning on her way sends her on
  out through it to school
  (why: [decisions](decisions.md#work-goes-out-by-her-door-2026-10-08)).
- **Getting furniture**: her TV is ordered for her and arrives on her
  second visit. After that, when she watches TV at least three visits
  after her last purchase, with nothing on order or still boxed, the
  shopping channel comes on (Chiyo-chichi) and she buys the next piece
  she lacks — sofa, bed, desk, lamp, bookshelf, fridge, cat bed, window,
  in that order, then decor (a potted plant, a poster, a gremlin
  figurine), but decor first while
  beauty is the most pressing of her needs (none higher), and last of
  all her shelf kit (phase 6a: kits after the furniture and the decor),
  sold only on a frame where a shelf could go up (*Strips and anchors*:
  where her shelf goes is chosen on the frame), and her gremlin only
  where a shelf of hers is up (or going up) or could go up on the frame
  (he wants up there: *The rules of her home*), asked only once the
  queue comes to one; one that can't be sold then holds up nothing after
  it. **Her wishlist** (phase 6a): a rule she has felt this visit that
  wants a kit she doesn't own (in its box or up) and hasn't ordered (she
  lets it be once she has: *The rules of her home*), still broken, puts
  that kit first, ahead of the furniture and decor she lacks, at the
  same cadence (her gremlin wanting up: her shelf kit), if it can be
  sold then (else the queue as ever); the first such rule in the order
  she felt them; forgotten with the visit, as what she felt is, and
  wished for again once she feels it again — the moment it comes on,
  whatever happens next. The channel's pitch for a wished shelf kit is
  "A shelf for the gremlin!". Her wall clock isn't sold: it's a gift (see
  *Her window and wall clock*). What she buys arrives on a later visit as a
  parcel ("A parcel!"), once she's up and in sight (not asleep or up in
  the night, not on a dash home, not between her doors, and after her
  "I'm home!"), pushed in through the **flap in her front door** when
  her door's space is kept (the flap, its lower half, rides up on the
  parcel as it slides out across the space, 650 ms in four beats, then
  shuts; the door stands shut for the flap's 800 ms, drawn over text as
  in her beats through it; in ASCII the door's open-flap rows, the
  parcel at its spot at once), to rest just past the space; only when
  her door's strip can't take it (the space yielding, no room) through
  a **flap** in a wall of one of her strips (below), a wall at the
  screen's edge first: the wall's line cells just above the floor show
  the flap swung in (`╱`/`╲`) for 800 ms (so too her door's wall while
  her door doesn't stand at it that frame). The parcel stands against
  that wall (through her door: just past its space), facing into the
  room, where the piece will stand. It waits while she goes through a
  door of hers or is out, while her box meets her door's space or the
  room her door stands in, or would within the flap's 800 ms on her way
  (a walk's next columns, a climb's or a clamber's end), judged on the
  space of the wall the parcel comes in by (her first parcel's chooses
  her door's wall) as well as where her door stands (it never slides
  through her or her slippers), and while she's held in an act (it
  comes as she walks, or as an act begins: its slide never breaks her
  stillness; the stage's parcel scene excepted, from its cue till its
  parcel has come)
  (why: [decisions](decisions.md#parcels-come-in-through-her-doors-flap-2026-10-10)).
  The pieces already on that strip
  make way (packed in order, the newcomer nearest the wall), but only
  where every one that shows still fits, the parcel's cells are blank
  and free, she can stand to unpack it and she'd fit to use it, each
  judged as any seat of hers (a floor under her, lines allowed), on the
  room as it would show with the box there, then with the piece out of
  it (the pieces that made way, and what she made that it leaves
  standing, where they'd be: in line art the image she'd be drawn in
  takes them in, as once it's there), never with the parcel or the
  piece in the chat pane or her door's space (as laid out there),
  pushing a piece that shows into either, nor where its coming would
  make her door's kept space yield; a window comes
  in first where she could look out of it. With no such wall it
  waits
  (why: [decisions](decisions.md#a-parcel-comes-only-when-shes-up-and-can-stand-to-unpack-it-2026-10-05),
  [decisions](decisions.md#where-she-unpacks-a-parcel-is-judged-with-it-there-2026-10-07),
  [decisions](decisions.md#a-window-comes-in-where-she-can-look-out-of-it-2026-10-05)).
  She unpacks it (her strongest wish while it's there) and it
  becomes the piece. A parcel stays boxed, across visits, until she
  finishes unpacking it. **Her shelf kit** (a flat pack: its unpack
  ends on "Which way's up?", not "ooh") is the one parcel not
  unpacked at once: it comes in as any does (its box judged with a seat
  to open it from, whatever the frame), but its seat is offered only
  while a shelf could go up on the frame, and opened it's no piece: it
  goes up on her wall as her shelf where one goes on the next frame (the
  pane she opened it in first), nothing of it up yet (she puts it up in
  stages: *Structures*), the kit gone; with nowhere for it by then the box stays
  shut, to be opened again once one could. While no shelf could go up
  the box waits in sight (and, boxed, keeps the channel off). A kit is
  never out of its box any other way: as read from her record, or given
  by the stage (her shelf instead, finished where one goes).
- **Structures** (phase 6a): what she puts up with the UI's own lines.
  Her shelf, opened from its kit, hangs where one goes on that frame
  (as high as fits: *Furniture*, below), chosen once and saved, never
  hung again elsewhere; a frame that can't hold it hides it, and what
  stands on it, whole, back when the frame holds it. She puts it up in
  two stages, the half nearer its wall (its bracket and half its run)
  and then the rest: the first straight after she opens the kit (her
  next decision that isn't a reflex, a line she owes waiting for it;
  let go for the night or school, it's a want like any), the
  next on a later game day; at most one stage a game day (unfed, one a
  visit), counted in her record, so a restart doesn't reset it. A stage
  is a want of its own (nesting, for its own sake), not one of her home
  acts (her mood doesn't bound it: the day's pace does), offered only
  while one is due and the frame would show the shelf with it up. She
  stands on its room's floor beside the half it puts up and reaches up
  for 6 s ("Up it goes..."); it's up once the paint takes it, by the
  same test (the shelf with it up written whole: its cells and margin
  blank and free, but what of it she has up already); till that paint,
  it isn't hers to choose again. Cut short, or with text come over it,
  nothing goes up (refused at the paint, she glances at where it would
  have gone), and she may try again while it's due. As a stage of a
  high shelf goes up, and as she sets a piece up on one, she hops (a
  beat, arms up), if she still stands back from it (not once she has
  set about something else); a low shelf is in her reach. After the hop
  (on a low shelf, at once) she's pleased with it a moment ("hehe",
  in place of her "There!" for a piece set up there) (why: [decisions](decisions.md#she-puts-up-a-shelf-a-stage-a-game-day-2026-10-11)).
- **Furniture** (phase 3): a sofa (9×3 cells), TV (6×4), bed (10×3),
  desk (7×3), floor lamp (3×4), bookshelf (5×4), fridge (4×4), cat
  bed (4×2) and window (4×2, hung on the wall), and, just for looks, a
  potted plant (3×3), a poster (4×2, hung), a wall clock (3×2, hung) and
  a gremlin figurine (2×2: a lavender-glazed imp on a wooden plinth,
  grinning; mirrored as he faces), and a shelf kit (5×2, only ever its
  box: *Getting furniture*),
  drawn in her style (outlined, soft fills) as line art, or as
  ASCII without graphics. She owns her furniture across visits; each
  kind is one row of a catalogue (name, footprint, drawing, ink, uses,
  where she sits in it, what it offers a room, comfort, beauty, and how
  high it hangs if it does). **Strips and
  anchors**: a strip is a floor her home stands on — a quiet pane's
  bottom border between its walls (Users, Playlist, or The List, never
  the chat) — or a shelf she has finished putting up there (its run,
  after the panes' floors; one hidden this frame is still a strip).
  Only small decor stands on a shelf (the plant, the clock and the
  gremlin, a clock there standing as a mantel clock), never a parcel, and only on the
  cells of it written this frame (the app's own `────` where a hidden
  shelf would be holds nothing up); she reaches it from the floor below,
  arms up. Only a repair puts a piece up there (centred on the run, or
  packed beside what's on it already); a delivery, a stage gift, her
  door's wall and pieces moving off a gone strip only ever take a pane's
  floor, and a shelf whose pane is gone hides what's on it, never moves
  it. Each piece stands on a strip at an anchor: a wall side and
  an offset of its near edge from that wall, which a resize keeps. A
  strip's pieces stand in anchor order (those from the left wall,
  nearest first, then those from the right, farthest first; of two
  level with one wall, the newer nearer it), each where its anchor puts
  it unless that collides, and then side by side, in order — so a
  resize never reorders them, and a resize and back puts each where it
  was. A piece shows only on unbroken line glyphs over blank cells,
  clear of protected cells, text she moved, other pieces, and her box;
  a piece whose cells aren't free is in the closet for that frame
  (hidden, still owned), and text never moves one. When a strip is
  gone or too small to hold its pieces, they move, together and in
  order, to the first other strip that holds them with its own pieces,
  every moved piece on free cells, none in the chat pane or another
  strip's door space (where they stand nor where they're laid out:
  a window hung by its share where a space yields counts), and stay
  there; with none, they're all in the closet. **No new piece in the
  chat pane**: nothing of hers is put there — no delivery, stage gift,
  repair, or piece moved off a strip, nor a piece any of them pushes
  along or hangs clear of it — nor in her door's space (kept or not).
  One check serves every placement, in both modes; unpacking is no
  placement. Her makeshift pieces are exempt from the chat half (they
  last one visit, like a carried prop, and in the bundled layout all
  text she could tear is chat text), never from her door's space
  (why: [decisions](decisions.md#makeshift-pieces-may-stand-in-the-chat-pane-2026-10-09)). A piece already standing in
  the chat (an older home, a layout whose panes overlap) is shown where
  it stands, until she moves it out (the felt rule below); turned where
  it stands is no new placement
  (why: [decisions](decisions.md#no-furniture-in-the-chat-pane-2026-10-08)).
  **The closet for the chat**: a piece standing in the chat pane that no
  room would take is hidden that frame (still in her home and her
  record, never moved; nothing about it is saved), and shows again, where
  it stands, as soon as a room would. A room takes it when its own strip
  has a place along it clear of the chat and her door's space, or it
  packs with another strip's pieces in its lane (anchored anywhere along
  it, the others sliding aside as they do for any piece), clear of both,
  pushing none of them newly into either, and leaving a kept door space
  room to be; the pieces in the chat are placed so in layout order, each
  with the places of those before it taken. A box is never hidden (it
  shows where it stands, for her to unpack). The same in a visit and
  while she's out, recomputed every frame; a change of what's hidden is
  logged. A hidden piece isn't judged in the chat (she can't see it),
  nor is a piece on a shelf (a shelf the chat comes to meet is hidden,
  with what's on it: neither the closet nor InChat weighs it, so no
  repair carries one down for the chat), and a hidden piece still keeps
  her door's spot off it (it may be back any frame)
  (why: [decisions](decisions.md#she-feels-her-door-blocked-and-a-piece-in-the-chat-on-sight-2026-10-09)).
  **Her door's space**: one wall of her strips is her external
  door's, saved with her home once she has a piece. It's chosen from the
  panes alone, among walls whose strip has her height clear over its
  floor and room for the space beside her (or beside the widest piece
  that stands there) and whose space misses the chat pane: a wall at
  the screen's edge first (the nook's own edge), then one of her pieces'
  strips, then one where the space would be kept (see below), then pane
  order, the right before the left. A home with no wall saved (none
  qualified yet) reads the same choice frame by frame, unsaved. It's
  chosen for her home as the frame lays it out: her pieces moved off a
  strip that's gone first, as with no door, then the wall chosen for
  them, then laid out with it, so choosing it never loses a piece
  (why: [decisions](decisions.md#her-door-has-its-own-space-at-the-screens-edge-2026-10-08)). It's
  chosen again only when her pieces move off its strip: her door goes
  with them, to the wall of the strip they move to (chosen as above
  among that strip's walls, else among all), and they're laid out the
  frame they move as they'll stay. Never for a resize, a frame too
  short, or the chat pane coming to meet it. A pane hidden while
  another strip can take her pieces is a move like any other: her
  pieces and her door go there, and stay when the pane shows again.
  Against that wall six
  columns by her height and the floor row are her door's: what stands
  on that strip packs beside them (an anchor from that wall counts from
  the space's inner edge), and what hangs keeps out of them, but the
  poster and the wall clock, which hang above; her window never hangs
  into them. A piece's share of the way along is always of the whole
  strip, between its walls. When keeping the space would cost the strip
  a piece (what stands there doesn't pack beside it, or a piece pushed
  along would leave a hung one nowhere to hang), it yields for that
  frame: the strip lays out as with no door. A delivery through her door's wall rests just past the
  space; its flap is in the wall itself
  (why: [decisions](decisions.md#her-door-has-its-own-space-at-the-screens-edge-2026-10-08)).
  **Wall pieces**: a piece that hangs (the poster,
  the window, the wall clock) hangs on its strip's wall, its bottom
  row 4 rows above the floor
  (above the tallest piece that stands, and her head), in a lane of its
  own: hung pieces stand in anchor order among themselves, by the same
  rules, and may hang over pieces that stand. The window hangs lower,
  its bottom row 2 rows above the floor (its sill at her chest, so she
  can lean on it), among the pieces that stand: it may hang with its
  corner behind a sofa (the sofa drawn in front of it, in line art one
  image with it, if nothing but blank cells or lines lies between
  them), so long as she could still lean on its sill from an end clear
  of the sofa, and over nothing else that stands (nor a sofa still in
  its box). One rule says which pieces may share cells (her window and
  a sofa covering its corner), both ways round: hung where something
  else stands, or wholly behind a sofa, the window hangs at the nearest
  place on its wall where it may, keeping its order, where she could
  lean on it from an end if there's any such place (else it's in the
  closet alone, as an older home's window, hung higher, over her TV,
  shows beside it, and one over her sofa with only its corner behind
  it); a piece that stands, delivered or moved, never comes under it,
  nor does a window come in over one, but for a sofa covering its
  corner, and no move of hers pushes it aside. Nothing is made where it
  would meet a piece of hers
  (why: [decisions](decisions.md#her-window-hangs-low-for-her-to-lean-on-2026-10-06)).
  Her shelf hangs above every hung piece where its pane allows, else
  low, just over her head (every pane tried high before any low: her
  gremlin's pane first, where he stands on its floor, then her living
  room, the pane her sofa stands in out of its box, then the pane she
  opens the kit in, then the panes in order; in a pane, a row with no
  text first, then a run touching no hung piece, the lowest rise, and
  the run nearest her gremlin in his pane, else the pane's middle); a low shelf blocks the wall lane under it
  (its run's columns and its margin's, from the top of the lane down to
  its row, whatever of it is up), and a piece that hangs there hangs at
  the nearest place beside it by the same rule, keeping its order (in
  the closet alone on a wall too crowded), so none meets or hides it; a
  delivery or a move is judged where the layout hangs what it pushes
  along beside the block; a high one changes no hung place
  (why: [decisions](decisions.md#a-shelf-hangs-as-high-as-fits-2026-10-10)). It needs no floor beneath
  it, and the wall never moves a room: a hung piece its wall doesn't
  hold (too low, or crowded: in anchor order, each that fits beside
  those before it hangs) is in the closet alone, while a strip too
  small for the pieces that stand on it takes those hung along (each
  where its share of the way along puts it there). A strip that's gone
  with only hung pieces moves them to the first other wall that holds
  them all on free cells, else they're in the closet. Boxed, it's a parcel
  on the floor; a delivery comes in only where both the parcel and the
  hung piece fit. **Rooms from contents**: her rooms are her panes'
  floors (a shelf is part of the room below, never a room of its own),
  and what each is comes from what's out of its box there (on its
  floor or its shelf), by the
  first row of a table it meets: a living room needs a screen and a
  seat and no bed; a bedroom a bed, and no screen or fridge; a study a
  desk; a kitchen a fridge, and no bed; anything else is a den. Pieces
  of any kind may share a strip. A new piece is only set down where she also
  fits on it. A placed piece and the floor beneath it (if it stands)
  are solid to text (nothing is moved onto it, and bubbles never go
  over it); she walks
  in front of it. In line art, the pieces her box overlaps are drawn in
  **one image with her**, back to front (the bed's quilt over her while
  she sleeps; the sofa's cushion in her arms while she naps), since two
  images would cut each other out. **Using her furniture**: she walks to
  a piece and sits on the sofa, naps on it hugging the cushion
  (something she does awake too, and more when she's sleepy, taking a
  little off), sleeps in bed (answers *sleepy* far
  better than a doze on a border or a nap), does homework at the desk (or
  at a paper desk she made, kneeling beside it: never the chopsticks there) (nodding
  off onto the paper halfway through; one time in three she splits a
  pair of disposable chopsticks first, cleanly, a twinkle and "hehe", or
  badly, crestfallen: "Hold 'em by the ends!", even odds), or watches the TV from beside
  it, cross-legged on the floor, or from a sofa that **faces** it (the two on one strip, 2–14
  cells between them, judged on the strip, so something splitting the
  floor between them doesn't matter; the sofa turned toward the TV,
  while the TV, seen from the front, may be turned either way; a
  makeshift sofa, on no strip and turned no way, faces a TV on its
  floor), turned towards it (one plain watch in five, with no shopping
  channel on, nothing about her home on her mind and not just trying
  the spot, she flicks through the channels: static, colour bars,
  static, a sunrise, "ooh", then her programme, pleased with herself);
  she reads beside her bookshelf, gets a snack from her fridge (it
  stands open as she looks in, then she eats a melon bread; one snack in
  four ends in a sata andagi: the fridge open a moment, she holds it up
  and names it, "Sata andagi.", four to six times, happier each time,
  then eats it), and on
  about half her visits Kamineko is asleep in the cat bed — she pets
  him, and he bites ("Ow!"). Her plant, or her gremlin, up on her shelf (phase 6a) is for
  gazing up at: standing on the floor of its room (only from there, never
  a climb for it) just beside it, a column or two past it but still under
  the shelf's run, facing it,
  she's pleased with it a moment ("hehe"), then gazes up at it, curious,
  20–45 s (a still use, lingered over as her mood lingers): about once a
  game day where it's up (as tuned with it over her living room; more
  where she spends more of her day on its floor), twice as likely the game day something new goes
  up there (a stage of her shelf, or a piece she sets on it) and the next.
  Up at her gremlin she may say one line after that moment ("Hi, little
  guy.", "You stay up there.", "Behave, okay?", "He's watchin' me...",
  one gaze in two, each cooling as her lines do); her plant gets the
  moment alone. **His tiny life**: one game day in twenty, drawn at the
  first moment that day she can't see him (never while she's awake and
  could see it): asleep for the night with her lamp off (the day her
  night began, so back in bed after her midnight snack it's the same
  night's day), or out by her door to school or to work; never as she
  says goodbye or on an errand (she's in sight). Her gremlin up on a
  finished shelf of hers turns round (his facing written at once), and
  her next gaze up at him opens puzzled ("?", then "Did you move...?")
  instead, noticed once that has shown (a gaze cut before leaves it
  hers to notice; setting him down herself sees to it too). Not her clock
  up there (a glance up tells her the time), and nothing on a floor. It's
  offered by where the piece stands, not by its kind: it asks no room of
  where a piece is set down, and no rule of her home is felt on it (why:
  [decisions](decisions.md#she-puts-up-a-shelf-a-stage-a-game-day-2026-10-11)). Her lamp is lit, and dark while she sleeps
  in her bed, from 2 s in (she settles with it on, blinking; trying the
  bed, it's dark at once). Through her night it stays dark from then
  until she wakes, whatever gets her up meanwhile, and it's off in her
  empty home. Each use is an offer to the brain while the piece is placed
  and she can get there and stay: her box, and the whole of the one
  image she and the pieces it overlaps are drawn in (the rectangle
  spanning them, above the floor), clear of text; if text comes up
  there while she's using it, she gets up. A new piece is only set
  down where she fits to use it. If the piece goes into the closet while she's using it,
  she's left blinking where it was. Her furniture shows only while she
  does, and the goodbye rain takes it along with her
  (why: [decisions](decisions.md#houseguest-furniture-is-pane-relative-and-leaves-with-her-2026-09-28)).
  **The TV holds a picture** (phase 5c D7): it's on only while she
  watches; static shows only as she switches it on (1.2 s, three of
  its 400 ms frames) and between channels as she flicks; then a drawn
  programme holds still to the end (the news, the weather, penguins, a
  cooking show), one drawn from her decision's whims as every watch
  begins, whatever it plays (so what she does never hangs on what the
  screen shows). On the shopping channel Chiyo-chichi bobs as he talks
  through his hook (its first two fifths), then holds still. In ASCII
  each programme is its own pair of screen glyphs. No act of hers that
  holds her place for over 30 s changes how she or her furniture looks
  faster than once a frame (1.4 s) after its first 10 s, but for five
  exemptions, each only its own change: her slow blink, the hook's bob,
  a look up at the chat (dozing, a stir at it: it comes when the line
  does, but holds a frame at least, as all she says does), the film's
  fresh still once a minute (below),
  and the world's clock (her wall clock's dial stepping each game
  quarter-hour and her window's sky at each change of the sky, dawn,
  day, dusk, evening and night, five a game day: not her doing, and
  slow and steady; only at a paint where her clock's reading changed,
  and only the dial's and the sky's own cells, which in ASCII include
  those round her glyphs in her box while she holds still). Exemptions
  combine: whatever else changes with the world's clock is judged by
  the others. An exempt change of hers that isn't periodic (a look up
  at the chat, a stir) still counts: whatever of hers changes next
  waits a frame from it; her blink, the hook's bob, the film's still
  and the world's clock count nothing. Steady periodic motion is not what draws the
  eye; a change is: so the hook bobs through the whole of its span,
  however long her mood lingers over the act (a lazy one's up to
  49 s). A bob of hers on the frame (her writing, her breathing asleep,
  a page turning) flips on its frame grid but a frame clear of the
  start and end of what bobs (its script's key, the idle act, or
  reading a borrowed strip): its first frame held until a frame after
  it starts, its last through the part of a frame before it ends, so a
  key ending at a share of the use (her homework nodding off) never
  comes within a frame of a flip. Where anything else of hers changes
  in place, off its grid (her look up at the chat beginning, moving on
  or ending; what she says, a stir's murmur too, coming, going or cut
  short; her act's end moving: a day's sleep become her night at
  bedtime, her wake time found afresh as her clock is read), the frame
  it shows then holds until the first flip on its grid a frame on, as
  from a start. A bob that could never flip so (under
  two frames, or two off the grid) is drawn as still poses instead:
  the lamp going off as she settles, the andagi's chewing then biting
  again, a frame each (why:
  [decisions](decisions.md#her-tv-holds-a-picture-2026-10-07)).
  **The film on her TV** (phase 5c D7): in line art, with a film loaded
  that this client holds (on disk and ready) and whose real video the
  player shows (never mpv's "you don't have this file" placeholder,
  which reuses the file's hash, nor the episode before while the next
  loads), her TV shows a still of it in place of her programme. The UI
  asks for one as she heads to watch (or to flick through the
  channels), and while she watches, again once a minute has passed
  since it last asked (a frame that failed counts; a question the
  player couldn't be asked, as it isn't showing that video yet, is
  asked again 5 s on); one question at a time, numbered, given up
  after 3 s, an answer to any other ignored, and one frame in the TV's
  slot at a time. A good still cuts in at the
  next paint, straight from the one before, with no static; a failed,
  black or flat frame keeps what she shows; a change of film, or the
  file no longer held, puts her programme back. Not the shopping
  channel or her first sunrise, which show their own. The still is the
  frame's centre at the glass's aspect, zoomed 1.3×, one levels stretch
  from its brightness (gain at most 3×), saturation ×1.3, no sheen,
  laid in the glass unmirrored whichever way the set faces. **The frame
  stays on this machine**: the player writes it to the TV's own private
  screenshot slot (never commentary's, whose frames go to Anthropic),
  it is read, treated and deleted in the process (the player writes it
  to a private 0700 temporary file, deleted once read), and never kept,
  logged or sent. She doesn't react to it, and nothing she does depends
  on it: her trace and her ASCII frames are the same with or without it
  (why: [decisions](decisions.md#the-film-on-her-tv-2026-10-07)).
- **Scripts and splices** (phase 5a): how a use looks (her pose and
  face, what she says, and what shows on her furniture: the TV's
  channel, the lamp, the fridge door, the cat biting) is its own
  script, a run of keys, each ending at a fixed time or at a share of
  the use's drawn length, so nothing new is drawn; a spacing-out may
  play one too (a riddle). She wakes as each key ends, so the next
  key's look, line and prop come on on time, as well as on the use's
  frame grid (what bobs moves on it), and on each of static's 400 ms
  frames while it shows (Chiyo-chichi's hook bobs at paint time). A use may be
  wrapped in a **splice**: a prelude before it (the chopsticks) or a
  coda after it (the sata andagi), a script of its own length rolled as
  the use starts: never round a trial, a prelude only while she isn't
  saying something (it would hide its first key), at most one of each,
  and each not again within ten minutes. **A splice never changes what
  it wraps**: the use itself (its keys, length, credit, events, and
  what the shopping channel sold her) is the same with or without it,
  timed from where the prelude ends, and only that is credited
  (interrupted in a prelude, nothing; in a coda, all of it). No splice
  wraps unpacking a parcel or crumpling text. Everything a script
  plays (its branch, the splices, the lines it says) is chosen when its
  act starts. The shopping channel's purchase is still made the moment
  the channel comes on
  (why: [decisions](decisions.md#vignettes-are-scripts-on-the-act-that-hosts-them-2026-10-03),
  [decisions](decisions.md#a-splice-never-changes-what-it-wraps-2026-10-03)).
- **The rules of her home** (phase 4): a table of how her pieces ought
  to stand. Her sofa faces her TV (as above); her lamp stands on one
  strip with her bed or her desk, at most 3 cells between them; her
  fridge, and her bookshelf, stand within a cell of a wall of their
  strip; her bed and her TV aren't in one room; a piece she hasn't
  settled doesn't spoil its room; nothing stands in her door's space
  (**DoorClear**, judged on the space her door's wall would have,
  kept or yielding, wherever the space can exist at all: never on a
  room too short or narrow for it); and nothing stands in the chat pane
  (**InChat**, but a piece no room would take: it's in the closet).
  Both are judged piece by piece, and felt on any use of the piece.
  And her gremlin stands up on a shelf (**High**, phase 6a: broken while
  he stands on a floor, out of his box; only a shelf mends it, so a
  repair of it is only ever a move up onto one, and with no finished
  shelf shown on the frame there's none to weigh). A piece **spoils** a room when what
  the room is without it forbids something it brings, by the rooms
  table's "no" columns: a bed in a living room or a kitchen, a TV or a
  fridge in a bedroom (a desk spoils nothing: a study forbids nothing,
  and a den is whatever's left). A delivery is unsettled until she sets it down
  herself; the stage's gifts are settled. Rules are **judged on where
  her pieces stand, not on what shows**: on their layout on their
  strips, so text closeting a piece neither breaks nor mends a rule. A
  rule applies only to pieces laid out and out of their boxes. **She
  feels a broken rule** while using a real piece it involves, for a use
  it's felt on (the sofa: sitting or napping on it; the lamp: sleeping
  or homework; the fridge: a snack; the bookshelf: reading; the bed and
  TV: sleeping; an unsettled piece: any use): she cranes round and says
  so ("Can't see the telly...", "Too dark in here...", "This wants a
  wall...", "Wobbly... needs a wall.", "Too noisy to sleep...", "Hm...
  not in here.") for two of the use's frames, from the first frame
  after anything she was saying (nothing else she says cuts it short).
  Once its two frames have passed with her still on the piece she has
  felt it (said, whether or not the bubble found room to show; a chat
  line, which she looks up at from the piece, doesn't hide it); a use
  cut short before then doesn't count. **She feels three on sight**,
  needing no use (a lamp, a plant): DoorClear once she has bumped into
  what fills her door's space, coming home out of her door where it
  stood aside for it (from school, a dash, work, the stage; never on
  the idle gate, and never for a fallback a short room, the chat, a
  focused pane or no wall forced), and InChat whenever she's in sight
  while a piece of hers stands in the chat; and High while she stands on
  the floor of her gremlin's room (his floor, her door's space in it
  too), but only where it means something: where a finished shelf of
  hers shows on the frame, or one could go up on it (not where the frame
  hides hers, nor on a frame no shelf could go up on, nor in another
  room), so what she feels is what her wishlist reads (*Getting
  furniture*); and **never once her shelf kit is ordered, till her shelf
  is up** (on order, in its box, or going up: it's coming, she has it in
  hand). Felt before the kit was ordered, she lets it be as it's
  ordered (or comes any other way): forgotten, its line unsaid, felt
  afresh once her shelf is finished and shown.
  Felt on sight, she says so
  ("Can't get to the door!", "People are talking here…", "It wants a
  shelf...", the last only in his room as the frame has it then, turned
  to face him where he stands then) only when her
  mood would have her put it right (judged when she'd say it, so one
  felt while she mends another is said after), at most once a game day
  per rule (once a visit while no routine reaches her), and only once
  she's quiet after her arrival line ("I'm home!", her hello): she
  stands until she is, then stands saying it for two frames, which a
  look at the chat and a parcel's "A parcel!" wait for; a line she owes
  in turn waits while her shelf kit's first stage is next or she's on
  her way to put a stage up
  (High: why: [decisions](decisions.md#the-gremlin-wants-up-high-2026-10-11)). **Each rule is felt once a visit**, the first broken
  one of a use, and forgotten when she leaves (nothing is kept). It
  doesn't draw on her beat lines. Watching the TV with a grievance due,
  she has her home on her mind instead of the shopping channel's
  advert, and buys nothing that time. *Nesting* rises (over three
  minutes) **only while a rule she has felt is still broken**, and stops
  once it's mended. What she sets right in a visit is capped by her
  mood: lazy nothing, ordinary or dreamy one thing, industrious three
  (why: [decisions](decisions.md#she-feels-whats-wrong-with-her-home-once-a-visit-2026-10-03)).
- **Putting her home right** (phase 4). **A satisfied rule never moves
  anything.** While a rule she has felt is still broken and her mood
  leaves her something to do about her home, she works out how she'd put
  it right (of the rules she felt, in the order she felt them, the
  first a move mends: one no move mends doesn't keep her from the next;
  one fix per felt rule), on the frame as it's painted: again whenever
  her home, the panes, those rules
  or the text she has moved changes, and at most once a second
  otherwise. A way is one of the rule's movable pieces (the sofa, then
  the TV; the lamp; the fridge or bookshelf; of a bed and TV in one
  room, one she hasn't settled first; a piece that doesn't belong) set
  down at a place on a strip (either way round only where the rule
  looks at which way it faces: the sofa; else as it is), where the rule holds, no
  rule that held is broken, no room that was something becomes a den
  (a room may become something else: a study becomes a living room
  when the sofa joins the TV that stands with a desk), no piece spoils
  a room it didn't (the moved piece the room it comes into, nor any
  other its own room as the moved piece comes or goes; and the moved
  piece, one she hasn't settled, not the room it's set down in), her
  door's space that was kept is kept (it neither yields nor goes for
  a piece too wide beside it), no piece that showed goes into the
  chat's closet (a piece leaving the closet for it is no rule newly
  broken), every strip that held its pieces still
  does, and it fits this frame (on blank free cells where she'd fit to
  use it; every other piece that showed still showing, clear of
  makeshift pieces). Cheapest first: a piece she hasn't settled goes to
  a room it completes, else one it doesn't spoil, else an empty strip,
  and is moved before a settled piece the same rule would move (but a
  turn where it stands is cheapest of all); then by the cells her
  pieces move, one for a turn. She weighs at most 2,000 ways. Keen on
  her home (*nesting*), she sets off to lift the piece: beside it on its
  floor she bends to it ("Hup!", under a second) and **it's in her
  pocket**: it shows nowhere (not drawn, not solid, no seats, not in her
  goodbye), and its place on its strip is kept for it (nothing moves
  into it, and nothing she makes or moves goes there). She carries it
  where it goes, on any floor as on any trip, and sets it down (under a
  second); the next paint takes it if the move still puts the rule
  right and fits (judged with the piece moved, so its own old place is
  free). Taken, it stands there, settled; she says "There!", nesting
  eases, it's her one thing about her home done (of her mood's cap),
  and she sits back down where she felt it was wrong (from a sofa now
  facing the TV, she watches). **The piece is hers, not her act's**: a
  chat line, a startle, an errand, being rained out of a focused pane
  through her door, or a resize, and she carries on with it after;
  until she has decided what else, she chooses nothing new. Text
  closeting the piece as she bends to lift it startles her off it, and
  she tries again. Interruptions cost her nothing; setting off for a
  step (to lift it, to set it down) that comes to nothing (no way there,
  or her walk ending short of it) is a try, and after three she lets the
  move go (she waits a couple of seconds between them). A move the frame
  no longer allows is made another way for the same piece if there is
  one, else she lets it go too. Let go, the piece is back where it
  stood, she glances back at it ("Oh well..."), and that rule stays as
  it is this visit: she doesn't set about it again, and it no longer
  makes her keen on her home. While the frame hasn't yet judged the step she's at, she
  waits a moment. A goodbye leaves the piece where it stood (her record
  changes only when it's set down and taken), and the stage putting her
  somewhere puts it back, unremarked
  (why: [decisions](decisions.md#she-puts-her-home-right-with-the-piece-in-her-pocket-2026-10-03)).
- **Trying a piece in a spot or two**: when the ways she worked out to
  put a rule right hold at least two spots for the cheapest way's piece,
  at its tier, within 4 cells of it (one way a spot: the same spot
  turned is no other), she keeps up to three of them, in an order her
  whim picks, and lifts the piece for the first. Set down there and
  taken (the rule holds), she says nothing yet: she sits back down on it
  for a moment (3.5–5 s) with a thoughtful "hmm..." (no shopping channel
  on that watch; it eases her by its share of a whole use), and at her
  next choice keeps it there with
  probability e^(−Δ/T): Δ how much dearer the spot is than the cheapest
  of them, in 4-cell units (0–1), T her restlessness (at least 0.05), so
  the cheapest she always keeps, and a calm Osaka is pickier than a
  restless one. Kept, she says "There!". Else she lifts it again
  ("Hup!") and carries it to the next spot that still puts the rule
  right with it moved from where it stands (judged on the frame then;
  spots that no longer do are skipped, and with none left it stays where
  it is: "There!"), past her mood's cap; the last she tries she keeps. However
  many spots, it's one thing about her home, counted (and nesting eased)
  when it's first taken. A lifted-again piece is carried as any other
  (interruptions, tries, being let go); let go, or at a goodbye, it
  stands where she last set it down. It is the only place she weighs a
  worse spot against a better one: everything else she does about her
  home takes the cheapest way
  (why: [decisions](decisions.md#she-tries-a-piece-in-a-spot-or-two-2026-10-03)).
- **Makeshift furniture**: wanting to sit on a sofa (or watch the TV
  from one), sleep in a bed or do her homework at a desk and having
  none, she makes one of text.
  At a line that ends beside her box at chest height (as for a pull),
  where the piece fits centred under her, she braces and tears off the
  end nearest her ("Rrrip!"): 5–10 glyphs, leaving at least two. Hand
  over hand she reels them in, a cell every 220 ms; each glyph vanishes
  into her hands as its near edge reaches the cell beside her box (a
  wide glyph's second half never enters it), leaving a hole in its line
  (the text layer keeps the holes, and they count towards its 60). With
  all of it in her hands, the heap appears under her and she crumples
  it into shape over 4–6 s ("scrunch...", "There!"), and goes straight
  to using it for what she made it for (any of the real piece's uses).
  Interrupted while reeling (a chat line, losing her grip
  when the text changes or scrolls under her, someone at the keys with
  the text in the chat), she lets it go and it all goes back. **What
  she made it for stays on the piece**: interrupted while crumpling it
  or on her way to use it (a chat line, being startled), she comes back
  to it, once nothing more pressing holds her (an errand, watching the
  chat), before choosing anything new — the nearest such piece first —
  until she has started using it. Each time she sets off for it, and
  each time she can't get to it, is a try; after three without
  progress (crumpling it into shape is progress) she lets it be, and
  it's offered like any other piece. A makeshift sofa is 7×3
  cells, a makeshift bed 7×2, a paper desk a low 4×2 cube she kneels
  beside to do her homework at (her box centred one column past its
  end, facing it; she bends over its middle to crumple it); each stands on a floor over blank cells
  like her real pieces (and is solid to text the same way), and is
  drawn as shreds of the alien glyphs her image derezzes text into, in
  the torn text's own colours (in ASCII, its own letters, jumbled, a
  wide letter as a narrow stand-in, one glyph a cell). Once
  in shape it's for whatever the real piece is: the sofa for sitting
  on, napping on and watching TV from; the bed, for sleeping in, under
  a blanket of shreds. A heap she let be is offered for finishing.
  It's never made in her door's space; it may be made in the chat
  pane, of the chat's text or any other
  (why: [decisions](decisions.md#makeshift-pieces-may-stand-in-the-chat-pane-2026-10-09)).
  It lasts for the visit, while every glyph torn
  for it is still torn off (its line unchanged, its pane not protected)
  and it still fits where she made it, clear of her real furniture and
  her door's space (one coming to meet it takes it; the chat pane
  coming to meet it doesn't, and neither InChat nor the closet ever
  judges it: it stands on no strip); a
  resize, or its pane gaining focus, takes it, and its text goes back
  (raining out of a focused pane). She makes at most one of each a
  visit and doesn't make a second while the first stands. **A real
  piece comes first**: when a real one of its kind is on offer for what
  she wants, she goes for the makeshift one (or makes one) only one
  time in twenty, and then that's where she goes. **While she owns no
  real piece of its kind** (none shown, boxed or not), what she'd make
  one for is three times as likely when making it is how she'd go about
  it; a paper desk (with no real desk standing) three times as likely
  again while her back aches from homework on the floor. Making one in the
  chat is a tenth as likely, like anything else there, and a sofa is
  five times as likely to be made where it would face her TV
  (why: [decisions](decisions.md#houseguest-makes-furniture-of-torn-off-text-2026-10-01),
  [decisions](decisions.md#homework-on-the-floor-and-the-paper-desk-2026-10-06)).
- **Her clock** (phase 5b): she has a game clock of her own, running
  six times faster than real time, only while dessplay is open, from
  her first meeting on (whatever the Visits setting; before it, it
  stands still). It starts at Monday 16:00, for a new home and for one
  she had before the clock, and never resyncs with the real time of
  day. One step of it counts at most ten real minutes (an hour of hers,
  and ten idle minutes toward her pity), so a suspend doesn't age her a
  day. Moving her out sets it back to
  Monday 16:00
  (why: [decisions](decisions.md#her-days-run-on-a-game-clock-2026-10-04),
  [decisions](decisions.md#her-clock-has-no-clamp-but-the-shells-ten-minute-step-2026-10-04)).
- **Her routine** runs on that clock, by a fixed table. A school day
  (Monday to Friday, not a holiday): up at 07:00 (morning: breakfast),
  out to school at 08:15 (school is 08:30 to 12:30), home at 12:45
  (afternoon: snack, sofa, TV), evening from 18:00 (dinner, TV). A day
  off (a weekend or a school holiday): up at 09:00 (a slow morning),
  afternoon from 12:45, evening from 18:00. A school night (an evening
  before a school day: Sunday to Thursday, outside holidays) is
  homework from 20:00 and bed at 22:30; any other evening runs on to bed
  at 23:30. A night is 75 to 105 real minutes. School holidays are by
  the real date: summer (Jul 20 to Aug 31), the year's end (Dec 25 to Jan 7) and spring (Mar
  25 to Apr 5). A game day takes its holiday flag from the real date the
  first time it's read, and keeps it all that game day; it isn't saved
  (why: [decisions](decisions.md#her-holiday-flag-is-held-for-the-game-day-2026-10-04)).
  Her mind sees only the part of the day, never the minute, and it
  nudges her, never forces: the afternoon doubles a snack and the sofa,
  the evening the TV, the evening before a day off a book, the morning a
  stretch, and gazing doubles from 17:00 to 05:00; homework is three
  times as likely in its own slot, where it lasts 2–4 min instead of
  37–75 s. Sleepy rises at 0.3× by day, 1× in the evening and 3× at
  homework and at night; hungry 2× at breakfast and dinner (her mood's
  rate and her day's together never above 4×). She arrives in the
  evening a little sleepy (0.3; 0.5 at homework time, 0.8 at night) and
  at mealtimes hungry (0.6). Only two changes cut into what she's doing:
  leaving for school and bedtime. They cut what she's resting at or
  working at, and a walk to it, at once and without a startle (a climb,
  a fall, a door or a poke finishes first); then she goes, whatever
  else she wanted. Every other change waits for her next choice.
- **Away at school**: at 08:15 on a school day she says "I'm off!" or
  "Off to school!" ("Late, late, late!" if it cut her breakfast short),
  once, as she sets off, and walks to her door where it stands this
  frame (getting up as after any use; climbing, hopping, or taking a
  door in space between floors as any walk does), and goes out through
  her pink door there; it then stands closed at her door's space (see
  *Her door's space*), until she comes back out of it. A boundary never
  cuts her walk to her door. Each step she follows where the frame
  stands it: her door moved (a resize, a focused pane over its spot),
  she walks on to where it stands now; at it, school over on her way (a
  dash's way out crossing 12:45), she stays in, silently. Her set-off
  line is said once per school time: once school's over, whatever cut
  her way short, the next school morning says it again. With no door
  anywhere, or no way to its spot, she goes out by a door in space
  where she stands, but only out of every piece of hers (she steps
  along her floor out of it first, and goes out there; with no room on
  her floor, she goes to the nearest floor that has some, a hop or a
  door in space between floors on the way, and goes out there; standing
  on no floor, she takes a door in space to the nearest room; with no
  room on any floor, she stays in for now, standing a moment, and her
  routine sends her again). Where she made for is judged again as she
  gets there. Her door gone while she's through it
  becomes a door in space where it stood, or, a piece of hers laid
  there, at the nearest place clear of her pieces (she with it). A door
  in space she goes out by is judged again each frame it's drawn in
  (going out, and coming in), and moves the same way if a piece of hers
  has been laid over it. With no room on any floor, going out she isn't
  out after all (she stays in, as above); out of sight or coming in, it
  stays where it stood. Any door of
  hers she's going through or coming in by follows the frame's door (a
  resize), in the very frame it's drawn in, but a focused pane never
  moves it; it stands where she does, so in every beat it's shown she
  moves with it (facing out going out, into the room coming in).
  Nothing is delivered on her way out (a parcel waits for her). The visit ends only once her door has closed
  behind her.
  In its space her door is drawn side-on in the wall: shut, it is two
  columns (the wall's own and one before it), turned toward the room,
  its parcel flap in its lower half. She goes through it at her walking
  pace, a column a step, cut at the wall's line with the door's front
  post in front of her; coming in, she holds side-on facing the room
  until it has shut, and turns to you only as she says she's home. The
  doorway shows the window's sky at her time of day (a day sky when her
  clock isn't fed to her). It shows, shut, from the moment she sets off
  for it (her line, or any walk or heading to it to go out) and, once
  shown, stays while she's in its space: it never appears or goes beside
  her, but for text: over pane text, apart from her beats through it,
  it goes once it has stood there 4 s, even beside her (below). While
  she's out through it (school, a dash's or work's gap), her slippers
  stand before it and a card hangs on its knob; they go as it opens. Its
  own two columns stand over pane text for as long as she's out; her
  slippers stand only on blank cells and lines (else they aren't drawn).
  In line art, when her door rains out (an errand, her empty home, a
  goodbye), the slippers go with its image as the rain begins; only the
  door's own columns rain (why: [decisions](decisions.md#her-door-is-drawn-side-on-2026-10-08),
  accepted at the batch's end, open to the user).
  Walking to it or away from it, it stands over text only in passing
  (4 s), then hides there until her beats through it begin. Any cell of
  it in a pane in use hides all of it (she still steps through its
  doorway, cut short of the wall). A goodbye as she steps through it has
  her jump out of the doorway to wave at her spot, the door behind her
  as it stood. At a fallback spot (face-on) there's no cue: the shut
  door stands while she's out, through a work gap too, facing out the
  one way its spot does throughout (it never turns with her)
  (why: [decisions](decisions.md#her-door-is-drawn-side-on-2026-10-08)).
  Her home stands empty meanwhile: her pieces, the lamp and TV off, the
  cat as he'll be when she's back, her door. It shows when a visit would
  (the idle gate open, or a resident) and goes as one does: a visitor's
  input or an overlay rains it out (nobody in it to wave), switching
  visits off or too small a terminal removes it at once, and a chat line
  changes nothing. With no furniture there's nothing to show. Where
  her door stands is worked out each frame from her home and the
  frame, never from where she went out: in its space (side-on, in its
  wall) when the space is kept and free (nothing she made in it,
  clear of the chat pane, its wall and floor drawn as lines, nothing in
  it protected); else at the nearest floor spot where her box meets
  none of her pieces, clear of the chat pane and of protected cells,
  never straddling a pane's border (a
  spot it stood at stays while it still fits, so it never hops); else
  nowhere. Text never moves it nor hides it: it stands over pane text;
  only a protected pane (one in use) hides it, and it's back when the
  pane's left alone. At 12:45 she comes home out of that door ("I'm
  home!" or "Tadaima!"), counted as a visit but in the morning's mood,
  with no hello, if the client is open to her then (a resident, or the
  idle gate open). A key or a chat line doesn't call her return off;
  the gate closing (playback, an overlay, visits off) does, and then she
  arrives later through the idle gate as usual. Her empty home stands
  until she's in; if she doesn't come in after all (the client busy as
  school ends, her return or a dash called off, nowhere for her door),
  it rains out like a visitor's key would rain it, and only visits
  switched off, her moving out or her room gone remove it at once
  (why: [decisions](decisions.md#her-empty-home-rains-out-whenever-she-doesnt-come-in-2026-10-07)).
  With no home she still
  comes home by a door, at the wall the same choice picks, unsaved; with
  no door anywhere, by a door in space outside the chat pane and clear
  of her pieces: somewhere calm if there's such a spot, else anywhere
  clear. Started in school hours, the client shows her
  empty home once the gate opens. Everything of hers that comes and goes
  by her routine or work uses her door, never a screen edge
  (why: [decisions](decisions.md#away-at-school-ends-the-visit-at-her-door-2026-10-04)).
- **Dashes home**: one school day in three, at a minute between 08:25
  and 12:35 fixed by her home and the day, she dashes home through her
  door: to her fridge for her lunch (the fridge open, "Forgot my
  lunch!"), or with no fridge, "Forgot somethin'..." then "...what was
  it?"; then straight back out by her door. A dash isn't a visit (not
  counted, no hello, no parcel). It comes only if the client is open to
  her at that minute (as her return asks), and only when her clock runs
  across that minute: started or restarted after it, there's none that
  day. A visitor busy with a video or a held selection doesn't send her
  off mid-dash; a key or an overlay does. Stopped on her way to the
  fridge (a chat line), she still has her lunch
  (why: [decisions](decisions.md#at-school-or-asleep-she-still-comes-by-her-door-2026-10-04)).
- **Her night**: at bedtime she goes to bed: her bed, else her sofa,
  else a bed or sofa she makes of text, else the floor where she is.
  Her night is one act until her wake time, whatever she sleeps on, and
  the lamp, off as she settles ("Night-night..."), stays off till she
  wakes
  (why: [decisions](decisions.md#her-night-is-one-act-and-her-lamp-stays-off-2026-10-04)).
  A visit that begins at night finds her already tucked in (her bed,
  else her sofa; with neither she arrives as usual and goes to bed), and
  her hello waits for the morning. A chat line makes her stir ("mm...",
  a blink, turning over) and sleep on
  (why: [decisions](decisions.md#chat-at-night-makes-her-stir-not-wake-2026-10-04)).
  Every 6–10 minutes she talks in her sleep ("Mm... melon bread...";
  in her last game hour, "...five more minutes"), a pool with no budget.
  With a fridge, one night in four, at a minute between 00:30 and 05:30
  fixed by her home and the night, she gets up in the dark for a
  midnight snack, then goes back to bed; stopped on the way (a chat
  line), she still has it. Asleep, sleepy doesn't rise and her other
  needs rise at a quarter of the rate. What's once a night (the Dream,
  the snack) is once a night across visits. At her wake time she gets
  up beside her bed with a stretch and a good morning in the new day's
  mood ("Mornin'.", "Mornin'... lazy day.", "Mornin'! Let's tidy!",
  "...mm? Mornin'..."). That begins a new game day without a visit: a
  new mood, a new budget of beat lines, her job open again, the day's
  rare draw, her needs at the morning's levels. Up at her wake time
  anyway (a visit begun just before it), the new day begins at her next
  choice.
- **The real date**: she knows the real date (from 09:00 to 09:00),
  never the real time. Some dates owe her something, once a day: Jan 1,
  "Happy New Year!" and then the first sunrise on her TV if she can get
  to it ("Ooh... first sunrise."); Jan 2–3, "Happy New Year!"; Feb 3,
  Setsubun, beans thrown on the spot ("Oni wa soto!", then "Fuku wa
  uchi!"); Apr 8, "It's my debut day!"; Jul 7, "Wrote my wish.
  Secret!"; Sep 30, "We graduated, huh..."; Oct 31, "Trick or treat!";
  Dec 24–25, "Merry Christmas!"; Dec 31, "Year's almost over...". At
  most one a day, the narrowest date winning. A greeting takes the place
  of her mood's hello; after "I'm home!" (or "...I'm OK.") it's the first
  thing she says once she's quiet; tucked in, it waits for her wake
  ("Mornin'." first); on screen as the date changes, she says it as she
  spaces out. It's delivered only once it shows (its bubble drawn, or
  its script playing), and the date is saved then; a greeting that finds
  no room three times in a visit waits for her next visit. Seasons tint
  what she does, and stack: exam season (Jan 20 to Mar 10) doubles
  homework and has her split chopsticks before every bit of it (still
  ten minutes apart); hay fever (Mar 1 to Apr 30) triples sneezing;
  December brings musings ("Rudolph's nose... why?"); the New Year (Jan
  1–3) a dream in her sleep-talk ("Pigtails... flying..."); summer's last
  week (Aug 25–31) doubles homework, with "Homework! Homework!". With no
  date, none of this, and no holidays
  (why: [decisions](decisions.md#her-calendars-day-starts-at-0900-2026-10-04)).
- **Time-of-day lines**: "Breakfast!" or "Dinner time~" with the first
  snack of a morning or an evening (once per morning or evening across
  visits), "No school today!" on getting up on a day off (once she's
  quiet), "Night-night..." as the lamp goes off for the night, and the
  pooled "I'm off!" / "Off to school!" and "I'm home!" / "Tadaima!"
  (why: [decisions](decisions.md#the-day-is-the-unit-2026-10-04)).
- **Rare things, and pity**: each of her scripts has a rarity: common,
  uncommon, rare or legendary. Common and uncommon ones play by their
  own chances. Rare and legendary ones play only when open, which a draw
  decides once a game day (a visit, without her clock), from the day's
  seed: each tier rolls once; the rare things she has shown you are
  open if it passes the tier's base chance (rare 0.15, legendary 0.02);
  and at most one she hasn't is new that day, if the roll passes the
  base chance plus her pity, which rises in a straight line to certain
  after 6 idle hours (legendary 40) without anything new of that tier.
  Pity only chooses something unseen: what she has shown rolls the base
  chance alone, and with nothing unseen left there's none. The new one
  is chosen evenly among those that can happen in the part of her day
  the draw is for (a visit's: the slot it begins in and the next;
  waking: the whole day, unless a visit begun after midnight already
  drew it, and then the night and morning only). Pity counts real minutes with the idle gate
  open, her there or not, asleep included; Visits off pauses it. A rare
  thing is shown when its first key plays with her in sight: then it's
  saved as seen, and its tier's pity starts again. The day's draw is
  kept in memory, so a restart the same game day draws it again. The
  rare things: the Dream (asleep, 30 game minutes after she first lies
  down for the night: "Hello everynyan...", "Fine sankyu...", "Oh my
  gah!", each 4.2 s, three of her breathing's frames, so she breathes
  twice under each; why:
  [decisions](decisions.md#her-tv-holds-a-picture-2026-10-07)), the last melon bread after a snack ("That was the last
  one."), the escalator ("The box one's the...", "...escalator? No?")
  as she spaces out, and a scary story on her sofa or over a book from
  22:00 to bedtime ("Scary story time...", "A fart. Not mine.")
  (why: [decisions](decisions.md#rarity-is-drawn-per-day-and-pity-is-only-for-the-unseen-2026-10-05)).
- **Her window and wall clock**: two hung pieces show her time of day,
  drawn from her clock, never mirrored. The wall clock (3×2, decor,
  beauty 0.5) shows it to the quarter-hour, the hour hand creeping by
  quarters; the window (4×2, a little town below) shows five skies:
  dawn 05–07, day 07–17, dusk 17–19, evening 19–21, night 21–05. They
  change on her clock's quarter-hours (about every 2½ real minutes), in
  her empty home too, and only a home showing one wakes for them. The
  wall clock is a gift, once and never sold: a parcel (through a wall's
  flap, as any parcel) the first time her clock is running, her TV is
  out of its box, and she's up, in sight, greeted, quiet and done with
  the day's calendar, with no other parcel's flap open. The window is sold after the cat bed. She
  looks out of it leaning on its sill, chin in her hands, at either end
  (her face over the glass: facing right, her box centred on its first
  column, facing left a column outside its last, as the approved sheet
  stands her; first at the end it was hung to face from, and never in
  front of a sofa it hangs behind), for her long
  daydream: one to three minutes (as long again as her mood lingers),
  curious, first saying what the sky shows ("Sunny!", "Pretty...",
  "Stars!"), then musing on it up to three times, as many as her mood's
  share says (lazy none to two, ordinary one to three, dreamy two or
  three, industrious none or one) ("That
  one's a cat.", "The moon's followin' me."), each a gap on, from the sky
  as it is as she says it, waiting while she speaks or looks up at the
  chat. Its base is 5; it's on offer
  only with her window in reach, answers daydreams and fun, and is
  twice as likely from 17:00 to 05:00 (in a furnished home with the
  window, about three a game day, mid-way in the two to six the user
  accepts; the day census holds that range). Settling in
  from the sill, she sits down in front of it where she leaned (chin in her hands, looking
  up; a chat line has her look up without turning from it), then dozes
  off there or, on the doze's other side, lies back under it watching the
  clouds (eyes open, held, one line of the sky at most; turned so her
  head's under the glass, however she was turned): watching the clouds
  is only ever under her window, and is no doze (a chat line has her
  look up)
  (why: [decisions](decisions.md#her-window-is-a-long-daydream-2026-10-06)).
  With her wall clock on the strip she stands on, she glances up
  at it before going to bed ("Oh! It's late!") and as she leaves for
  school ("Time for school!"), once each, and of an afternoon, the
  first daydream she starts quiet (once a visit), says the hour, roughly
  ("Three-ish.")
  (why: [decisions](decisions.md#her-window-and-her-wall-clock-2026-10-04)).

- Playback starting (for a visitor) or an overlay opening mid-visit
  starts the dissolve (on a dash home or an errand too: an overlay ends
  those at once, and a visitor's playback lets her finish); switching
  the setting off removes her at once
  (why: [decisions](decisions.md#overlays-end-a-dash-and-an-errand-2026-10-04)).
  A terminal resize re-anchors her (she falls if her floor went away; a
  piece she's using or lifting that the resize moved from where she is
  startles her off it, as one gone from the frame does; a piece nudged
  aside by a parcel coming in doesn't, as before)
  (why: [decisions](decisions.md#she-puts-up-a-shelf-a-stage-a-game-day-2026-10-11)); during a dissolve it
  ends the dissolve immediately. Terminal focus changes (alt-tab) are not activity.
- **Resident Osaka** (on by default): once she's arrived she stays —
  through playback, and through local input. She keeps out of the way
  instead (why: [decisions](decisions.md#resident-houseguest-keeps-out-of-the-focused-pane-2026-09-30)):
  - While the client is **in use** — something playing, a held chat
    selection, or local input within the idle delay — the **focused pane**
    (whichever it is — the chat, a quiet pane, the subtitles) is protected
    like the chat input. Left alone for the delay with nothing playing,
    the whole screen is hers again. When the focused pane becomes
    protected (it gains focus, or the client comes into use),
    everything of hers in it — her, her furniture, text she moved — rains
    out at once (the goodbye rain without the startled beat), and she is
    already through her door: it opens on a floor clear of that pane, and
    she steps out (perhaps with a door line, as above). Her furniture there is in the closet
    until focus moves on. She may still stand on the focused pane's top
    border with her body in the pane above, as on any protected line.
    Headed out to work, she still goes; on her way home, the door is how
    she gets in. She goes to school as well, and comes home (see *Away
    at school*); in her empty home, her closed door in the focused pane
    rains out with her pieces there, and comes back with them.
  - **The chat** is where people read: whatever would take her into the
    chat pane — a pull or swap there, a climb or hop or door that lands
    her there, a walk along a floor into it — is a tenth as likely.
    What she does where she already stands in it (spacing out, an act on
    the spot, settling in) isn't weighed.
  - **Local input** puts back at once everything she moved in the chat
    (swapped letters, a sneeze's scatter, pulled lines, text she's
    tearing off or a strip she borrowed); nothing scheduled for them is
    owed any more, and if she was at it, she looks up, caught out. What
    counts is where the text she's at is, not where she stands: text in
    the chat with her feet out of it catches her out; her feet in it
    with the text elsewhere doesn't. What she moved elsewhere stays.
  - A **held chat selection** protects the chat pane (as well as the
    focused one) instead of ending the visit. Overlays still end it, as does switching visits off.
- **The scrollback accordion** (see [Chat](#chat)): when a poke is due
  she goes to poke it, whatever the idle gate says (only an overlay or a
  held chat selection keeps her away, and then it waits), though her
  routine changes how: at school she dashes in through a door, pokes it
  and goes straight back out by her door, no goodbye and not a visit;
  asleep, she gets up groggy and blinking, pokes it in the dark ("Mm...
  someone said..."), and goes back to bed
  (why: [decisions](decisions.md#at-school-or-asleep-she-still-comes-by-her-door-2026-10-04)).
  Absent, she arrives for it, out of a door standing on it; visiting, she drops what
  she's doing and walks there along her floor, or takes a door (a fall,
  a climb, or a door she's already through finishes first; out at work,
  she comes straight back through a door). She stands on the accordion —
  its diagonals are a floor, and it's protected like the input: she
  never moves or covers it; its shake is hers, painted after anything
  of hers reads the frame, so it never moves her floor (her structures,
  a shelf she has put up, are the one thing of hers written before the
  reads, because they're terrain: once a paint, before anything reads
  the frame, each all of it or none, only on blank cells nothing else
  holds (a blank in reverse video, as a list's selection bar, or in a
  colour unlike its pane's, is as good as text); a frame that doesn't show her home has them undone before it
  reads, so her goodbye's frame shows none; every cell of hers drawn
  over one records the real frame under it; they're lines she walks in
  front of, but neither floor nor pole of hers, and her door never
  stands on one's run or margin, shown or not
  (why: [decisions](decisions.md#her-structures-are-the-uis-own-lines-2026-10-10))) — where her box covers the least of the log's
  text (rightmost on a tie), and pokes it for 2 s ("Somebody said
  something."); it shakes as she starts. She walks there only from a
  couple of body-widths away; otherwise she comes by door, and if she's
  standing over text when she's done, she leaves the way she came. On the errand the focused-pane
  rule and the chat's tenth are set aside, and a visitor doesn't leave
  for input: she finishes poking first. Done, the ordinary rules resume:
  a visitor who shouldn't be here (something playing, input within the
  delay or during the errand) leaves with the usual goodbye; a resident
  in the focused pane leaves it by her door. If the log follows the
  newest line again (or the accordion moves) before she pokes, the
  errand is off; if she can't get there at all (too small a terminal,
  nowhere to stand on it), or an overlay ends the errand before she
  pokes, the accordion shakes by itself.
- **Settings** (F3 → Houseguest), local only: *Visits* — after 1
  (default), 2, 5, 10, or 30 idle minutes, or Off; *Resident* (default
  on); *Osaka moved out* (asks first) wipes her record: her home goes,
  her clock goes back to Monday 16:00, what she has shown you and her
  pity start again, and the next visit is a first meeting.
- **Her record** is local and never synced (the same tier as layout
  sizes): her home (each piece, its strip and anchor, and which she
  hasn't settled yet), the number of visits,
  and a master seed; each visit's randomness is drawn from the master
  seed and the visit's number. With phase 5b it also holds her clock
  (game minutes since Monday 16:00), her idle minutes and where her pity
  last started, the rare things she has shown, the date her calendar was
  last delivered, and whether her wall clock was sent; each is left out
  while it's the default. With phase 6a it holds what she has put up
  (her shelf: its pane, where along its back wall, its rise, the
  stages up, and the day something last went up there, left out when
  none has, and read as none where it's garbled; and the stages put up on her last day of building, by game
  day or, unfed, by visit, left out until she has put one up, and read
  as none where it's garbled), left out until she has, read before her pieces and entry
  by entry (one this build can't take, or a shelf after the first, is
  skipped); a piece anchored on a shelf the record has finished, that
  takes its kind, stands on it out of its box, and any other piece
  anchored on a shelf (one the record lacks or hasn't finished, one
  that doesn't take it, or a parcel) lands on that pane's floor at its
  share. Builds from before shelves ignore them and drop them when
  they save; there a piece on a shelf goes to its room's pane at its
  share, unanchored, or is dropped where its room has no pane on
  record. What happens to her is saved at once; time alone is saved
  every 30 game minutes (5 real) and at each change of her routine's
  part of the day. Every way out of the UI loop hands back her record,
  its clock brought up to that moment, and the pane sizes,
  saved once the UI thread has ended; a SIGHUP, a panicked UI thread,
  and a failure while the session starts up are not saved (a crash loses
  at most the last batch of her time). One client process holds a
  database at a time, so no two count time into one record
  (why: [decisions](decisions.md#her-record-events-at-once-time-in-batches-and-on-exit-2026-10-04)).
  It stays version 1 for older builds: where pieces stand is a field they
  ignore, and each piece's share of the way along and a pane per old
  room kind are still written, so they keep every piece they know; a
  record they saved since is anchored again from those, without her
  clock (Monday 16:00 again), pity, what she has shown, her calendar's
  date, or the window and wall clock
  (why: [decisions](decisions.md#her-clock-is-stored-as-game-minutes-since-monday-1600-2026-10-04)).
  Pieces, rooms or strips a build doesn't know are skipped; a record that can't be read
  at all (malformed, another version) is left as it is and never saved
  over — she starts afresh for that session
  (why: [decisions](decisions.md#houseguest-keeps-a-local-record-2026-09-29)).
- Timing uses the UI thread's monotonic clock and her behaviour comes
  from a per-visit seeded generator (what's keyed on her day, from the
  day's). The one exception is the real date: the shell reads it from
  the wall clock (`biblical_date`, the day starting at 09:00) and tells
  her before every step; only a date crosses, never a time of day
  (why: [decisions](decisions.md#her-calendars-day-starts-at-0900-2026-10-04)).
  She redraws only when her pose changes and, while a wall clock or
  window of hers shows, on her clock's quarter-hours; never at a fixed
  frame rate.
- **Line art** when the terminal speaks the kitty graphics protocol
  (Ghostty): SVG parts posed by a rig, rendered at the terminal's cell
  size and placed over her 5×4-cell box with unicode placeholders.
  Placeholders replace the cells they cover, so her image **redraws**
  the solid box-drawing lines it covers (and the `╱╲` diagonals of the
  chat's scrollback accordion) and **derezzes** the text it covers into
  alien glyphs: a block pattern in the text's colour, the same for the
  same character. She may **pass** in front of single-width text —
  walking, climbing, falling, a door, a startled look (at text coming
  up under her; a chat line there doesn't stop her) — but only
  **stays** where the image she's drawn in is blank or lines — her box,
  or with pieces of her furniture it overlaps, the whole rectangle
  spanning her and them, and any further piece that rectangle meets
  (less the floors they stand on and the pieces themselves): whenever
  she'd choose what to do next over text, she first walks to the
  nearest calm spot on her floor, or takes a door to one (a calm spot
  chosen at random among every floor's calm spots); the spots she
  works at (pulls, swaps) and steps out of a door onto when leaving a
  focused pane are calm ones. Where she settled calm, she keeps
  checking: if text comes up in that image while she rests there
  (standing, spacing out, an activity), uses a piece, or works at a
  pull, a tear or a swap (and hangs about after it), or a piece joins
  it, she's startled, lets go, and moves on to somewhere calm. With nowhere
  calm anywhere when she chose, she stays put. What the goodbye and a
  focused pane's rain fall over is only what her image could cover.
  Wide glyphs stay solid (never half of one hidden). Poking the scrollback
  accordion is the one time she stays over text (see below). Standing,
  the image grows one row to include the floor, so her feet rest on the
  line.
  The redrawn lines follow the terminal's geometry (thickness ≈ cell
  height / 16, centred); `DESSPLAY_HOUSEGUEST_LINE=thickness[,offset]`
  overrides it. Each distinct frame is transmitted once and cached (up
  to 1024, more than any two-hour visit to a still screen measured
  shows; when full, the one shown longest ago is dropped)
  (why: [decisions](decisions.md#her-image-cache-drops-what-she-showed-longest-ago-2026-10-03)).
  Without kitty graphics she is the ASCII sprite. Her goodbye in line
  art: startled, a wave, then she bursts into letters that rain away
  through the same dissolve
  (why: [decisions](decisions.md#houseguest-line-art-over-kitty-placeholders-2026-09-28)).
- **Stage** (developer tool, not in the client): `cargo run -p dessplay
  --example houseguest` cues any scene on demand in the default layout,
  placed where it works, with slow motion. Its bar shows her game time
  and part of the day ("Mon 16:05 Afternoon"); `t` skips her clock
  forward to her routine's next change, and `d` cycles the real date
  she's told through a few calendar dates, today and none.

### Watching a Series

Typical evening flow:

1. Launch DessPlay, it connects automatically
2. Check the Series pane -- The List shows the group's ongoing shows and the
   next episode for each
3. Select series, add next episode to playlist (often already pre-fetched
   from the seeder)
4. Wait for friends' names to turn green
5. Anyone presses play, episode starts
6. Chat during the episode (appears on video)
7. Episode ends, add next one (or it's already queued)
8. Repeat until bedtime

---
## Client Roles

A client runs in one of two roles, selected via `--seeder`:

- **Interactive** (default): the full experience -- TUI, player, a human.
- **Seeder**: headless. No TUI, no player, no user states. Runs the sync,
  network, and file actors only.

The role is declared in the `Auth` message, so the server and all peers know
which clients are seeders.

### Seeder Behavior

- **Never gates playback.** Seeders are excluded from user-state derivation,
  the ready-state display, and presence-based pause rules. The Users pane
  shows them on a separate dim line ("seeders: nas").
- **Auto-fetches everything.** A seeder downloads every playlist entry as it
  is added: unwatched entries first, anchored at now-playing exactly like an
  interactive client's pre-fetch order, watched back-catalog last. For
  `now_playing`, it anchors its 20% sequential fetch window on the group's
  earliest loaded position (or saved resume position) so mid-episode resumes
  pull the needed window first. It is the durable seed for the group: whoever
  adds a file can go offline once the seeder has it. The primary seeder is
  colocated with the rendezvous server
  (why: [decisions](decisions.md#primary-seeder-is-colocated-with-the-rendezvous-server)).
- **Relays partial files incrementally.** As soon as a seeder validates a
  downloading file's ed2k block hashes, it advertises `Downloading` (at 0%)
  and serves verified ed2k blocks incrementally to interactive peers as each
  block verifies (pushing updated availability bitfields at most once per
  second). Interactive clients prefer present `Role::Seeder` sources — both
  `Ready` and actively `Downloading` — over interactive peers, demoting any
  in-flight interactive fallback when a seeder appears and falling back
  automatically to interactive `Ready` peers if no seeder is available,
  responsive, or making progress. A file held by one interactive peer thus
  crosses that peer's uplink once (to the seeder) and fans out from the
  seeder to everyone else. Seeders themselves pull only from `Ready` peers
  (preferring other `Ready` seeders over interactive peers, never from
  partial seeders). Non-serving `Role::Seeder` clients that write no
  `FileAvailability` (such as the oracle) are excluded as transfer sources
  (why: [decisions](decisions.md#seeder-relayed-fanout-and-snub-stream-close-2026-12-22)).
- **Indexes its library daily.** Like every client the seeder maintains a hash
  index of its media roots (see [Media Library Scanning](#media-library-scanning))
  and feeds new hashes into the `lookup_requests` set, contributing its (often
  large) collection to the group's browsable library. It rescans once a day,
  not once a minute.
- **Storage** follows the same cache-retention setting as interactive clients
  (see [Download Cache](#download-cache-and-retention)). A NAS seeder sets
  retention to `infinite`. "Should this be archived into the media library?"
  remains a manual, human decision via the archive action on any interactive
  client that shares the filesystem -- or simply by moving the file.
  A seeder persists no *settings* (it is configured by flags/env), but it
  **does** persist operational state — the hash cache and cache
  bookkeeping — in a database. On restart it re-discovers everything it
  already has (cache-hit, no re-hash) via the same **download-cache
  reconciliation** every client runs (see [Download
  Cache](#download-cache-and-retention)): the cache is hash-addressed, so
  prior downloads are resolved by hash, not by a media-root filename scan
  (why: [decisions](decisions.md#seeders-persist-a-hash-cache-but-no-settings)).

Multiple seeders are fine; they are ordinary peers in the file transfer
protocol. There is no special pairing between a seeder and its owner.

---

## Presence

Presence is the server's view of which clients are connected and responsive.
It is **not** CRDT state -- the server tracks it directly and pushes updates
in the `PeerList`. Presence is an explicit input to playback gating: rules
quantify over *present* users only.

A user's presence degrades in three stages:

| Stage | Trigger | Effect |
|-------|---------|--------|
| **Present** | Normal operation | Counted in playback gating |
| **Lost** | 30s without traffic (QUIC idle timeout; clients keep-alive every 10s, and position updates double as liveness) | If the video was playing: an **outage grace** window opens (below) and everyone plays on. Otherwise everyone pauses (server forces playback intent to Paused). System message in chat either way |
| **Departed** | 60s without traffic | Removed from gating and from the active Users list (shown on the dim known-offline line -- see below). Playback **stays paused** -- the intent register holds Paused until a human presses play; the usual response is to switch shows. No auto-unpause. |

Additional rules:

- **Brief glitches (< 30s) are invisible.** Everyone keeps watching; the
  shared clock keeps players aligned, and slew correction absorbs small drift
  on recovery.
- **Outage grace** (3 minutes): when an interactive user goes Lost while the
  video is playing, the group dead-reckons through the outage instead of
  pausing (why: [decisions](decisions.md#outage-grace-dead-reckons-through-short-drops)).
  - The server opens a window for that user, ending 3 minutes after it
    marked them Lost, and lists it in the `PeerList` (`grace_until`). It
    opens one only if the video was playing just before the drop, judged by
    the normal gating with the user still present. A drop while paused opens
    no window and pauses as before.
  - Inside the window the user never blocks, whatever their commitment.
  - While any window is open, nobody can pause (in the player, Ctrl-R
    unready, or any other surface), seek, or switch now-playing to another
    file. A pause or seek in the player is undone at once. Every refused
    action posts a line saying who dropped and how long is left.
    Re-selecting the current file, unpausing, chat and everything else
    still work.
  - Seek authority moves off the dropped user at once (the server takes
    it, so the group follows the furthest-ahead present peer).
  - The window closes when the user returns (nobody ever paused), and when
    playback stops anyway: an EOF-advance (the next file loads paused as
    usual) or a pause or file change that reached the server despite the
    lock. When a window runs out with the user still absent, the server
    pauses everyone and closes **every** open window, a later drop's
    included. From then on the usual rules apply: a committed absent user
    blocks until acknowledged.
  - **Rejoin follows the furthest behind.** Each side of an outage pauses
    on its own clock, so the dropped client comes back ahead of the group
    (it learned of the drop later) or behind it. Following the front, as
    usual, would skip someone's video. So whenever a pause ends a window on
    the now-playing file, the server sets seek authority to `Laggard`.
    Every client then follows the **furthest-behind** peer that has the
    file loaded (the leader-eligibility gates below), even while paused,
    so the players that are ahead seek back. Peers more than 3 minutes
    behind the furthest-ahead one don't count: the outage can't open a
    wider gap than its own window, so they hold a stale position (a
    relaunch resuming an old saved position, a late joiner) and catch up
    instead. When playback actually resumes (intent Playing and nobody
    blocking -- a play press into a block doesn't count), the server pins
    whoever is furthest behind at that moment as an `Anchor`. Everyone follows the
    anchor like a seeker until the next seek, file change or EOF ("Picking
    up from Kim's position so nobody misses anything")
    (why: [decisions](decisions.md#rejoin-follows-the-furthest-behind)).
    A file change or EOF needs none of this: everyone starts the new file
    afresh.
  - The dropped client runs the same window on its own clock. If the video
    was playing when its link dropped, it lists itself Lost inside a
    3-minute window (so its own pause and seek are locked too) and keeps
    playing. When that runs out with the link still down, it pauses
    locally, without writing anything: a buffered offline pause could
    otherwise beat a play press the group made after the server's own
    pause. The server's state takes over on reconnect.
  - A server restart drops everyone at once; each client dead-reckons
    through its own window and resumes with the restarted server.
- **Graceful quit** (`/quit`, Ctrl-C): an *immediate departure*. The user
  goes straight to **Departed**, skipping the 30s Lost / 60s ladder, but
  stays listed exactly like a peer that timed out: shown on the dim
  known-offline line, and -- if **committed** (Watching) to the now-playing
  series -- still gating until the group acknowledges past them. A clean
  quit does not waive a commitment. If playback was running, it pauses
  (server sets intent to Paused) -- a quit is not an outage, so it gets no
  grace window -- and the server reclaims seek authority at once. At session end this is a no-op
  (why: [decisions](decisions.md#graceful-quit-skips-lost-but-keeps-the-commitment)).
- **Return**: a reconnecting user re-enters as Present, syncs state, and is
  gated normally again. Playback does not auto-resume (intent is still
  Paused from when they were Lost, or from when their grace window ran
  out); a return inside the window was never paused at all.
- **Seek authority**: if the current seek authority goes Lost (or quits),
  the server takes seek authority.
- Departed users' CRDT state (manual override, file availability) persists
  but is ignored by gating until they return.

**Known but offline.** The stages above only cover peers the server's
in-memory registry has seen *this process lifetime*. A user who hasn't
connected since the last server restart (or hasn't launched yet today) is
invisible to it. The server also persists a small `known_users` table
(username, last-seen millis), updated on every connect and disconnect, and
pushes it alongside `PeerList` as `known_offline: Vec<KnownUser>` (everyone
known who isn't currently Present, within a 30-day window). The Users pane
renders this as a single dim + italic list, showing "Kim (last seen 3d
ago)" for both a user who left minutes ago and one who hasn't shown up
today. Both are valid `n` / `/skip <name>` targets
(why: [decisions](decisions.md#known-offline-users-are-one-list-and-valid-skip-targets)).
A committed (Watching) absent user is excluded from this list and shown
instead as the red "committed, away" blocker row.

**Known-offline users gate too (for a week).** Clients merge
`known_offline` into the peer list before any derivation
(`derive::merge_known_offline`): each known-offline user seen within the
last **seven days** is synthesized as a Departed interactive entry, so a
committed user blocks -- and reads as the red "committed, away" row --
exactly as if they had departed this session. A Maybe or NotWatching user's
synthesized entry changes nothing (absent Maybe never blocks). Real peer
entries are never shadowed. Past seven days the synthesis ages out. A stale
blocker is dismissible at any time via `/skip <name>`, marking them Away, or
a per-file `/ack`. Seeders never appear (only interactive connections are
recorded in `known_users`)
(why: [decisions](decisions.md#known-offline-users-gate-for-seven-days)).

---

## The List (Series Tracker)

The group's shared tracking spreadsheet, ported into the app: an explicit,
permanent record of what the group plans to watch, is watching, and has
finished. This is **separate from the playlist** (which holds concrete files
for a session); List entries are series-level. `anidb_series_id` links an
entry to AniDB for **enrichment only** -- episode metadata, franchise
grouping, the AniDB search modal -- and is never a prerequisite for
commitment or gating
(why: [decisions](decisions.md#anidb-linking-is-enrichment-only)). Every
series anyone commits to via `/watch`, the watch-cycle key, or a List
entry's `watchers` set has a List entry, linked or not -- see
[Series Identity](#series-identity).

### Schema

```rust
struct SeriesListEntry {
    name: String,
    nero_name: Option<String>,        // Nero's alternative title; mandatory culture
    genre: Option<String>,
    notes: Vec<String>,               // free-form notes columns
    recommender: Option<String>,
    status: ListStatus,
    status_note: Option<String>,      // drop reason, hiatus progress, etc.
    source: Option<String>,           // where files come from; None = SubsPlease/batch
    watchers: BTreeSet<UserId>,       // who watches this series
    anidb_series_id: Option<AniDbSeriesId>,  // linked manually after import; enrichment only
    local_aliases: BTreeSet<String>,  // confirmed series-name aliases (unlinked matching)
    manual_files: BTreeSet<Ed2kHash>, // explicit file overrides, for names aliases can't catch
}

enum ListStatus {
    ShortList,      // up next, high priority
    Planned,        // general plan-to-watch
    Active,         // currently being watched
    CurrentSeason,  // airing now, weekly episodes
    Waiting,        // waiting for release (movie, next season)
    Hiatus,         // paused, may resume ("Refresh / Haitus")
    Finished,
    Dropped,
}

// Tracked separately from the entry (different write pattern -- updated
// weekly/per-episode, including automatically):
struct NextEpState {
    next_ep: Option<String>,  // free text: "12", "S3-05", "Sisters", "movie 5?"
    available: bool,          // this week's episode is out (the ✓/✖ column)
}
```

`next_ep` is free text
(why: [decisions](decisions.md#next_ep-is-free-text)). See
[Advancing next_ep](#advancing-next_ep) for how and when it auto-advances,
linked or not. Otherwise `available` is maintained by hand; automating it
(e.g. via AniDB episode air dates) is future work.

The List is never pruned
(why: [decisions](decisions.md#the-list-is-never-pruned)).

### Series Identity

List entries carry their own identity data, used only for unlinked entries.
A linked entry's AniDB series id is authoritative and skips all of this
(why: [decisions](decisions.md#unlinked-entries-carry-their-own-identity-data)).

- `local_aliases`: confirmed series-name strings that resolve to this
  entry -- seeded with the derived name of whichever file first created the
  entry, and grown by hand (same edit modal) whenever a differently-hinted
  file for the same show shows up.
- `manual_files`: explicit file hashes attached directly to the entry, for
  outliers whose name doesn't parse into any alias at all.

The **derived name** referred to below is the per-file series name: the
AniDB-miss fallback's `series_hint`, or the bare filename otherwise (see
[Parsing files](#parsing-files-to-seriesseasonepisode)). It is also what
franchise-browsing's fallback grouping and personal known-series detection
use.

**Resolution order**, used by `/watch`/`/maybe`/`/skip`, the watch-cycle
key, the Users-pane `n` action, and `watchers`-set wiring, given the
now-playing (or selected) file:

1. The file has an AniDB series id, and some List entry is linked into
   its **franchise** -- any season in the structural-relations component
   (`franchise::reachable_component`, plus a one-hop check from each linked
   season's own relations row, for a brand-new season whose row hasn't
   landed yet): that entry. Commitment is per franchise, not per season:
   `/watch` on season three commits to the show, and a new season never
   mints a second entry. With several entries linked into one franchise
   (legacy per-season duplicates) the **canonical** one answers --
   human-created over auto-created, then deepest along the prequel chain,
   then lowest id (`series_identity::canonical_first`) -- and a user's
   commitment is the fold of their preference over *all* of them:
   Watching > NotWatching > Maybe (`derive::series_watch_for_file`)
   (why: [decisions](decisions.md#commitment-is-per-franchise-not-per-season-2026-08-28)).
2. The file's hash is in some entry's `manual_files`: that entry.
3. The file's derived name matches some entry's `name` or `local_aliases`:
   that entry.
4. No entry claims the file: auto-create one -- linked, with name/nero_name
   seeded from `AniDbMetadata`, if the file has a series id; otherwise
   unlinked, with `name` and the sole `local_aliases` entry seeded from the
   derived name, so a later file with the same derived name matches without
   further setup.

This resolution is deliberately **stricter** than the franchise-browsing and
known-series heuristics, which stay soft, best-effort, and unchanged (an
"accepted" cosmetic edge case, per [File Matching](#file-matching)).

### Advancing next_ep

Auto-advance has two parts with different certainty
(why: [decisions](decisions.md#bumping-next_ep-is-certain-resolving-it-to-a-file-is-not)):

1. **Bumping the counter.** When the group finishes a file belonging to a
   linked series, the server increments `next_ep` from that file's own
   `AniDbMetadata.episode` (authoritative) and resets `available` to false.
   For an **unlinked** entry the same bump happens from the *just-finished*
   file's own filename-parsed episode number, when one parses cleanly. A
   file whose name yields no parseable number leaves `next_ep` for a manual
   bump, exactly like any other free-text entry ("movie 5?").
2. **Resolving the counter to a file.** For an unlinked series there is no
   AniDB episode identity to match against, only heuristics
   (filename-parsed episode number, edit distance to the expected label,
   mtime recency, `local_aliases`/`manual_files` membership). Jumping to
   `next_ep` on an unlinked entry therefore reuses the Episode Browser's
   multi-file disambiguation UI ("several files claim the same episode
   number ... expand into a lightweight tree," see [Adding Files to the
   Playlist](#adding-files-to-the-playlist)), generalized to "several
   *candidate* files, ranked by score, no confirmed identity." Picking one
   runs the ordinary add-to-playlist flow; nothing is queued until a human
   picks. This is **not** a new kind of synced Playlist entry and involves
   no `Map<Ed2kHash, ...>` schema change; it lives entirely in the
   Series/List pane and the episode browser.

### UI Integration

The Series pane gains **The List** as a third mode (alongside Recent Series /
All Series) -- and is the pane's default mode, see [Adding Files to the
Playlist](#adding-files-to-the-playlist). Grouping answers "what are we
watching, and whose": the Watching tier (CurrentSeason + Active) renders as
one **"Watching — ⟨user⟩" group per committed user** -- every peer or
known-offline user whose `series_preference` for the entry is Watching, the
local user's group first and the rest alphabetical, an entry appearing in
every applicable group -- with a residual shared **Watching** group for
Watching-tier entries no rendered group claims (no committed watcher, or
one the client can't name), so nothing vanishes. Below that the shared
status groups: ShortList, Planned, Waiting, Hiatus, with Finished/Dropped
collapsed at the bottom.

Rows are **one per franchise**: entries linked into the same relations
component collapse into one row -- the canonical entry's name, status and
`next_ep`, the union of the members' commitment initials, `available` if
any member is, dim only if no member has anything to watch -- and unlinked
entries stand alone. `e`/`n`/`l`/Enter act on the canonical entry
(why: [decisions](decisions.md#one-list-row-per-franchise-2026-08-28)).

Pressing `Enter` on an Active/CurrentSeason entry jumps toward `next_ep`:
for a linked entry, into the episode browser with the cursor on that
episode if anyone has it; for an unlinked entry, into the candidate-ranked
disambiguation view described above. Either way queueing tonight's episode
is a couple of keypresses.

Within each group, `s` toggles the sort (persisted across sessions, like
All Series' sort): **Recency** (the default). A row is *watchable* when
the weekly `available` flag is set, or a **known** file -- any library
metadata row -- is unwatched by both the group watched flag and personal
watch history (the episode browser's muting rule), resolving to the entry
by the Series Identity order. Whether anyone currently advertises a copy
is not a condition
(why: [decisions](decisions.md#watchable-ignores-who-currently-advertises-a-copy-2026-08-29)).
A duplicate encoding of an episode the group watched through *any* other
copy doesn't count (the any-copy rule, by AniDB episode identity).
Rows sort most recently watched first (from local watch history, the same
source as Recent Series -- the newest watch of *any season in the
franchise*, entry or not, so "the latest episode is in season three" still
floats the row), never-watched last, name as the tiebreak;
**Alphabetical** is plain name order. Rows with nothing to watch render
dim in either sort but are **never reordered** by it
(why: [decisions](decisions.md#dim-list-rows-are-never-reordered-2026-08-28)).

Entries display name, nero_name, next_ep, and **live commitment initials**:
the users whose `series_preference` is Watching, not the import-time
`watchers` seed (which keeps its one-shot preference-seeding role and is
never displayed). A **linked** entry whose `SeriesRelations` carries a
curated community short title renders it *instead of* the official name,
and alphabetizes under it — "GochiUsa", not "Gochuumon wa Usagi Desu
ka??" — but only when the entry's name still equals the official title
(the auto-seeded case). A name a human typed or edited always wins
(why: [decisions](decisions.md#curated-short-titles-replace-the-official-name-human-edits-win-2026-08-18)).

The short titles are **AI-curated**, not read raw from the titles dump:
the server's worker sends each series' full title rows to an Anthropic
model, trusts the answer as returned (though only for series actually in
the batch: an answer for any other series is dropped), and caches the
answer forever in its SQLite. A series the model repeatedly declines to
answer settles after a few attempts as a durable "no short name". The
reconcile pass then keeps the replicated `short_titles` in step with that
cache. The API token is **client-provisioned**: it lives in one client's
settings (the same `anthropic_token` the commentary engine uses), is
pushed to the server over the encrypted control connection on connect and
on any settings edit that changes it (`SetAnthropicToken`, protocol v12),
and the server persists it. The settings screen is therefore also the
interface for rotating or removing the server-side credential. No token,
no curation; nothing else degrades
(why: [decisions](decisions.md#short-titles-are-ai-curated-with-a-client-provisioned-token)).

`nero_name` is appended dim-quoted as always, and gets its own fast entry
path: `n` on an entry opens a minimal single-field editor (Enter saves —
trimmed, empty clears — Esc cancels); the full edit modal remains for
everything else. A linked entry whose free-text `next_ep` parses as a
plain episode number renders it as **`SnEnn`** -- the season ordinal
counted along the replicated prequel chain (best effort: cycle-guarded,
counting the visible prefix when the graph hasn't filled in) -- with an
"out" marker from `available`; anything else ("S3-05", "Sisters",
"movie 5?", unlinked entries) renders verbatim. Editing fields and adding
entries happens in a small edit modal (also where
`local_aliases`/`manual_files` are edited for an unlinked entry); linking
an unlinked entry (`l`) opens the AniDB search modal: it pre-searches for
the entry's name (informal names like "GochiUsa" resolve through the titles
dump's synonyms), the user picks from the ranked candidates and confirms.
Enter on fresh results links; editing the query re-arms search. Linking
does not require or touch `local_aliases`/`manual_files` -- an entry can be
linked and still carry them, in case a stray file's derived name never
matched the AniDB-known one.

The `watchers` set wires into the per-series watch preference, and is the
declarative route to **commitment**: users *in* the watchers set get
`SeriesWatchState::Watching` (committed -- the group waits for them even
when absent) and users *not* in it get `SeriesWatchState::NotWatching` (so
they never gate playback on shows they skip) -- linked or not, since
commitment keys on the entry's `ListEntryId`, never its AniDB link. Series
with no List opinion stay at the **Maybe** default. Two guards: an *empty*
watchers set means "unrecorded", not "nobody", and never writes
preferences; and an existing preference (a manual choice) is never
overridden.

### Import

A one-shot `dessplay import-list <csv>...` subcommand imports the spreadsheet
CSVs:

- Section header rows within sheets ("Current Season", "Waiting", "Short
  List", "General", "Refresh / Haitus") set the status of following rows.
- The finished/dropped sheet maps to Finished, or Dropped when a field
  matches /abandon|drop/i (the data is messy; the importer prints a summary
  of every row it was unsure about for manual cleanup afterward).
- Watcher initials map to usernames via a flag:
  `--watchers B=Baughn,N=Nero,Q=Quickshot,D=Dagger,K=Kim`.
- AniDB linking is *not* part of import; entries arrive unlinked and are
  linked lazily from the UI. `local_aliases`/`manual_files` are likewise
  empty on import -- an imported entry only starts claiming files once
  something (a link, or a `/watch` on a matching file) resolves to it.
- **Re-import preserves app-owned fields.** A re-run (the supported way to
  refresh statuses/next_ep from the sheet) matches existing entries by
  name and carries over what the app owns and the CSV cannot express: the
  AniDB link, `local_aliases`, `manual_files`, and the
  AniDB-search-came-up-empty flag. Only sheet-owned columns are
  overwritten.

---
## TUI Layout

### Runtime layout templates

Interactive terminal layouts use versioned local component templates and a
bounded CSS subset, migrated in working stages. The currently editable
surfaces and supported authoring contract are documented in
[ui-layouts.md](ui-layouts.md). The complete display migration is tracked in
[plan.md](plan.md#phase-36-runtime-editable-display-layouts).

The binary embeds valid defaults. Custom templates replace definitions by
name; custom CSS follows embedded CSS. Missing definitions use embedded
ones. `--layout-dir` changes the local directory; `--builtin-layout` starts
from defaults. `layout init` exports without overwriting; `layout check`
validates without starting a client. Layout files never enter synced state.

Reloads compile off the UI thread after a 200 ms debounce. Only complete,
validated candidates install at frame boundaries. Errors retain the previous
bundle, or embedded defaults at startup. Reload preserves controller state
and held text selections but cancels active pointer grabs. F12 provides
embedded recovery tools: diagnostics, arranged templates/declarations,
Reload, Use bundled, and Reset drag sizes.

The application template determines pane order, visibility, and rectangles.
Tab order follows visible, nonzero controller slots in markup order. Surviving
focus is retained; hiding the focused pane selects the next available pane.
Controller template visibility and margins further constrain pane focus and pointer
bounds. Pointer targeting follows the recorded paint order in reverse.
Controller slots paint within their enclosing template layer. Selection
is a semantic style resolved before authored declarations, never a final override.
Global commands remain available when no pane is focusable. Clipped rows in
scrolling content are not hidden controllers.

Resizable flex rows/columns and their children have stable IDs. Splitter
handles come from arranged adjacent boundaries. Dragging trades only the
adjacent shares, retaining ten-percent minima where possible. Drag sizes are
stored independently of application settings and authored files, by source,
revision, and split ID. A successfully installed revision clears that source's
old sizes, including on restart. Watch events use normalized absolute paths.
Only the layout tree is watched recursively; shallow watches on its ancestors
observe creation and replacement without traversing unrelated directories.
Watches are refreshed before compilation so relative paths, missing directories,
and replacement of the layout directory or its ancestors remain reloadable.
Legacy PaneLayout percentages import once.

Dungeon condition continuations retain anatomical keys and source positions
from measured template fragments. Bounded wound/threat summaries keep complete
entries and explicit omission hints, measuring authored row/marker templates.
Guide and journal scrolling use the shared keyed/source-anchored document service.
The dungeon-cell painter remains an intrinsic primitive.

The log/dungeon page and its recent-chat/keybar composition use a shared
page template. Work progress overlays expose keyed jobs and separate stage,
filename, and terminal progress primitives. Auto modal dimensions fit content.
Cell rounding is explicit when a surface requires downward allocation; siblings
are arranged after that decision and share the resulting cell boundary.

Health-line budgets use intrinsic template widths, including authored padding.
Metrics retain priority; progress yields to a useful suggestion window.
The moving marquee and progress fill are intrinsic terminal primitives;
metric labels, values, surrounding chrome, and placement belong to templates.
Form entry templates own outer modal sizing, Save appearance, and validation
text. Fixed Save space survives body shrinkage; editors remain controller state.

Migrated collections expose unpadded semantic fields. Shared intrinsic column
widths derive from unwrapped content. Rows measure wrapped height only after
width allocation; painting and pointer targets consume that same measurement.
Component roots occupy a viewport grid cell: auto sizes stretch, explicit sizes
are honored, and outer margins participate in measurement without becoming
interaction targets. Keyed documents retain item/source anchors rather than
absolute wrapped-line counters through layout changes.
Controller collections can declare keyed virtual repetition in a definite-height
flex column. Visible rows plus overscan become layout trees; explicit hiding and
empty conditional rows leave navigation, while clipping never does. Collection
slots and their authored repeat are alternative presentations of one controller.
Focus fallback is repainted before the frame is published. Dialog editor chrome
belongs to templates, and hidden choices cannot be activated.
Small semantic lists use explicit keyed repetition. Item bindings are validated
in their own contract, keys are nonempty and unique, and item IDs are qualified
in geometry while remaining local in selectors. Controllers supply list state;
templates supply its composition. Form tabs and notes expose semantic fields.
Selection and centering are separate controller policies. Offscreen items remain
navigable, while only the viewport and nearby rows are instantiated as layout trees.

Chat attachment chrome belongs to the layout template. The bundled frame
starts after the measured timestamp and separator, and its border and spacing
fit within the existing one-third-of-log-height limit. If no interior fits,
the original link remains. Attachment rows are not selectable. Scrolling clips
the fitted frame and image together, without reframing the visible slice.
Chat messages expose timestamp, origin/action markers, sender, and rich body
fields before formatting. A first-line prefix is an explicit flow policy; a
wide body glyph that cannot fit its remainder continues on the next row.
Rich bindings occur once per entry and preserve source/action identity.
Chat continuation indentation is an inherited terminal text property; source
anchors retain scrolled-back context through layout changes and new messages.
Chat measures outwards from its source anchor, applying wheel/page movement
in visual rows and laying out only enough adjacent messages to fill the viewport.
It does not lay out the intervening history back to the live tail. Reaching the
live tail resumes following new messages. Search jumps,
resize, and content changes near the tail backfill older context in the first
frame; an unchanged redraw must not repair or reposition that frame.

Frame captions, including bottom captions, belong to templates. Semantic theme
colors are available through custom properties; authored declarations override
them. Roguelike injury effects select a semantic frame color without changing
layout definitions. Its game template owns map/sidebar/journal placement and
labeled metric fields; bounded wound/threat summaries remain measured policies.
Inline text flows combine semantic children into shared measured lines. Their
source ranges and controller actions come from the painted fragments. Box and
wrapping rules apply to the enclosing flow; unsupported inline box rules fail
validation. Recovery panels use explicit centered overlays with a one-cell inset,
and their frame captions remain independent of overflowing content. Attached
dropdowns follow their parent control and may escape its clip only within the
entry-template viewport. Before-attached overlays can paint on the entry border
for captions containing measured text and filter cursors. Hiding the parent
also hides its attached overlays. Full modal placement uses the entry viewport,
floors percentage dimensions to cells, and yields minimum sizes to that viewport.
Nested overlays paint after ordinary content within their enclosing overlay;
later sibling overlays cover earlier ones. Primitive slots follow that same
paint order. Browser and search models provide unpadded semantic row fields.

RGB text is quantized to the finite terminal palette in limited mode.
Explicit background colors survive the legacy theme adapter during the
migration. Image pixels bypass text color conversion.

Terminal image operations are emitted after the complete frame's painted overlay
regions are known. Overlap suppression applies across pane boundaries. Inline
text definitions retain declarations and measured fragment bounds for inspection.

### UI Principles

**UI delivery survives a slow renderer.** Browser replies, search results,
job completions, image answers, committed game replies, local-copy offers,
terminal input, and local IRC/system/subtitle history are retained in arrival
order while the UI is alive. Producers never wait for UI queue capacity.
Snapshots and progress updates may replace an older pending update for the same
state or job, but cannot cross a retained event. Job completion is a retained
event, not disposable progress. Shutdown cancels pending input and takes
precedence over the backlog; closing the UI releases pending payloads and
rejects further input. The reliable backlog is in memory and has no fixed cap;
it is not persisted across shutdown or a crash.
(why: [decisions](decisions.md#ui-delivery-policy-belongs-to-the-mailbox-2026-09-16))

**One color scheme when true-color is available.** During production terminal
setup DessPlay asks crossterm for the terminal's advertised color count once,
supplemented by the standard `COLORTERM` and `*-direct` `TERM` hints. A
true-color terminal gets an explicit app-wide dark theme: the complete
alternate-screen buffer uses a known dark background and mapped RGB semantic
foregrounds, including panes, modals, and passive overlays. Dim semantic text
is materialized as an explicit muted RGB foreground before painting, never
left as SGR 2. Authored foregrounds override semantic dimming. Image pixels
bypass text-theme resolution. Other text modifiers are preserved. A terminal without
true-color retains its own foreground/background theme and uses DessPlay's
finite ten-color application palette where identity colors are needed; its
dim text uses the terminal's native attribute. The capability is injected
into the synchronous `Ui`, not read from process-global terminal state.
(why: [decisions](decisions.md#explicit-dark-theme-on-true-color-terminals))

**No silent long-running work.** Any operation that can take more than
a moment (hashing a file for the playlist, scanning media roots,
downloading from peers, archiving) must show visible progress in the
UI while it runs. Playlist-add hashing shows a centered progress
overlay (one bar per in-flight file); it is visually modal but captures
no input, so chat keeps working underneath. Transfers reuse the same
pattern. (why: [decisions](decisions.md#visible-progress-for-every-long-running-operation))

The **server link** is part of this: whenever the client is not
connected, the status bar's play-state slot shows the link instead —
"⚡ connecting to server (attempt N)…" while dialing (a dead handshake
can take the full per-address timeout ladder; see
[network-design.md](network-design.md#connection-types), Dialing) and
"⚡ connection lost — retrying…" after a mid-session drop.

```
+----------------------------------+------------------+
|                                  | Recent Series |  |
|                                  | All Series       |
|          Chat Window             | (dual-mode,      |
|                                  |  franchise list)  |
|                                  +------------------+
|                                  | Users            |
|                                  | (colored by      |
|                                  |  ready state)    |
+----------------------------------+------------------+
|                                  | Playlist         |
|          Chat Window             | (current +       |
|          (continued)             |  previous in     |
|   [always-visible input line]    |  muted colors)   |
| [==>  ] 12:34/24:00  commentary   ▲1.2M ▼340K sync ok|
+----------------------------------+------------------+
|  Player Status: waiting on baughn (paused)          |
|  Now Playing: [Frieren] Sousou no Frieren - 01.mkv  |
+-----------------------------------------------------+
| Tab Next pane | Enter Send | Esc Clear | Ctrl-C Quit |
+-----------------------------------------------------+
```

**Proportions:**
- Bottom: Player status (3 lines) then keybinding bar (1 line)
- Above that, the main area's last row is one **terminal-wide bottom
  line**, reserved before the column split: the progress bar + time at
  the left (its own row, never on the bottom status bar; the same
  placement in every subtitle mode), the
  [Connection Health Line](#connection-health-line)'s metrics
  **right-aligned** at the terminal edge, and the middle space carrying
  the suggestion slot, centered with a couple of spaces of margin.
  (why: [decisions](decisions.md#progress-bar-on-its-own-terminal-wide-row))
- Left 50%: Chat (with input line at bottom)
- Right 50%, top: Series (three modes: Recent Series / All Series / The List)
- Right 50%, middle: Users
- Right 50%, bottom: Playlist

When any selectable list is taller than its pane or modal, its viewport keeps
the cursor as close to the vertical center as the list edges permit. Series
and Users retain that cursor-centered context while unfocused; Playlist
centers on the now-playing entry while another pane is focused. The chat log
is separate: it keeps its history/newest-first scrolling policy rather than
following a selection cursor.

### Connection Health Line

The **right-aligned end of the terminal-wide bottom line** is a
borderless, passive status field showing connection quality and sync
health at a glance. (The same line's left end is the progress bar; the
middle is the suggestion slot below.)
(why: [decisions](decisions.md#health-line-exposes-sync-starvation-on-a-live-connection))

While connected it renders compact metric fragments, joined with dim
separators: `▲1.2M ▼340K · rtt 89ms · sync ok` —

- **▲/▼**: upload/download bytes per second: the QUIC plane (control,
  datagrams, relayed transfer) **plus** the torrent engine's live
  speeds.
- **rtt**: the median time-sync probe round trip (the probes are
  datagrams, so this reflects real path latency, bufferbloat included);
  before any probe is answered, QUIC's own path estimate.
- **sync**: seconds since *anything* arrived from the server. The
  server broadcasts a `StateHash` every 30s unconditionally, so a large
  value on a live connection means sync is dead even though QUIC is
  not. Displayed as a static **`sync ok`** while the age is
  unremarkable: during group playback (another interactive peer
  present) the age is shown from 5s of silence; alone or idle it is
  shown only past the 40s warning threshold, where it colors anyway.
  Display only — the health classification below is unaffected.
  (why: [decisions](decisions.md#sync-age-reads-sync-ok-until-remarkable))
- **N probes lost**: shown only when consecutive steady-state probes go
  unanswered.

The row is **dim by default**; only the *offending* field takes a
warning color. Classification (thresholds in `ui/props.rs`,
`classify_health`): **Degraded** (yellow) at rtt ≥ 1.5s, silence past
one missed StateHash interval (40s), or 2 lost probes; **Stalled**
(red) past 2.5 missed intervals (75s), or 3 lost probes with 45s+
silence. The displayed level is hysteresis-filtered: trouble shows
immediately, calm must hold ~5s (stepping down through intermediate
levels). (why: [decisions](decisions.md#health-level-hysteresis))
While not connected the row shows a short link notice
(`link: connecting…` / `link: down — retrying`); the bottom status
bar keeps its existing, fuller `⚡` story.

The middle of the row — between the progress bar and the metrics,
centered with at least two spaces of margin toward each neighbour — is
the **suggestion slot**, fed by the session-layer **advisor**:
rule-based advice keyed to the health state — "high latency — disable
BitTorrent (F3, applies immediately)" when the link degrades with an
active torrent (the toggle applies immediately — see
[BitTorrent Downloads](#bittorrent-downloads)), "sync stalled — server
silent Ns", and a divergence notice. Suggestions carry a severity
(dim / yellow / red) and only re-render when they change. A cleared
condition holds the slot ~30s; a full disconnect clears the slot at
once (the `link:` notice supersedes it; a condition persisting across
the reconnect re-emits). When the row is tight the health metrics keep
their full width, the progress bar truncates next, and the suggestion
takes whatever middle space remains — dropped entirely rather than
rendering a lone ellipsis. The slot's claim on the bar is
**text-width-capped**: it reserves its occupant's text plus the
2-space margins, the marquee included (a window as wide as the line
shows all of it mid-pass); an empty middle reserves nothing. The slot
is also where the
[AI commentary marquee](#ai-commentary-the-marquee) scrolls; slot
precedence is **warning/critical suggestion > live marquee > info
suggestion > blank**.
(why: [decisions](decisions.md#suggestion-slot-hold-truncation-and-precedence))

The row is dead to the mouse (it is outside every pane rect).

### Anthropic model

Every Anthropic call in the project (commentary, the short-title
curator, the [oracle](#oracle)) uses **one** model, `claude-opus-5-5`,
named once in `dessplay_core::ai`. On that model thinking is always on
and the default effort is `medium`, so every request pins
`output_config.effort` explicitly and sizes `max_tokens` for thinking
plus the reply
(why: [decisions](decisions.md#one-anthropic-model-constant-2026-09-23)).

### AI Commentary (the marquee)

A **single-user gimmick** (the settings tab says "Baughn only"): on the
configured interval — jittered ±15 s per comment, and only while
connected, playing, and holding the now-playing file — the client with
an Anthropic token asks the project's
[Anthropic model](#anthropic-model) (adaptive thinking at low effort,
hardcoded) to react to the episode *in character*, and the
reply scrolls across the bottom line's middle slot on **every** client.
(why: [decisions](decisions.md#commentary-model-and-request-shape))

- **The commentator.** The voice is a persistent character from the
  show's cast: a first, spoiler-bounded call asks for "major characters
  who have appeared up to and including this episode only", and the code
  picks one at random. The pick persists across ticks (and across API
  failures) and is **re-rolled with 5% probability per tick**. It is
  **not** reset on a series change: the voice follows the group to the
  next show until the dice or a client restart retire it. The character
  card stays pinned to the commentator's *home* series, so a
  carried-over voice knows it is watching someone else's show.
  (why: [decisions](decisions.md#persistent-commentator-with-a-5-re-roll))
- **The thread.** Each commentator is a real multi-turn conversation,
  not a stateless call. The character card and rules (the spoiler bound
  — "you know nothing beyond the episode currently being watched" — and
  the output shape, one IRC-style line `<Amu> Whaaaat?`) live in the
  system prompt. Every tick appends a user turn carrying only the
  subtitle lines that arrived **since the last comment** (the advisor
  ring's per-line sequence numbers are the cursor: consecutive turns
  never overlap, and a failed call doesn't advance the cursor),
  **speaker-attributed** — a cue with an ASS Name field goes out as
  `Name: line`, the same field the separate subtitle pane colors by; a
  nameless cue stays bare — plus an mpv screenshot when one can be
  captured in time (`screenshot-to-file`, raw frame, no OSD/subs, sent
  async; written to commentary's own private screenshot slot, which no
  other feature shares; only of the now-playing file this client holds
  with its real video showing, never the placeholder; best-effort — its
  absence never blocks the tick). The model's replies
  ride along as assistant turns, so the commentator remembers what it
  already said. An episode — or series — change stays in-thread: the
  next turn opens with a "Now playing" header. Episode identity is
  keyed by the now-playing **file** (alongside series name and episode
  label). A commentator change (the 5% re-roll) cuts the thread; the
  fresh commentator's first turn is seeded with the **text** of the
  current episode's earlier comments — never the images or subtitles
  behind them. A thread that reaches ~10 turns force-re-rolls on the
  next tick, through the same fresh-thread path the dice take (seeding
  included). Sent history is **append-only** — a turn, once sent, is
  never rewritten or trimmed — so the turn cap is what bounds the
  request body, and a per-thread screenshot-byte budget (two worst-case
  frames' worth) sends a turn frameless once it is exhausted.
  (why: [decisions](decisions.md#commentary-thread-structure))
- **Caching.** When the interval (jitter included) fits inside the
  Anthropic prompt cache's 5-minute ephemeral TTL — the 2 min and
  4 min presets — each request marks the final text block with an
  ephemeral `cache_control` breakpoint, so the append-only thread
  re-bills at cache-read rates instead of full price. At 10 min no
  breakpoint is set. Per-call token usage (input, output, cache
  read/write) is logged at info.
  (why: [decisions](decisions.md#commentary-prompt-caching-by-interval-preset))
- Replies are normalized (newlines flattened, missing `<Name>` prefix
  repaired, hard-capped ~220 chars).
- **Distribution.** The line is written to the synced, generic
  **marquee register** (`LwwCell<Option<MarqueeMessage>>`, cleared at
  compaction like other ephemeral session state); every client — the
  author included, via the ordinary sync echo — plays the same marquee.
  How it is *shown* is a local choice: the **commentary-marquee**
  setting (Playback & display tab) can instead fold each update into
  the chat log as a dim local line (still one line per LWW stamp, and a
  pre-startup stamp is still never replayed), or hide updates entirely
  — either way the stamp is adopted, so switching back to the marquee
  never replays an old message. One update = **one pass**: the text
  enters entirely off-screen right, scrolls left at ~15 cells/s, exits
  entirely off-screen left, and the slot reverts to the advisor
  suggestion. A pass is keyed by the register's LWW stamp — a rewrite
  replays even with identical text; the same stamp never restarts. A
  stamp from **before this session's first snapshot** never plays at
  all: it is adopted as already-played. While a pass animates the UI
  thread ticks at ~100ms instead of its lazy 1s (a tick only repaints
  when something moved).
  (why: [decisions](decisions.md#marquee-distribution-and-replay-rules))
- **Failure policy.** Every failure — HTTP error, refusal, empty cast,
  malformed reply — is a log line and a skipped tick; never a chat line,
  never user-visible noise. An in-flight call never stacks with the next
  tick, and disabling mid-flight discards the late result. The feature
  logs at **info**: whether it is enabled (at startup and on every
  settings change, with the reason when it is not), each outgoing
  request, the commentator it picked, each call's token usage (input,
  output, cache read/write), and the comment that came back. Skipped
  ticks (paused, file not held, still in flight) log their reason at
  debug. (why: [decisions](decisions.md#commentary-failures-are-silent-and-the-log-is-loud))

**Subtitle display (optional):** the local player's subtitles can be
surfaced in three modes, cycled live with `F2` (Off -> Intermixed ->
Separate pane -> Off) and persisted as a setting. The choice is **local
only** -- never synced (different releases / sub tracks per user are
expected). See [Subtitle Display](#subtitle-display) and
[Player Integration](#player-integration).

**Keybinding bar:** 1-line context-sensitive bar at the very bottom. Shows
available actions for the currently focused pane. Derived automatically from
the active component's keybinding declarations (see [ui-architecture.md](ui-architecture.md)).

**Focus cycling:** `Tab` follows visible pane slots in markup order (bundled:
Chat, Series, Users, Playlist); Shift-Tab reverses it. Hidden or zero-sized panes
leave the focus ring without losing their controller state.

**Mouse support:** a left-click focuses the pane under the pointer and,
in the list panes, simultaneously selects the clicked row (the seeders
line and other non-selectable rows are ignored). The wheel scrolls the
pane under the pointer only when that pane is **already focused** (the
chat scrolls its log, list panes move their selection like Up/Down);
over an unfocused pane it is ignored. The one exception is the separate
[subtitle pane](#subtitle-display): the wheel scrolls its log whenever the
pointer is over it (its title shows the offset, e.g. `Subtitles (-6)`). It
also accepts click/Tab focus, keyboard scrolling, and shared search.
(why: [decisions](decisions.md#wheel-scrolls-only-the-focused-pane))
Clicking never activates a list row (no double-click Enter); click-driven
actions are limited to the Series pane's top-line mode tabs (`The List`,
`Recent`, `All` — also cycled with `m`) and the chat [spoiler](#chat) reveal
(whose key equivalent is `/reveal`). **Resizable panes:** the four pane boundaries
(chat | right column, Series/Users, Users/Playlist, and chat/subtitle
pane when shown) are splitters — press on the shared border cells and
drag. Each pane keeps a minimum 10% share, the Series/Users splitter
trades rows between those two only (the playlist boundary stays put),
and the layout is persisted on release (`layout_sizes`, basis points)
as a revision-keyed local display preference. The old `pane_layout` values
are imported once for the bundled layout. There is no key equivalent for
resizing. Mouse events are ignored while a modal is open, except in
the settings modal, where a left-click selects the row under the pointer
(again without activating it) and media roots can be dragged.
Keyboard-only terminals lose nothing — every mouse action has a key
equivalent, with one exception: chat text selection (below) is
mouse-native.
(why: [decisions](decisions.md#mouse-actions-have-key-equivalents-except-resize-and-selection))

**Drag to reorder:** pressing on a playlist entry (not `[Add File]` or
`[Add Series]`) or
a settings media root and dragging moves it, like repeated `J`/`K`. While
the button is held, the list holds still and the entry is drawn,
highlighted, at the row under the pointer. Moving the pointer out of the
list sideways keeps the drag going, and moving past the top or bottom
edge drops the entry at the first or last visible position. There is no
auto-scroll, so a drag reaches only the rows visible at the press. On
release the move is applied once: one playlist mutation, or one change
to the settings draft. Releasing on the pressed row, or with the entry
back where it started, changes nothing. Any other input during the drag
(a key, paste, resize, or modal) cancels it. A media root moves only among the media
roots. The cursor follows the dropped entry.
(why: [decisions](decisions.md#drag-to-reorder-previews-and-commits-once))

**Chat text selection:** click-and-drag over the chat log selects text
for copying. Releasing the button **copies immediately** to the system
clipboard (`arboard`; local machine only — over SSH the copy quietly
degrades). On X11 both selections are written — CLIPBOARD for Ctrl-V
and PRIMARY for middle-click / Shift-Insert. No copy key is involved.
A drag within one message selects a char range and copies it verbatim,
exactly as displayed (a hidden spoiler copies as its scramble). A drag
that crosses a message boundary snaps to whole lines and copies them
in the irccloud log format — `HH:MM:SS <nick> body` (`* nick body` for
actions; day separators are skipped) — and a selection is always one
of those two shapes, never a mix. The reverse-video highlight is held
for 5 seconds after release; while held, Shift-Up/Down extend the
selection one whole line at a time (a partial selection first widens
to its whole line), re-copying on each step. Any other key or click —
or the timeout — dismisses the highlight; the clipboard keeps the last
copy. A motionless click never touches the clipboard.
(why: [decisions](decisions.md#chat-selection-copies-on-release-with-no-copy-key))

### Oracle

The **oracle** is a headless utility client that answers questions
asked in chat. It runs as `dessplay --oracle` on the rendezvous host,
under the username `oracle`.

- **Trigger.** A chat line that starts with `oracle:` (case-insensitive,
  leading whitespace allowed) and has a non-empty question after the
  prefix. `/me` actions and the oracle's own lines never trigger. The
  name tab-completes like any user's, and in an empty input box `Tab`
  produces exactly `oracle: `.
- **Only new questions.** Nothing is answered before the client has
  adopted the server's state. The first adopted view is the baseline:
  everything already in chat is history. After that a line is
  identified by its content (sender, timestamp, text), never by its
  position in the list. Questions more than 5 minutes old are ignored,
  and that cutoff never moves backwards. A reconnect or restart
  therefore never re-answers anything
  (why: [decisions](decisions.md#oracle-answers-only-questions-that-arrive-while-it-watches-2026-09-23)).
- **Context.** Each question goes to the
  [Anthropic model](#anthropic-model) at medium effort. The request
  carries:
  - the now-playing series, episode number, filename and approximate
    position (the freshest synced position for that file)
  - the last 50 chat lines, question included, with a
    `--- now playing changed from X to Y` marker wherever the
    now-playing file switched inside that window. X and Y name the
    series, episode and filename when known, or `nothing`. A marker sits
    at the switch's timestamp, so the model can tell talk about the
    previous episode from talk about the current one. Only switches the
    oracle watched happen count: the state at adoption is a baseline, the
    last 16 are kept in memory, and a restart forgets them
    (why: [decisions](decisions.md#oracle-marks-now-playing-switches-in-its-chat-window-2026-09-26)).
  - the question itself
- **Grounding.** The request enables Anthropic's server-side
  `web_search` and `web_fetch` tools. They fetch and condense pages on
  Anthropic's side, so the client never parses HTML
  (why: [decisions](decisions.md#oracle-uses-server-side-web-tools-2026-09-23)).
- **Search budget.** Each answer may use at most 16 searches and fetches
  combined, counted across `pause_turn` continuations. Once the budget
  is spent, the oracle sends no more continuations. It sends one wrap-up
  request, a mid-conversation system message telling the model to answer
  from what it has, and nothing after that. Tools and the system prompt
  never change mid-answer, so the request prefix stays byte-identical.
  Continuations are also capped at 16 regardless of tool count.
- **Answers.** The prompt asks for chat-sized plain text, usually one to
  three sentences. It forbids spoilers past the current episode, even
  when a fetched page contains them: if an honest answer would spoil,
  the oracle says so and declines. The reply is the trailing text of the
  model's turn. Citation metadata is dropped and no sources are listed.
  It is posted as ordinary chat, split on blank lines, at most 4
  messages and 1200 characters in total, with `…` marking any cut.
- **One at a time.** One question is in flight at a time. Up to 3 more
  wait in a queue; anything beyond that is dropped with a warning.
- **Failures.** The asker should never be met with silence. Any failure
  posts one line, "Sorry, I couldn't look that up just now." A refusal
  posts "Sorry, I can't help with that one." Details go to the log at
  warn.
- **Role and key.** The oracle connects with the Seeder role, so it
  never gates playback and appears on the Users pane's seeders line. It
  serves no files. Like a seeder it persists nothing and is configured
  by flags and environment only. Its API key comes from
  `ANTHROPIC_API_KEY`, which is separate from the client-provisioned
  `anthropic_token`
  (why: [decisions](decisions.md#oracle-is-a-separate-headless-node-2026-09-23)).

### Pane search

`Ctrl-F` opens search in Chat, Series (all three modes), Users, Playlist,
Subtitles, and the log viewer. `/` also opens search in panes without a text
field; in Chat it remains ordinary command text. Ctrl-F uses the distinct
legacy control byte and requires no enhanced keyboard protocol. Terminal
shortcuts configured to intercept it can still prevent delivery.

All local searches use case-insensitive Unicode character subsequences:
query letters must occur in order, ignoring query whitespace. Complete query
words occurring in order rank above contiguous word substrings, which rank
above scattered letters. Within a class, smaller gaps, earlier starts, and
shorter candidates rank first; equal scores retain the source order.

Collection panes use one shared search dialog. Type or paste to search,
Up/Down and PageUp/PageDown select ranked matches, Enter selects the source
item, and Esc closes search. Search selection alone never plays, deletes, or
edits an item. The List includes collapsed groups and alternate Nero titles;
choosing a result expands its group. Users includes online and known-offline
interactive users. Recent/All search spans all franchises. Dialogs search the
source snapshot taken when opened and resolve stable identities when accepting;
a vanished result does not trigger an action on a replacement row.

Chat search replaces the conversation with ranked results in the chat pane,
preserving the message draft, its cursor, and the conversation's scroll position.
Up/Down and PageUp/PageDown select results in relevance order, stopping at the
ends. Enter closes search and restores the chronological conversation with the
selected message centered vertically, clamped at the ends of history. Esc closes
search and restores the previous conversation position. An empty result set
cannot be accepted. Result rows show timestamps, senders, and message bodies;
spoilers remain concealed and image previews return with the conversation.

Query edits appear immediately; matching runs after one second without a text
edit. Further text edits restart the delay; editor cursor motion does not.
While pending, the title says so and the previous query's results remain active,
including on incoming message refreshes. Clearing the query restores all results
after the same delay. Enter and result navigation apply pending edits first;
Enter accepts the best match, while navigation moves from that match. Esc cancels
pending work. The title shows the result count and the selected row is highlighted.
Search includes sender names, timestamps, and message bodies (including local and
intermixed subtitle lines), excludes day separators, and tracks message
identities across incoming messages, compaction, and resizing. Mouse wheel moves
the result selection while searching.

The separate subtitle pane participates in Tab order when visible and accepts
click-to-focus. Its search chooses a retained cue to scroll into view. Log search
chooses a retained log line. Neither search fetches older history from disk or
the network. File add/map search keeps recursive type-to-search and directory
navigation, using the same fuzzy matcher and relevance order. Remote AniDB and
Nyaa queries retain their service-specific search behavior.

(why: [shared search](decisions.md#shared-pane-search-2026-09-14),
[ranked chat results](decisions.md#chat-search-uses-ranked-results-2026-09-15))

### Terminal frame presentation

Every production redraw, including startup, input, timer updates, and resize,
uses synchronized output (DEC mode 2026). Frame output and cursor updates are
bracketed by begin/end commands on the same output stream, and the end is
flushed before waiting for input. Error and unwind paths attempt to release
synchronization. Supporting terminals display the completed frame atomically;
other terminals retain ordinary incremental output. The renderer continues to
send only changed cells.

(why: [decisions](decisions.md#chat-search-pause-and-terminal-frame-boundaries-2026-09-15))

### Keyboard Shortcuts

| Key | Context | Action |
|-----|---------|--------|
| `Ctrl-C` | Any | Quit |
| `Shift-Up` / `Shift-Down` | Held chat selection | Extend the selection one whole line up/down (re-copies) |
| `Ctrl-R` | Any | Toggle your own ready/unready (clears a manual pause; flips the now-playing series from NotWatching back to Maybe -- does **not** commit to Watching) |
| `Tab` | Any | Cycle visible panes in layout order, including Subtitles when separate |
| `Tab` | Chat | Complete a username if the end of the input is a prefix of one (see below); otherwise cycle focus |
| `Shift-Tab` | Any | Cycle visible panes in reverse layout order (never username-completes) |
| `F2` | Any | Cycle subtitle mode: Off -> Intermixed -> Separate pane (persisted) |
| `F3` | Any | Open the settings screen (also `/settings`) |
| `Enter` | Chat | Send message (or execute `/command`) |
| `Esc` | Chat | Clear input |
| `Backspace` | Chat | Delete character before cursor |
| `Delete` | Chat | Delete character after cursor |
| `Ctrl-W` / `Ctrl-Backspace` / `Alt-Backspace` | Chat | Delete word before cursor |
| `Ctrl-T` | Chat | Transpose the two characters around the cursor (readline-style) |
| `Left` / `Right` | Chat | Move cursor |
| `Ctrl-Left` / `Ctrl-Right` (or `Alt-`) | Chat | Move cursor by word |
| `Home` / `End` (or `Ctrl-A` / `Ctrl-E`) | Chat | Move cursor to start/end of line; plain `End` while scrolled back (cursor already at line end, or empty input) jumps to the newest message |
| `m` | Series | Cycle mode: Recent Series -> All Series -> The List |
| `s` | Series (All mode) | Toggle sort: by title <-> by year |
| `s` | Series (List mode) | Toggle sort: recency <-> alphabetical |
| `Ctrl-F` | Any content pane / Logs | Open fuzzy search |
| `/` | Series / Users / Playlist / Subtitles / Logs | Open fuzzy search |
| `Esc` | Search | Close search and restore the pane/editor |
| `PgUp` / `PgDn` | Series | Move the selection by a page |
| `Enter` | Series | Browse franchise (episode browser or file browser) |
| `Enter` | Series (List mode) | Jump to next episode / open entry |
| `e` | Series (List mode) | Edit entry (modal) |
| `n` | Series (List mode) | Edit the entry's `nero_name` (minimal single-field editor; empty clears) |
| `l` | Series (List mode) | Link entry to AniDB (search modal) |
| `Enter` | Episode Browser | Select season (cursor on its first unwatched row — for a multi-copy episode, on the copy whose name is nearest the file actually played for the previous episode, else its header) / add as Series entry (or retarget existing Series entry); no-op on a header row |
| `f` | Episode Browser (Add) | Add the selected episode/copy as a standalone File entry instead of a Series entry |
| `w` | Episode Browser | Cycle the group watched flag: the selected file, or every copy of the episode on a header row; marking moves the cursor to the next episode. On a season row: mark every known file of the season (unmark, if all already show watched), behind a y/n confirmation |
| `y` / `Enter`, `n` / `Esc` | Confirm | Answer a confirmation (other keys are ignored) |
| `PgUp` / `PgDn` | Episode Browser | Move the selection by a page |
| `Esc` / `Backspace` | Episode Browser | Go back (episodes -> seasons, preserving season cursor -> close) |
| `Enter` | File Browser | Open directory / choose file (add or map) |
| `Backspace` | File Browser | Up one level (from the roots listing, close); while searching, delete a search character |
| `Esc` | File Browser | Cancel; while searching, clear the search |
| _printable_ | File Browser (add / map) | Type-to-search the library recursively (root-relative paths, directories first); not in the directory picker |
| `Tab` | File Browser (add / map) | Toggle sort: alphabetical <-> newest mtime first (persisted); not in the directory picker |
| `PgUp` / `PgDn` | File Browser | Move the selection by a page |
| `s` | File Browser (directory picker) | Select the current directory |
| `a` | Users | Mark selected user as Away (or clear an Away you set) |
| `n` | Users | Mark selected user NotWatching for the now-playing series (works on a known-offline row too) |
| `Enter` | Playlist | Play selected entry (bumping a `N = 0` Series to `1`; opens Episode Browser on an already-playing or parked Series; opens File Browser on `[Add File]` and Series Picker on `[Add Series]`) |
| `e` | Playlist | Open Episode Browser to pick a different season/episode/variant for the selected Series entry (without switching now-playing to a non-playing entry; if already playing, reloads paused on file change) |
| `+` / `=` , `-` | Playlist | Increment / decrement the selected Series entry's evening episode count `N` (`0..=20`; `0` pauses/parks it) |
| `a` | Playlist | Insert after selected entry: opens Series Picker on a Series entry (or `[Add Series]`), Episode Browser on an AniDB-linked File with browsable episodes, else File Browser (or `[Add File]`) |
| `n` | Playlist | Search Nyaa for a single-file anime torrent; reopen to manage/cancel active imports |
| Paste | Playlist | Add a pasted existing-file path (insert after selected entry); any other paste goes to the chat input instead |
| `d` | Playlist | Remove selected entry |
| `w` | Playlist | Cycle the selected entry's series watch state: Maybe -> Watching -> NotWatching (commit first: the common press happens mid-show; works on Series entries even at `N = 0`) |
| `J` / `K` (or `j` / `k`) | Playlist | Move selected entry down/up (cursor follows the entry) |
| `A` | Playlist | Archive selected cached file (or every downloaded cached episode in the selected Series entry) into the download root |
| `M` | Playlist | Manually map selected file (or Series head file) to a local file |

Note: there is no `q` to quit -- too easy to hit while typing in chat.

---
## Network Protocol

### Overview

- **Transport**: QUIC for all communication
- **Topology**: Hub-and-spoke for everything -- state sync and file transfer
  both flow through the server (file transfer as relayed peer messages; there
  are no client-to-client connections)
- **Sync model**: `crdts` crate CRDTs synced via server -- see [sync-state.md](sync-state.md)
- **Wire protocol**: QUIC streams + datagrams, postcard serialization -- see [network-design.md](network-design.md)

### Rendezvous Server

Runs on the NAS (home server, NixOS; reachable at dessplay.brage.info,
unmetered 250Mbit up / 5Gbit down, dual-stack). Separate binary
(`dessplay-rendezvous`), colocated with the primary seeder process, which
connects over loopback. Responsibilities:

1. **Central coordinator**: All state sync flows through the server
2. **Peer list distribution**: Clients receive list of other peers,
   including role and presence state
3. **Presence tracking**: Detecting lost/departed clients and pushing updates
   (see [Presence](#presence))
4. **Relay**: Forward all file transfer traffic between peers (there are no
   client-to-client connections; see [network-design.md](network-design.md))
5. **Compaction**: Scheduled daily (default 12:00 UTC, `--compact-at`,
   configurable). Compacts state, increments the epoch, and broadcasts the
   fresh snapshot to all connected clients, which adopt it like a
   stale-epoch reconnect. See [sync-state.md](sync-state.md).
   (why: [decisions](decisions.md#compaction-hour-and-server-placement))
6. **AniDB lookups**: Enriching playlist items with series/season/episode
   metadata, and fetching the relations graph for franchise grouping —
   plus the AI short-title curator (see The List), whose Anthropic token
   is provisioned over the wire by whichever client holds one
7. **Authoritative actions**: EOF -> next file transitions, server actor ID for
   seek authority, watched flags, List next-episode auto-advance

**Authentication**: Password entered on first client launch, sent in plaintext
over TLS-encrypted QUIC. Server configured via `--password-file` or env var.
Failed passwords are throttled per source address (an IPv6 /64 counts as one
address): five back to back, then one a minute. A throttled attempt is refused
with `AuthFailed` without its password being checked. (why: decisions.md,
"Failed passwords are throttled per address")
Until a connection authenticates, the server reads one control frame of at
most 4 KiB from it and nothing more, and lets it have at most 64 KiB in
flight; authentication lifts both limits. (why: decisions.md, "An
unauthenticated peer gets a handshake's worth")

**One peer never holds up another**: everything the server sends a
connection goes into that connection's own queue, written out by its own
writer, so a client that reads slowly or not at all delays only itself.
Datagrams skip the queue. A control connection whose queue passes 64 MiB
(a relay stream's, 4 MiB) is closed as not reading; a real client
reconnects and resyncs from a snapshot. A frame always goes into an empty
queue, however large. (why: decisions.md, "One peer never holds up
another")

**TLS**: TOFU (Trust On First Use) -- server generates a persistent self-signed
cert; clients store and verify the fingerprint on subsequent connections.

### Time Synchronization

NTP-like protocol to establish shared clock:

1. Client sends timestamp `t1`
2. Server responds with `t1`, server time `t2`, response time `t3`
3. Client receives at `t4`
4. Calculate offset and round-trip time
5. Repeat periodically to maintain sync

All state timestamps use this shared clock. UI animation does not: the
TUI's animators run on a local monotonic clock and use shared/wall time
only for display and message identity (see ui-architecture.md).
(why: [decisions](decisions.md#ui-animation-on-a-local-monotonic-clock))

### State Sync Protocol

Full details in [sync-state.md](sync-state.md). Summary of replicated data types:

Read-only map traversals borrow entries without constructing mutation contexts.
Writes retain the CRDT's causal-context API; resolved views and serialization
keep the same contents and ordering
(why: [decisions](decisions.md#borrowed-crdt-map-traversal-2026-09-12)).

| Data | CRDT Type | Notes |
|------|-----------|-------|
| Playlist | `Map<Ed2kHash, LwwCell<Option<PlaylistFileState>>>` | `Identifier`-based ordering; includes size and duration; `None` = removal tombstone (purged at compaction) |
| Watched flags | `Map<Ed2kHash, LwwCell<bool>>` | Server-only writes (at EOF, or a manual `MarkWatched` request from the episode browser) |
| Now Playing | `LwwCell<Option<Ed2kHash>>` | Standalone register; server writes on EOF |
| Seek Authority | `LwwCell<SeekAuthority>` (`Server \| User(UserSeek { user, file, event_at, from_millis, to_millis }) \| Laggard(file) \| Anchor { user, file }`) | Standalone register; last seeker is position authority, with the explicit user action that granted it; the server writes Laggard/Anchor after an outage pause (see [Presence](#presence)) |
| Playback intent | `LwwCell<PlaybackIntent>` (`Playing \| Paused`) | Standalone register; users write on play/pause, server forces Paused on lost-while-paused/outage-grace-expiry/graceful-quit/EOF-advance (not on the timeout-ladder Departed promotion) |
| Series preference | `Map<(UserId, ListEntryId), LwwCell<SeriesPreference>>` | Compound key, keyed on the List entry (not AniDB id -- see [Series Identity](#series-identity)); `SeriesPreference { state: Watching \| NotWatching \| Maybe, set_by: Option<UserId> }`, absent entry = Maybe; any user may write |
| Manual override | `Map<UserId, LwwCell<Option<ManualState>>>` | Per user; Away writable by anyone |
| Acknowledged absent | `GSet<(Ed2kHash, UserId)>` | Per-file one-shot: play past a committed-absent user; cleared on compaction |
| File availability | `Map<(UserId, Ed2kHash), LwwCell<FileAvailability>>` | Compound key |
| AniDB metadata | `Map<Ed2kHash, LwwCell<Option<AniDbMetadata>>>` | Server-authoritative; spans every file any client has indexed, not just playlist entries |
| File catalog | `Map<Ed2kHash, LwwCell<FileCatalogEntry>>` | Server-authoritative; filename + size from the lookup request, duration filled lazily; lets a client add a file it doesn't hold |
| Series relations | `Map<AniDbSeriesId, LwwCell<SeriesRelations>>` | Server-authoritative; franchise graph |
| The List | `Map<ListEntryId, LwwCell<SeriesListEntry>>` | Any peer; never pruned |
| List next-ep | `Map<ListEntryId, LwwCell<NextEpState>>` | Any peer; server auto-advances |
| Lookup requests | `GSet<FileHashInfo>` | Clients insert (playlist + library scan); cleared on compaction |
| Chat | `GList<ChatMessage>` | Grow-only ordered list; trimmed on compaction (server archives full history) |
| Playback position | `Map<UserId, LwwCell<PlaybackPosition>>` | Per user, high frequency, datagram-only transport |
| Marquee | `LwwCell<Option<MarqueeMessage>>` | Written by the commentary-running client; every client scrolls it on update; cleared at compaction |

All registers are `LwwCell<V>` — DessPlay's own max-merge LWW register
(why: [decisions](decisions.md#lwwcell-instead-of-crdtsmvreg)).
`ActorId` type parameters omitted from the table for brevity -- all CRDTs
use `ActorId` as the actor type. See [sync-state.md](sync-state.md) for
the full `Lww<V>` design.

Whether the video actually plays is **derived**: it plays iff playback
intent is Playing and no interactive user blocks -- see
[Playback Rules](#playback-rules) for who blocks and why the intent
register exists.

### Chat Protocol

Chat is a `crdts::GList` (grow-only list) of (sender, text, timestamp)
messages. New messages are
sent through the server; the CRDT handles ordering and deduplication.
The [system messages](#system-messages) are local-only and derived
per-client, *not* in this GList; the one exception is the player-crash
notice, which the crashing client writes as an ordinary chat message (so
it persists and reaches late joiners).

---

## File Management

### Media Roots

User configures a list of directories to search for media:

```
media_roots = [
    "/home/user/anime",
    "/mnt/nas/shows",
    "/home/user/Downloads"
]
```

Stored in local SQLite database, editable via settings screen.

### Media Library Scanning

Clients keep a **library index** of every file under their media roots. The
franchise browser shows the group's collective collection and can add any
of it -- not just files already in the playlist. The index reuses the
`hash_cache` table (path -> ed2k root + per-block hashes, keyed by
`(mtime, size)`).

- **At startup** the client walks every media root, `stat`s each file, and
  hashes anything new or changed (a path missing from `hash_cache`, or whose
  `(mtime, size)` disagrees). Unchanged files are a cache hit -- no re-read.
- **Periodically** the client re-walks the roots and re-hashes only changed
  files. Interactive clients rescan about once a minute; a seeder rescans
  once a day.
- **Between walks, the client watches the media roots** (inotify, FSEvents;
  seeders too). Each directory a walk reads gets its own non-recursive
  watch, refreshed after every walk. An event that may mean a new file
  (a video or directory created or renamed in, a video finished writing or
  re-stamped, or the backend reporting dropped events) triggers a walk once
  events have been quiet for ~1s, or ~5s into a steady trickle. A walk
  requested while one runs follows it rather than being dropped. Watching
  is best-effort: a directory it can't register (watch limit, permissions)
  or a filesystem that delivers no events (network mounts) waits for the
  periodic walk, which stays the authority
  (why: [decisions](decisions.md#media-roots-are-watched-as-well-as-walked)).
- **A new or changed file is hashed only once it has settled**: its
  `(mtime, size)` has held still for 10s. An mtime already 10s in the past
  counts as settled at once; an mtime in the future (another machine's
  clock) counts only once the client has itself seen the stamp hold for
  10s. The hash records the stamp it was taken under only if that stamp
  held from the walk through the end of the read; a file that changed in
  between goes back to settling and is neither cached nor announced.
  Every hash that reaches the hash cache follows the same rule, and a
  playlist add of a file that changes while it is hashed fails with "add
  it again once it has finished copying".
- **Hashing yields to transfers.** While transfer traffic (serving or
  downloading) is active, scan hashing defers, resuming ~10s after the
  traffic goes quiet. The walk itself (stat-only) still runs. One
  exemption: a walked file whose name matches an unmet playlist entry is
  resolved (and so hashed) immediately, even during transfers (see
  [Download Cache](#download-cache-and-retention), "a local copy trumps
  the download").
  (why: [decisions](decisions.md#scan-hashing-yields-to-transfers))
- **The walk also reconciles disappearance per media root.** If at least one
  previously indexed file in a root still exists, the root is online and
  missing sibling rows are removed immediately. If *none* of that root's
  recorded files exists, the client retains the hashes indefinitely and
  marks the root vanished. Vanished rows are hidden from library
  browsing/search and lookup announcements and are not advertised as
  locally available. When any recorded file returns, matching `(mtime, size)`
  rows reactivate without re-hashing and genuinely absent siblings are pruned.
  Rows outside media roots (the download cache) remain governed by their own
  startup reconciliation.
  (why: [decisions](decisions.md#vanished-roots-and-the-removed-root-grace-period))
- Removing a root from the effective runtime root list hides it immediately
  and starts a **seven-day grace period**. Re-adding the identical path within
  that window preserves its hashes; after seven days the root record and its
  index rows are deleted. A configured-but-vanished root never expires.
- For every indexed hash that lacks metadata in the synced state, the client
  inserts a `FileHashInfo` (hash, size, filename, mtime, and a title-like
  containing-directory `series_hint`) into the
  `lookup_requests` GSet -- the same "please look this up" set the playlist
  uses, fed by the whole library. Library requests always carry both the
  mtime and the directory hint. The server de-duplicates per hash, and the
  `anidb_queue` table records what has already been checked across clients.
  (why: [decisions](decisions.md#library-wide-lookup-requests-and-anidb-load))

Active hashing surfaces progress like any other long-running work (see
[UI Principles](#ui-principles)); a quiet rescan that finds nothing new is
silent. Since this populates `hash_cache` ahead of time, resolving a file on
playlist-add is usually an instant cache hit rather than a fresh hash.

This is what makes "add a file you don't have" possible: the server records
each looked-up file's identity (filename + size, from the lookup request) in
the broadcast **file catalog**, so a client that has never held the file can
still construct a playlist entry for it and download it. See
[Lookup flow](#parsing-files-to-seriesseasonepisode) and the file catalog in
the [State Sync](#state-sync-protocol) table.

### File Matching

A playlist entry is matched to a local file **by content hash**. The ed2k
root is the file's identity; the filename recorded in the entry is display
metadata and a scan-priority hint, never the match key. Any local file with
the right hash — whatever its name, wherever it sits — is a viable copy.

When a playlist item is added (or an entry re-resolves):

1. **Look the entry's hash up in the library index** (`hash_cache`). Every
   live row — media roots and the download cache alike — whose ed2k root
   equals the entry's hash is a match: store its path, the entry is Ready.
   Rows under a vanished root don't count (see
   [Media Library Scanning](#media-library-scanning)); a row whose
   `(mtime, size)` no longer agrees with the disk is stale, not evidence;
   and the row must be **visible** — inside a current media root, the
   download cache, or a manual-mapping path. A removed root's rows are
   hidden from matching (and serving) the moment the root is removed, even
   though they are retained through the seven-day grace.
2. **If the index holds no match**, search the media roots for a file with
   the entry's exact basename and hash it now. This is the only on-demand
   hashing resolution ever does. A name match with the wrong hash is a
   different encode: it goes to the mismatch re-check watcher (see
   [Content Hash](#content-hash)), not to Ready.
3. **Otherwise: Missing** (red in UI), and the entry's hash joins the
   **wanted set**. Whenever a hash subsequently enters the live index — a
   scan hashes a new or changed file, a vanished root's rows reactivate, a
   download completes — it is checked against the wanted set and the entry
   adopts the copy on the spot, by hash, whatever the file is named.

Resolution never walks the disk hashing candidates. The basename search in
step 2 is an optimization; missing it is never load-bearing.
(why: [decisions](decisions.md#resolution-reads-the-index-instead-of-hashing-candidates))

*Implementation note:* this requires the index to answer by-hash lookups
(`hash_cache` is keyed by path; a reverse map or SQL index on the root
serves step 1 and the wanted-set check in step 3).

The adder fills in the entry's `size_bytes` and `duration_millis` (they have
the file, so both are cheap to read). Size lets downloaders compute chunk
counts; duration drives the bitrate-based unpause rule and the watched
threshold for files still downloading.

### Download Cache and Retention

Files retrieved from peers are written to the **download cache**
(`$XDG_CACHE_HOME/dessplay/files/`), **hash-named** (`<cache>/<ed2k-root>`).
They are never automatically promoted into a media root.

**The cache is hash-addressed, and the filesystem is the source of truth.**
The `cache_entries` table is an index over the cache, not an authority. At
**startup the file actor reconciles `cache_entries` against disk**:

- A row whose file is gone or whose size disagrees is pruned (along with its
  `hash_cache` row). The playlist entry then re-resolves to Missing and
  re-downloads.
- A surviving row is re-registered as a servable copy.
- The reconciliation also **sweeps orphans** — hash-named cache files with
  *no* `cache_entries` row. Orphans **older than a week by mtime** are
  deleted at startup; anything more recent is left alone.

(why: [decisions](decisions.md#cache-reconciliation-and-the-orphan-sweep))

Resolution then finds a cached download like any other local copy — by
hash, through the index (see [File Matching](#file-matching)); the cache
being hash-named additionally lets `<cache>/<hash>` be checked directly,
with no index row needed. Two **runtime guards** cover deletions that
happen mid-session rather than between runs: a player load failure
(file gone under us) and a serve-time absence (a peer asks for a file we no
longer hold) both drop the local copy, prune its bookkeeping, and flip the
file to Missing so it re-resolves.

The serve-time answer distinguishes circumstance from identity:

- A solicitation for a file the session has not *registered* yet is
  recovered from the library index: a live, visible row bearing the hash is
  a genuine copy, adopted and served on the spot.
- Only when nothing on disk backs the advert does the holder answer
  **nothing** and retract its own Ready (Missing). The requester's source
  refresh then drops it, and re-adds it if a copy later re-resolves.
- `CannotServe` is reserved for a definitive identity mismatch (e.g. a
  manual mapping to a different encode). A transient "not right now" must
  never be answered with it.

(why: [decisions](decisions.md#serve-time-answers-nothing-versus-cannotserve))

**Retention** (`cache_retention`, per client): a cached file becomes
*evictable* once it is no longer needed — either it has been watched (85%
rule, or it sits behind the group's progress via the watched flag) **or it
is no longer referenced by the playlist at all**. An evictable file is
deleted `cache_retention` after its last access. Special values:

- `0`: deleted at the next eviction pass after watching -- the
  "small laptop" setting; nothing accumulates
- `infinite`: never deleted -- the NAS/seeder setting

Eviction passes run at startup and on EOF-advance. The now-playing file and
queued unwatched playlist entries are never evicted, regardless of retention.
Passes are additionally **gated on adoption**: no eviction runs until a
synced state has been loaded from disk or adopted from the server this
session (the sync actor's `adopted` watch).
(why: [decisions](decisions.md#eviction-rules-unreferenced-files-and-the-adoption-gate-2026-08-21))

**Archive**: an explicit action (`A` in the playlist pane) that moves a cached
file under the download root (the topmost media root). The default **Archive
subdirectory** setting produces `[Series name]/[Original filename]`; when
disabled, the destination is `[Original filename]` directly under the root.
This is the deliberate "keep this in the library" decision; retention is the
default "it was just for the watch party" path. There is no `Season #`
level. Both the series-name and filename components are sanitized.
(why: [decisions](decisions.md#archive-layout-has-no-season-level))

**Auto-archive** (the **Auto-archive watched** setting, default off) makes
the personal watch record the archive trigger: the moment a cached file
crosses the 85% rule (see [Watch Tracking](#watch-tracking)) it is archived
exactly as `A` would, with the same series-name/filename destination. A
file watched off a still-downloading partial is archived when its download
completes. Only cache-only files qualify; a library file or an
already-archived one is silently skipped. The group's watched flag (the
`w` key, EOF-advance) is *not* a trigger. Auto-archive always precedes the
EOF-advance eviction pass, so `cache_retention: 0` and auto-archive
compose: watched files are moved, never deleted. The archive policy —
subdirectory layout and the auto trigger — is owned by the file actor and
pushed on settings save.
(why: [decisions](decisions.md#auto-archive-trigger-and-ordering))

An archive moves a file the player may have open. A same-filesystem rename
completes inline and the open handle follows; a cross-device move copies in
a background task, with the cache copy left servable until the copy lands,
then re-keys the bookkeeping and deletes the source. The eviction pass
skips a file whose copy is in flight. The session follows the move in its
own bookkeeping — resolution and loaded path — **without reloading** the
player.
(why: [decisions](decisions.md#archiving-an-open-file-without-a-reload))

Cache-only files (those with a download-cache row, i.e. not yet in a media
root) are flagged in the playlist pane with a dim **`temp`** marker in its
own table column (reserved only while some row is cache-only; the playlist
renders as a table — filename, `temp`, watch state — so an over-long
filename truncates rather than pushing the tag columns off the pane); `A`
only acts on such rows (on a Series entry, `A` archives every queued episode
with a `temp` marker). Archiving moves the file into the library, so the
marker clears — that is the success feedback. Both success and failure
also post a local-only system line to the chat pane ("Archived …" / "Archive
failed (…): …"); these notices are local, not synced.

**A local copy trumps the download.** A file being fetched from peers can
land locally through another channel mid-transfer (e.g. a bittorrent
download racing the prefetch). The library walk (stat-only, so it runs
even while transfers defer scan *hashing*) spots a new file bearing
the name of an unmet playlist entry and resolves it immediately. Resolve
hashes outside the scan deferral, and a copy still being written lands in
the mismatch re-check, verifying seconds after the write finishes.
A verified copy cancels the peer download (sources are told to drop our
in-flight chunk requests; the partial cache file is deleted) and the entry
resolves Ready at the local path. The scan also adopts by **hash**: a
matching file under a *different* filename, invisible to the name-based
walk trigger, is adopted when its scan hash comes in. Every "a local
copy turned up" channel — resolve, scan adoption, a completed
[browse import](#bittorrent-downloads), and a manual mapping — funnels
through one adoption seam. The manual mapping joins the seam **on content
confirmation**: the mapping is filename-trusted for the user's own
playback and resolves Ready immediately, but the copy is adopted and the
redundant download cancelled only once its background hash proves the
content matches the entry. A browse import cancels the peer download
*before* placing its payload in the cache (both share the hash-addressed
cache path), and an import of a file **already held under a media root**
finishes against the library copy instead of demoting it to a
retention-evictable cache row.
(why: [decisions](decisions.md#one-adoption-seam-for-local-copies))

**Pre-fetching**: a client with downloading enabled wants **every unwatched
file in the resolved playlist window** local — every standalone File entry plus
the `0..=N` episodes currently queued in each Series entry — plus now-playing
itself regardless of the watched flag or `N` (a rewatch is a watch, and lowering
`N` to `0` mid-episode never cancels the active file). Episodes outside
tonight's window (a Series at `N = 0`, or episodes beyond `+N`) are not
eligible for prefetching. Fetch order is **anchored at now-playing**:
files after it in resolved playlist order, nearest first, then files behind it
(nearest-first), lowest priority, deduplicated by content hash. The ordering acts at the **chunk level**
(network-design.md, Scheduling): the per-source request window is one
shared budget filled in this order, so a now-playing advance or a playlist
edit re-targets the running transfers within a tick -- no cancels, no
restarts. **A download exists only while its file is wanted**: a file
that leaves the want-set -- removed from the playlist, dropped from a Series
entry's `N`-episode window, marked watched
(and not now-playing), its series set NotWatching, or auto-download
switched off -- has its download cancelled (sources told to drop our
requests, data streams closed, the partial deleted); a client that
stops wanting a file stops pulling it from whoever holds it. A **watched** entry queued ahead of now-playing does not
prefetch; its rewatch fetch starts when it becomes now-playing. An
interactive client **skips auto-download** for entries whose series it has
marked **NotWatching**. **Maybe** (the default) and **Watching** entries
are fetched normally; a NotWatching file that is already local still loads
(you can mute), it is just never fetched. Seeders fetch every file in the
resolved playlist window, in the same anchored order with watched back-catalog
last (see [Client Roles](#client-roles)).
(why: [decisions](decisions.md#prefetch-anchored-at-now-playing),
[decisions](decisions.md#a-download-exists-only-while-its-file-is-wanted-2026-10-15))

### BitTorrent Downloads

BitTorrent exists in DessPlay for exactly one thing: the Playlist
pane's explicit **browse search** (`n`) — a user types a query, picks one
or more releases by hand, and they download in the background. Missing
playlist files are **never** fetched via torrent: the peer relay is the only
automatic fetch path. Active torrent and seeding state is session-scoped
and does not survive a restart. Local search history persists.
(why: [decisions](decisions.md#bittorrent-is-browse-only-2026-08))

The feature is gated behind the **BitTorrent downloads** setting
(`torrent_enabled`, default **off**). The setting's lifecycle is
**asymmetric**: *enabling* applies at startup (the engine is constructed
then or never), but *disabling* applies **immediately** — saving the
setting removes every seeding torrent (payload files deleted) and cancels
pending imports. Cached copies of *completed* imports are untouched — they
were hardlinked into the hash-addressed cache at verification. Known
limitation: the librqbit session and its DHT socket stay alive until
restart — bounded chatter, no payload traffic. **Seeders run no torrent
path at all.**
(why: [decisions](decisions.md#torrent-setting-default-off-asymmetric-lifecycle-no-seeder-path))

**Search.** The browse search queries nyaa.si's Anime category,
inspects at most the first 20 RSS entries in feed order, and fetches
their torrent metainfo before display so multi-file batches are
excluded rather than failing after selection. Only torrents with at
least one seeder and exactly one safe payload file are listed, with
filename, exact size, release title, and seeder count. During the RSS fetch,
the dialog names that stage; once the entry count is known, a progress bar
counts inspected entries, including skipped, invalid, and failed metainfo.
Only the current request's progress and completion may update the dialog;
editing, replacing, or closing a search invalidates its replies, including
replies for identical query text.

Search history is local to the client, stored separately from editable settings
as the latest 100 distinct nonblank submitted queries, trimmed and newest first.
Opening an empty search displays that history. Up/Down recalls older/newer
queries into the ordinary line editor; Down past the newest restores the draft.
Recalling and editing never changes a stored query until it is submitted.
Enter on the initial history row recalls for editing; it does not search yet.

Space toggles result checkboxes, and Enter submits all checked rows in result
order. With none checked, Enter submits the highlighted result. Tab returns to
query editing, clearing results and checks. While results are shown, typing,
paste, deletion, and readline commands cannot edit the query; Tab is required.
The query cursor is hidden while selecting results. Empty searches, history,
and error responses remain directly editable. Starting a new search also
clears results and checks.
Selected results start independent concurrent imports, each retaining the
playlist anchor captured when the dialog opened. They enter the playlist as
they complete, without waiting for the other selected downloads. The active
import list includes every submitted job immediately, and each can be cancelled
independently. Multi-file torrents remain excluded.
(why: [decisions](decisions.md#nyaa-search-progress-history-and-multiple-selection-2026-09-14))

**Import lifecycle.** The selected torrent has no ed2k identity yet, so
it remains a **local pending import** while it downloads into its own
`<cache>/torrents/import-N/` directory — it is not a playlist entry,
does not advertise availability, and never gates anyone. While pending
(downloading or hashing), if the exact same file is acquired locally
through another channel — a regular P2P download completing, a media-root
resolve or library scan, a browse/paste add, a hash-confirmed manual
mapping, or another Nyaa import — the pending torrent is stopped
immediately and its partial data deleted, without creating a duplicate
playlist entry (matched cryptographically against the `.torrent`'s SHA-1
piece hashes when present, or by exact `(filename, size)` otherwise;
why: [decisions](decisions.md#pending-nyaa-imports-stop-when-acquired-locally-2026-12-22)).
After completion its single payload is ed2k-hashed, hardlinked into the
ordinary hash-addressed cache (`<cache>/<ed2k>`, block hashes cached
for serving), and only then added to the shared playlist — from which
point it behaves exactly like a completed peer download. A failed or
stopped import stays a local notice and never creates a provisional
shared entry.

**Session-only seeding.** A completed import keeps seeding from its
import directory until the app closes, the cached file is evicted
(retention or a lost local copy), or the setting is disabled; upload is
capped by the existing `upload_limit` setting. Seeding does **not** resume
on the next launch. The engine runs with no persistence, nothing about an
active torrent is recorded in SQLite (only search queries persist), and at
startup the file actor sweeps
everything under `<cache>/torrents/` — abandoned import payloads and any
prior version's leftovers — sparing only a directory that still hosts a
registered cache file (the rare failed-hardlink fallback, where the
cached copy lives in the import dir itself).
(why: [decisions](decisions.md#session-only-torrent-seeding))

The engine is librqbit, embedded (one session per process, rooted at
`<cache>/torrents/`, DHT enabled). A session that fails to start
disables the torrent path with a warning; the relay path still works.

The **auto-download** setting (default on) is a coarser switch: turning it
off disables *all* automatic fetching for that client -- both the prefetch
window and the missing now-playing file -- making it a "bring your own
files" participant. A missing now-playing file from a **known** series
then stays Missing (obtain it via a media root or manual map); a missing
file from an **unknown** series resolves to **NotWatching** immediately
rather than waiting on a download that will never arrive. Seeders are
unaffected (they persist no settings and must seed the whole playlist).

**The local-copy offer** (proposal 2026-08-31-local-copy-offer) softens
this corner: when now-playing resolves locally Missing (NotFound *or* a
hash mismatch) for a client with auto-download off, and the user hasn't
marked the series NotWatching, the client offers a modal list of plausible
local copies. Candidates come in two evidence classes, strong first:

- **same episode** — the candidate's synced metadata carries the same
  `(series id, parsed episode number)` as the entry's (the episode
  browser's copy-grouping equivalence; there is no AniDB eid in the
  schema);
- **name match** — a file with *no* episode identity whose filename is
  within a small edit distance of the entry's after normalization
  (lowercased, spaces coerced to underscores). When both names parse an
  episode number they must agree.

A file whose metadata names a *different* episode is never offered.
Selecting a candidate writes an ordinary **manual mapping**
(filename-trusted, never served — see
[Manual File Mapping](#manual-file-mapping)); dismissing keeps the
behavior above. The trigger is derived from state, not hooked on the
advance event, so every arrival channel lands on it — EOF advance,
manual select, startup with the file already missing, a mapping pruned
mid-session — once per file per session (re-armed if the file resolves
and later goes missing again). While the offer is open, the
unknown-series auto-NotWatching write is **deferred** and replayed on
dismissal.
(why: [decisions](decisions.md#local-copy-offer-evidence-classes-and-trigger-2026-08-31))
### Parsing files to series/season/episode

We use the AniDB UDP API, with the understanding that the information may
be incomplete and/or require later updates.
See https://wiki.anidb.net/UDP_API_Definition

Crucially:
- The API is rate-limited. Clients MUST NOT send more than 1 packet every 2
  seconds, and also MUST NOT send more than 1 packet every 4 seconds with a
  burst of 60.
- Server-throttled packets are counted against this rate limit. Throttling is
  unpredictable; on a missing response, the client MUST wait 5 seconds before
  retrying.
- Files SHOULD be re-validated on a reasonable schedule: Every 30 minutes if
  it is less than a day old, every 2 hours if it's less than a week, and so on.
  Files older than 3 months do not need to be re-validated. This is only true
  when AniDB fails to return data for a file.
- Files which *do* have data should still be re-validated, but MUST NOT be
  re-validated more than once per week.
- The code needs to account for the client being turned off most of the time;
  the validation queue needs to be in SQLite, not done by way of sleeps.
- The client id is "dessplay".
- All commands besides LOGIN require first logging in.

All interaction with AniDB is done by the rendezvous server, not the clients.

**Credentials:** the server needs an AniDB account with the "dessplay"
client registered on it. Credentials arrive via `DESSPLAY_ANIDB_USER` /
`DESSPLAY_ANIDB_PASSWORD` (or `--anidb-user`/`--anidb-password`), never
persisted; with no credentials the integration is simply disabled. Note
the UDP API has no TLS: AUTH sends the password in cleartext UDP. The
account is used for nothing else, and AniDB's `ENCRYPT` command remains
future work.

**Lookup flow:**
1. Clients insert `FileHashInfo` (hash, size, filename, and -- when the
   requester holds the file locally -- the file's mtime and a title-like
   containing-directory name `series_hint`) into a
   `GSet<FileHashInfo>` -- a "please look these up" set -- for every file that
   lacks metadata, whether it is a playlist entry or just a file the
   [library scan](#media-library-scanning) found in a media root. Any client
   may request; the server deduplicates, and the GSet absorbs repeated inserts.
   This also re-arms requests after compaction clears the set. (A playlist
   entry a client doesn't hold has neither mtime nor directory hint; the
   request omits both.)
2. The server drains entries from this set into its AniDB lookup queue, and
   **records each file's identity** (filename + size, taken from the request)
   in the server-authoritative **file catalog** (see the
   [State Sync](#state-sync-protocol) table). The catalog is broadcast like any
   other server write and persists across compaction, so every client -- even
   one that has never held the file -- has enough to build a playlist entry for
   it. Duration is not in the request; it is filled lazily (by an owner once
   the file is held, or at download time) and only gates the bitrate-based
   unpause rule until then.
3. On success: server writes full `AniDbMetadata` (series name, ID, episode).
4. On failure (AniDB doesn't know the file): server writes filename-derived
   metadata once -- a later re-validation miss never clobbers real metadata.
   The fallback series name is the requester's `series_hint` (a title-like
   containing-directory name, e.g. `RahXephon` for a file under
   `<root>/RahXephon/Season 1/...`) when one was supplied, else the filename
   minus its extension; no series ID, no episode number
   (why: [decisions](decisions.md#directory-hint-as-the-anidb-miss-series-name)).
   The hint is computed client-side by walking the
   ancestors between the file and its media root, skipping season/disc folders
   and generic containers (`Movies`, `Anime`, ...) and taking the first
   title-like directory; the server stores the first non-null hint reported
   on the `anidb_queue` row. The
   re-validation cadence is an age-based ladder for never-seen files
   (30 min if < 1 day old, 2 h if < 1 week, 12 h if < 30 days, 3 days if
   < 90 days, then never) and weekly for files AniDB knows. **The ladder's
   age is anchored on the *older* of when the server first queued the file
   (`first_seen`) and the file's mtime** (the minimum of the two; mtime
   absent falls back to `first_seen`). Clients supply the mtime in the
   lookup request; the server stores it on the `anidb_queue` row, lowering
   it toward the oldest value reported (a request without an mtime never
   raises it)
   (why: [decisions](decisions.md#re-validation-ladder-anchored-on-file-age)).
5. Either way, the metadata register becomes `Some(AniDbMetadata)` --
   downstream code always has a series name to work with.

**Durability reconciliation:** at **startup the worker reconciles** the
queue against the loaded state: any `anidb_queue` row marked `has_data`
whose hash has no metadata in the loaded state is re-armed (due now,
`has_data` cleared), so it is looked up again. NoData rows are left alone;
they self-heal on their short ladder
(why: [decisions](decisions.md#startup-reconciliation-of-settled-anidb-rows)).

**Directory-hint reconciliation:** each worker pass reconciles the fallback
series name against the learned hint: for every row with a learned
`series_hint`, if the file's metadata is filename-derived and its
`series_name` differs from the hint, the server rewrites it to the hint
(no AniDB call, independent of the settled lookup schedule). Real AniDB
hits are never touched, and a name already matching its hint is left alone,
so this quiesces
(why: [decisions](decisions.md#directory-hint-reconciliation-each-worker-pass)).

CRDT types:
- Lookup requests: `GSet<FileHashInfo>` (cleared on compaction)
- File catalog: `LwwCell<FileCatalogEntry>` keyed by ed2k hash (server-only
  writes; filename + size from the request, duration filled lazily)
- Metadata: `LwwCell<Option<AniDbMetadata>>` keyed by ed2k hash (server-only
  writes)

See [sync-state.md](sync-state.md) for the full `AniDbMetadata` struct.

**Franchise relations:** grouping series into franchises requires AniDB's
relations graph (sequel, prequel, side story). When a file lookup yields a new
series ID, the server queues ANIME lookups for it and walks its relations
recursively (each hop is another rate-limited request, so the graph fills in
over hours -- fine, it's needed for browsing, not playback). Results are
cached in server SQLite and replicated as the server-authoritative
`SeriesRelations` map. Clients build franchise groupings from this map
(connected components over the relations graph); files without a series ID
group by parsed series name as a fallback. Manually linking a List entry also
seeds the walk for its series.

Only **structural** relation edges merge two series into one franchise:
sequel/prequel chains, alternative versions (remakes), and
side/parent/summary/full-story spin-offs (`RelationKind::groups_franchise`).
Crossover and shared-universe edges -- same setting, shared characters, music
videos, and AniDB's catch-all crossover code -- link *related but separate*
works and are ignored
(why: [decisions](decisions.md#only-structural-relations-merge-a-franchise)).

The relations walk pulls in the whole graph -- sequels you don't have,
standalone shows reached through a crossover -- so a series can exist purely
as a relation target with no associated file. Those are filtered from the
view: a franchise member with no known file is dropped from its season list,
and a franchise with no files at all does not appear. Title and year are still
derived from the full component, so "Overlord" stays the franchise name even
when only a later season is held.

**Name search (the AniDbSearch modal):** the server fetches AniDB's daily
**anime-titles dump** (`anidb.net/api/anime-titles.dat.gz`, the
sanctioned approach; at most one download per day) into SQLite and
answers search requests locally: case-insensitive substring over all
titles and synonyms, ranked exact > prefix > substring, one hit per
series. Search requests/results are plain wire messages
(`AniDbSearch`/`AniDbSearchResults`), not CRDT state
(why: [decisions](decisions.md#name-search-through-the-titles-dump)).

### Manual File Mapping

When explicitly invoked:

1. User selects the missing item in playlist
2. Opens file browser
3a. If series & episode number is known, and there is a local match (different
    filename, same series, season & episode): Cursor is placed on this file.
3b. If series is known, and the user has previously used the map function for
    this series: Browser opens to the most recently used directory.
3c. Otherwise, the browser opens to the list of media roots.
4. User selects correct file
5. Mapping stored locally

**Drag-in adoption.** A second, lower-friction route to the same outcome:
if the user loads a file **directly into the player** (drag-and-drop into
the mpv window) whose basename matches the now-playing entry, dessplay
adopts it -- it registers the loaded path as a manual mapping for the
now-playing file, exactly as if it had been picked through the browser.
This clears the Missing/placeholder state, flips `FileAvailability` to
Ready, and loads the real video. It is **filename-trusted, no hash
check** -- the same exemption the browser map gets (see
[Content Hash](#content-hash)). Known trade-off: a same-named *different
encode* dropped in silently desyncs that client from the group
(why: [decisions](decisions.md#drag-in-adoption-is-filename-trusted)).
Either way a mismatched mapping is never *served*: the holder answers peer
solicitations with a definitive `CannotServe`, so downloaders drop it as
a source rather than re-asking forever -- see network-design.md, Peer
Messages. dessplay learns what mpv has loaded by observing its `path`
property (see [Events from Player](#events-from-player)); a path it never
commanded, with a matching name, is the trigger. This also works in attach
mode, where driving mpv directly -- including dragging files in -- is the
normal workflow.

### Content Hash

Before playback can unpause:

1. Compute ed2k hash
2. Compare with other Ready users

If hash mismatch: File State is set to Missing, cannot participate until resolved.

**Mismatch re-check.** The file actor watches a name-matched file that
failed the hash: it polls the path's `(mtime, size)` about once a second
(a cheap `stat`), and once the file has changed *since the failed hash*
and then held still for a couple of polls, it re-resolves -- so the entry
flips to Ready seconds after a write finishes, not at the next library
scan a minute later. A mismatch that never changes (a genuine different
encode) is never re-hashed -- its hash-cache row still matches the disk --
and its watch expires after 10 minutes; the periodic scan remains the
long-tail safety net
(why: [decisions](decisions.md#mismatch-re-check-watcher)).

This is skipped for manually-mapped files (user explicitly chose a different file).

### Watch Tracking

Two levels, deliberately distinct
(why: [decisions](decisions.md#personal-and-group-watch-records-are-separate)):

**Personal** (local SQLite, keyed by hash/series so it survives cache
eviction):
- A file is "watched" when 85% of its duration has been played
- Used for:
  - Sorting "Recent Series" (most recently watched on top)
  - Filtering "unwatched files" in series browser
  - Choosing among copies of an episode: the episode browser opens on
    the copy nearest by name to the copy of the previous episode this
    client actually played (newest record; falling back to a copy in the
    group playlist; a bare watched flag is no evidence of *which* file)
  - **Known series detection**: a series is "known" if you have previously
    watched any file from it. This affects missing file behavior -- see
    [File Matching](#file-matching)
  - **Auto-archive**: with the setting on, the record moves a cached file
    into the library -- see [Archive](#download-cache-and-retention)

**Group** (synced state):
- The server sets the playlist **watched flag** at EOF, and auto-advances the
  List's `next_ep` for linked series
- Used for: play-history display (muted playlist entries), eviction
  ("behind the group"), and The List's "where are we?" answer -- so a user
  who misses a session still sees the group's position, not their own

### Placeholder Image

When a user is set to Not Watching due to a missing file, DessPlay generates a
PNG and loads it into the player. The image displays:
- The filename that's playing
- "You don't have this file"
- Current session status (who's watching, who's not)

This prevents the user from seeing a stale video frame or an empty player
window while others are watching.

---

## Player Integration

### Supported Players

- **mpv**: Primary, via IPC socket (JSON protocol), scripted for behavioural changes
- **VLC**: Via embedded Lua TCP script. Whether VLC support lands is an
  open scope decision; mpv is the primary target throughout.

Player choice is per-user configuration.

### Player Lifecycle

1. **Launch**: One persistent mpv instance per session (`--idle
   --keep-open=always --script-opts-add=autoload-disabled=yes`), spawned when
   the first file loads; later files are swapped in with `loadfile`.
   `--keep-open` is `always` (not `yes`), and the script-opt switches
   autoload off
   (why: [decisions](decisions.md#keep-open-always-and-autoload-disabled)).
   The user's mpv.conf is otherwise honoured (no `--no-config`), and a
   `[dessplay]` profile in it, if present, is applied over IPC on every
   connection (launch, attach, crash relaunch) before the options the
   EOF/pause model depends on are re-asserted; it is never re-applied
   per file — nothing resets it, since `reset-on-next-file` is cleared.
   mpv's verdict on every command is read back, and whether the profile
   applied is logged at debug
   (why: [decisions](decisions.md#the-dessplay-profile-and-command-replies-2026-09-06)).
   Files always open paused; the derived playback state then decides.
2. **Control**: Send play/pause/seek commands via IPC
3. **Monitor**: Read current position, playback state
4. **OSD**: Display chat messages in video window
5. **Crash handling** (also covers the user closing mpv by hand). The
   response escalates with the number of deaths in a row, each within 30s
   of the last
   (why: [decisions](decisions.md#crash-ladder-escalation)):
   - **First death**: relaunch silently — reload the file, seek to the last
     position, restore the desired pause state.
   - **Second death within 30s**: *additionally* pause globally and notify
     in chat — the relaunch then comes up paused. Unlike most
     [system messages](#system-messages), this one is **shared**: the
     crashing client writes a real chat message (and forces playback
     intent to Paused), so it persists and reaches late joiners.
   - **Third death within 30s**: stop relaunching. The client stays paused
     and writes a second shared chat message ("my player keeps crashing —
     giving up until someone picks another file"). Loading a **different
     file** (a new now-playing) resets the counter and brings the player
     back — the deliberate recovery action. The crash counter resets
     whenever a different file is loaded, so deaths spaced further than
     30s apart never accumulate toward the give-up threshold.

**Attach mode (`--attach-mpv=<socket>`).** A dev/headless aid for working
without a desktop (e.g. over ssh): instead of spawning mpv, dessplay
*attaches* to one the user already launched at a given `--input-ipc-server`
socket. The user runs mpv in a separate terminal (e.g. a tmux pane) with
`mpv --idle=yes --keep-open=always --vo=tct --input-ipc-server=<socket>` — the
`--idle --keep-open=always` are required (the EOF/load mechanics depend on them) and
`--vo=tct` renders video as terminal cells. mpv accepts multiple simultaneous
IPC clients, so dessplay drives loads/seeks/observation while the user's
keyboard in that terminal still pauses and scrubs directly. A manual pause
there is an ordinary `pause` property change — indistinguishable from one in a
normal window — so the existing echo model propagates it to the group with no
special handling. dessplay **never `quit`s an attached mpv** on shutdown (it
isn't ours to kill); if that mpv dies, the relaunch path re-attaches, waiting
for it to come back. Interactive-only; seeders have no player.

### Commands Sent to Player

- `loadfile <path>`: Load video file
- `set_property force-media-title <name>`: Override the displayed title with
  the playlist filename (set before `loadfile`). Cache downloads are
  hash-named on disk, so without this mpv shows the ed2k hash instead of the
  real episode name.
- `pause` / `unpause`: Control playback
- `seek <seconds>`: Seek to position
- `set_property speed <factor>`: Slew playback rate for drift correction
  (±2% max; mpv's pitch correction makes this inaudible)
- `change-list af add @dessplay-tempo:scaletempo2` (at connection setup,
  after the `[dessplay]` profile): a resident pitch corrector appended to
  the user's audio filters. Speed changes go to it, not to mpv's automatic
  one, so crossing speed 1.0 never adds or removes a filter
  (why: [decisions](decisions.md#resident-scaletempo2-for-drift-slew))
- `get_property time-pos`: Query current position
- `osd-overlay <id> ...`: Persistent OSD overlays — one slot for the
  rolling chat log (top-left, per-message 8s minimum retention), one for
  the "Waiting for …" blocker summary (top-right). Overlays stay until
  rewritten or cleared and are re-applied after a player relaunch;
  independent slots mean chat and the blocker line never clobber each
  other

### Events from Player

- Position updates (polled or subscribed)
- Pause/unpause events (distinguished: user-initiated vs programmatic).
  An observed pause is followed by a `get_property time-pos` query, and
  the reply re-anchors the client's position estimate on the frame mpv
  actually stopped at
  (why: [decisions](decisions.md#observed-pause-re-anchors-the-position-estimate)).
- Seek events (distinguished: user-initiated vs programmatic)
- Subtitle text changes (observed `sub-text/ass-full` property; feeds the
  subtitle log, with the ASS speaker field for per-speaker coloring)
- Loaded-file path changes (observed `path` property; distinguished:
  our own `loadfile` echo vs. a file the **user** loaded directly, e.g.
  drag-and-drop into the mpv window). A user-loaded path whose basename
  matches the now-playing entry is **adopted** -- see
  [Manual File Mapping](#manual-file-mapping).
- EOF (file ended; reported to the server, which owns the transition)
- Load failure (the file could not be **opened** — gone, unreadable,
  undecodable). `loadfile` is accepted asynchronously, so this is *not* a
  command error: mpv reports it later as an `end-file` with `reason: error`.
  It flips the file to Missing and re-resolves (the
  [player-load-failure guard](#download-cache-and-retention)) — the path we
  held may be stale (the file moved between media roots).
- Exit (clean or crash)

The user/programmatic distinction is made on **our** side — mpv does not
flag event origins. The player actor tracks what it commanded and
swallows matching observations as echoes (architecture.md, PlayerActor);
because correction is observe-and-correct rather than locally enforced,
a misattributed echo self-heals on the next derived-state round trip. The
`path` observation uses the same model: an observed path equal to the one
we last commanded (including the placeholder PNG) is our echo and is
swallowed; any other is the user's.

**File attribution is evidence-based.** mpv's events carry no file
identity, and `loadfile` is asynchronous: until the new file actually
opens, mpv keeps reporting the *previous* file. The actor pairs each
file-attributed observation (position, seek, EOF, duration) with the file
it *commanded*, and the observed `path` property gates them: mpv's IPC
event stream is ordered, so the actor accepts file-attributed
observations only while the last observed path equals the commanded one.
Observations in the gap belong to the old file and are dropped. The same
gate covers outgoing **drift correction**: authority samples are ignored
(and the drift controller's state reset) while the player is off the
commanded file, so a mid-load window — or a file the user dragged in
themselves — is never slewed or hard-seeked. This is what makes the
`PlaybackPosition` file tag (Playback Rules, drift correction)
trustworthy at its source. Two carve-outs: the load-*failure* report is
not gated, and the *echo accounting* of a programmatic seek is consumed
even when the echo arrives gated-out. Only the user-seek/debounce half of
seek handling sits behind the gate
(why: [decisions](decisions.md#file-attribution-gated-on-the-observed-path)).

### Subtitle Display

Subtitles are **local-only**: whatever line the user's own player is
currently displaying, appended to a rolling log. Nothing is synced --
different releases or sub tracks per user are fine. Image-based subtitle
formats (PGS/VobSub) expose no text; the log simply stays empty for those.

We observe mpv's `sub-text/ass-full` property (not plain `sub-text`):
it returns the full `.ass` event line, so the client can read the ASS
`Name`/actor (speaker) field for per-speaker coloring. The client strips
the ASS override tags (`{...}`, `\N`/`\h`) itself -- work mpv did for us
under plain `sub-text`. This requires **mpv >= 0.39.0** (where
`sub-text/ass-full` was added). Non-ASS formats (SRT) convert to an event
with an empty Name -- no speaker, no special color.

The log is surfaced in one of three modes (cycled with `F2`, persisted as
the `subtitle_mode` setting):

- **Off**: subtitles are not shown.
- **Intermixed**: subtitle lines are folded into the chat log, dim with a
  `»` marker, ordered by arrival. They share the chat's interleave domain.
  (No speaker coloring here -- the lines stay uniformly dim.) When the
  persisted `subtitle_speaker_names` setting is on and the cue carries an ASS
  Name, the body is prefixed `Name: `.
- **Separate pane**: the chat area is split horizontally and the lower
  portion shows recent subtitle lines, **newest first (on top)** so the
  freshest line sits next to the chat input box just below it. The local UI
  tracks each named speaker within the **inclusive rolling five-minute
  wall-clock window** and assigns a stable slot while active. Slots do not
  change while speakers remain active; after more than five minutes without a
  cue, a speaker expires and its slot can be reused. A one-second UI clock
  tick advances this window even during a quiet scene. Speaker names remain
  hidden by default because character names can be spoilers; the persisted
  `subtitle_speaker_names` toggle can opt into a `Name: dialogue` prefix. The
  prefix and dialogue use the same line style. The `MM:SS` timestamp prefix
  stays dim.

  On a true-color terminal there is no application-level speaker cap. Each
  slot extends a deterministic HSLuv palette: from a candidate batch it keeps
  the RGB color whose nearest earlier color is farthest away in CIEDE2000.
  Quantizing before comparison and caching the progressive prefix keeps old
  slots stable while continuing to improve separation as the set grows. The
  colors are built against the explicit dark background and regression-tested
  for at least 4.5:1 text contrast; practical prefixes through 256 speakers
  also have explicit perceptual-distance bounds. On a limited-color terminal,
  speaker names retain the existing
  deterministic hash into the same finite ten-color application palette used
  for usernames; colors can therefore collide or repeat. If the active set
  exceeds ten, the persisted `subtitle_speaker_overflow` policy chooses either
  **Reuse colors** (default/backward-compatible; continue that hashing) or
  **Disable colors** (remove all speaker identity and render every line
  uniformly dim until the active set falls back within capacity).
  The `subtitle_speaker_colors` master setting (default on) remains above this
  policy: when off, all lines are uniformly dim on every terminal. Intermixed
  mode is always uniformly dim.

Each line carries the **in-video position** (mpv `time-pos` at the moment
the cue appeared), shown as its `MM:SS` timestamp -- *not* the wall clock.
Interleaving in Intermixed mode still orders by wall-clock arrival (the
chat domain); the displayed timestamp and the sort key are deliberately
two different clocks.

**Incremental ASS reveals and overlapping cues.** mpv re-emits the whole
joined on-screen value on every change, so consecutive observations are
often the *same* utterance growing (a line revealed letter-by-letter as
rapid-fire cues, each a longer prefix of the last) or shrinking (two
overlapping ASS events joined by a space; as one ends the text shrinks
back to a prefix *or* a suffix of what was shown, since mpv's join order
is not fixed). The log collapses any such prefix/suffix relationship
between the previous line and the new text into one entry: a growth
replaces it in place (keeping the original cue's timestamp and tracking
the latest speaker); a shrink-back is dropped as a redundant re-show. An
exact repeat is the degenerate case and collapses too
(why: [decisions](decisions.md#collapsing-incremental-subtitle-cues)). A
multi-line cue arrives newline-separated; since the log renders one line
per cue, newlines become spaces (so a two-line cue reads "you demons", not
"youdemons"). Known limitation: an unrelated later cue that happens to be
a prefix or suffix of its predecessor will be collapsed (rare; accepted --
no time-window guard).

---

## Data Storage

### SQLite Database

Location: `$XDG_DATA_HOME/dessplay/dessplay.db` (typically `~/.local/share/dessplay/`)

The client uses **two** databases: local-only data lives in
`dessplay.db`, while the replicated CRDT snapshot lives in a derived
sibling, `dessplay.sync.db` (`--db` derives both). The sync file is
disposable — its contents are a replica of server-authoritative state —
so resetting wedged sync state (`dessplay --reset-sync`, `/resync`)
never costs local data such as the hash cache. On first open the split
code moves the legacy `crdt_state` row over and drops the old table
(idempotent, crash-safe; details in docs/sync-state.md, Snapshot
Storage)
(why: [decisions](decisions.md#local-and-synced-state-in-separate-databases-2026-08-21)).

**Single-instance lock:** at startup a process takes an exclusive advisory
lock (`File::try_lock`) on `<db>.lock` and `<cache>/.lock` and refuses to start
if another instance already holds either — the derived `dessplay.sync.db`
is covered by the same `<db>.lock`, needing no lock of its own — two processes sharing one db/cache
(e.g. a client and seeder from the same home dir) corrupt each other's state.
Run a second instance with its own `--db` and `--cache-dir`.

Uses `rusqlite` with `bundled` feature. CRDT state is persisted per-room as
periodic **full-state snapshots** (postcard blobs) so it survives full
disconnects; there is no persisted op log. On startup, the stored state is
loaded and passed to the sync engine as initial state. The current epoch is
also stored so the client can detect stale state on reconnection.

**Deliberate non-goal:** local ops the server has not yet seen are buffered
in memory only. A crash loses the most recent local edits
(why: [decisions](decisions.md#unsent-local-ops-are-not-persisted)).

**Settings** (username, server, password, media roots, player choice, cache
retention, archive subdirectory policy, auto-archive, upload limit, subtitle mode, subtitle speaker names, subtitle
speaker colors, the limited-terminal speaker-color overflow policy, the
commentary-marquee display mode, auto-download, BitTorrent
downloads, IRC bridge settings -- enabled, server, TLS, channel -- and the
AI commentary settings -- Anthropic token, comment interval) live in
the same SQLite database
and are edited through the settings screen. The password is stored in plaintext
— consistent with the threat model below. Command-line flags and environment
variables override stored settings at runtime but are never persisted.
Seeders and the rendezvous server store no settings at all; they are
configured purely by flags/environment (systemd services on NixOS).

### Schema

Versioned via `PRAGMA user_version`; migrations are append-only. All
tables are `STRICT`. Timestamps are unix milliseconds, caller-supplied
(storage never reads the clock — keeps tests deterministic).

The stored `crdt_state` blob carries a **tagged envelope**: a 4-byte
magic (first byte 0xFF, which no untagged postcard state can start with)
plus the protocol version, ahead of the postcard body. Exactly one
**untagged** legacy layout (protocol v6, pre-envelope) is still decoded
and migrated forward, and tagged versions whose state layout is
byte-identical to the current one (a wire-only protocol bump; today v7
and v8) decode via an explicit compatible-list arm; a tagged blob with
any *other* version is refused outright rather than guessed at (a
deliberate migration adds an explicit decode arm instead). The server
backs up the whole database before first persisting a migrated blob; an
interactive client can fall back to dropping an unreadable blob and
re-syncing from the server
(why: [decisions](decisions.md#tagged-snapshot-envelope)). See
docs/sync-state.md, Snapshot Storage.

**Client, local** (`$XDG_DATA_HOME/dessplay/dessplay.db`):

| Table | Contents |
|-------|----------|
| `settings` | Key-value settings (username, server, password, player, ready_on_startup, cache_retention, upload_limit, subtitle_mode, subtitle_speaker_names, subtitle_speaker_colors, subtitle_speaker_overflow, marquee_mode, auto_download, archive_subdirectory, auto_archive, torrent_enabled, irc_enabled, irc_server, irc_tls, irc_channel, anthropic_token, commentary_interval); also `changelog_seen`, read/written directly rather than through the typed `Settings` round-trip (see [Changelog](#changelog)) |
| `media_roots` | Ordered media roots; position 0 is the download target |
| `watch_history` | Personal watched files: hash → series id/name, filename, watched_at |
| `cache_entries` | Download-cache bookkeeping: hash → path, size, last_access; an index, reconciled against disk at startup (stale rows pruned; row-less hash-named files >1 week old swept) |
| `hash_cache` | Path → ed2k root + per-block hashes, keyed by (mtime, size), plus nullable owning media root; skips re-hashing unchanged files and doubles as the library index |
| `library_roots` | Durable root lifecycle (`vanished_at`, `removed_at`); hides disconnected roots indefinitely and expires removed-root index rows after seven days |
| `manual_mappings` | Playlist hash → user-picked local path; also holds out-of-root hash-adds (paste/browse), registered in place so they stay servable across restarts |
| `series_map_dirs` | Per-series last-used mapping directory (`anidb:<id>` / `name:<parsed>`) |
| `tofu_fingerprints` | Pinned server cert fingerprints; write-once (replacing requires explicit forget) |

**Client, synced** (`$XDG_DATA_HOME/dessplay/dessplay.sync.db`, its own
migration list; disposable — cleared by `dessplay --reset-sync` or
deleted outright, and rebuilt from the server on the next connect):

| Table | Contents |
|-------|----------|
| `crdt_state` | Latest replicated snapshot per room (epoch + version-tagged postcard blob); single `'default'` room |

**Server** (`$XDG_DATA_HOME/dessplay-rendezvous/rendezvous.db`,
`--db-path` to override):

| Table | Contents |
|-------|----------|
| `crdt_state` | The authoritative snapshot (epoch + version-tagged postcard blob) |
| `chat_archive` | Full chat history, archived before compaction trims the replicated GList; unique on (timestamp, sender, text), mirroring GList dedup |
| `anidb_queue` | FILE validation queue: hash, size, filename, mtime (anchors the re-validation ladder on the file's real age), `series_hint` (title-like containing-directory name; the AniDB-miss fallback series name, so episodes group by folder), attempt bookkeeping, `next_attempt` scheduling (`i64::MAX` = settled tombstone) |
| `anime_queue` | ANIME (relations-walk) queue: aid, attempt bookkeeping; the graph fills in over hours and must survive restarts |
| `anidb_titles` | The anime-titles dump (aid, kind, lang, title); backs local name search |
| `kv` | Bookkeeping (e.g. the titles dump's last fetch time) |
| `known_users` | Every username ever seen, with a last-seen timestamp; updated on connect/disconnect, survives restarts unlike the in-memory peer registry |

---

## Security / Threat Model

Authentication uses a password entered on first launch and stored in the local
database. The password is used to authenticate with the rendezvous server.
Anyone with the password can connect. This is acceptable for the intended use
case (small friend groups) but should be documented clearly.
Password guessing is throttled per source address (see Authentication under
the rendezvous server).

- **Identity**: Users are identified by self-chosen nicknames. There is no
  cryptographic identity -- users trust each other not to impersonate.
- **Confidentiality**: All traffic is encrypted via QUIC's built-in TLS 1.3.
- **Integrity**: No message authentication beyond TLS. A peer with the
  password could send forged state updates.
- **Availability**: Any peer can pause playback for everyone, and any peer can
  mark any other peer as Away. This is by design -- there are five of us.

For v1, this is acceptable. Future improvements could include:
- Session invite codes (short-lived tokens instead of shared password)
- Per-user key pairs for identity and message authentication

---

## Key Definitions

- **FileId**: The ed2k hash of a file's contents. All playlist operations,
  file state tracking, and content verification use this as the unique
  identifier for a file. This means a file must be hashed before it can be
  added to the playlist. Computed with the eMule/AniDB ("red") ed2k
  variant — files whose size is an exact non-zero multiple of the
  9,728,000-byte block size include a trailing empty-block hash — for
  compatibility with AniDB FILE lookups. Per-block MD4 hashes are kept
  alongside the root for transfer verification.

- **Rooms**: A rendezvous server can in theory host multiple rooms. For v1,
  there is a single implicit room per server. Multi-room support is future work.

- **ActorId**: Unique identifier for a participant in the CRDT system. Each
  client has one, and the server has a well-known server ActorId used for
  authoritative actions (EOF transitions, seek authority on file change).

---

## Future Plans

- Automating The List's "this week's episode is out" flag (possibly via AniDB
  episode air dates).
- Direct client-to-client connections (with or without hole punching) as a
  transfer optimization, slotted in beneath the `send(peer, message)`
  interface. Cut from v2: the relay-through-NAS path makes them unnecessary.
- [AI Commentary marquee](#ai-commentary-the-marquee) refinements: keying
  the commentator per-user, and marquee sources beyond commentary (the
  register is deliberately generic).
- A GUI, deferred until everything else is done. The web-renderer approach
  (ui-architecture.md) was dropped for lack of interest, so the mechanism
  is open.

Dropped in the 2026-08-17 usage triage (see plan.md for reasoning):
interleaving Intermixed subtitles by in-video timestamp, the
bitrate-aware unpause rule, the web frontend, disk-aware prefetch depth,
and many-peer choking.
