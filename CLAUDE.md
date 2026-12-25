# Docs

- Overall design: docs/design.md (rules only, stated plainly)
- Decision log (the *why* behind each rule; dates, rejected alternatives, post-mortems): docs/decisions.md
- Architecture (actors, message flow, workspace): docs/architecture.md
- Sync state (CRDTs via `crdts` crate, compaction): docs/sync-state.md
- Network design (QUIC, hub-and-spoke, file transfer): docs/network-design.md
- Testing strategy: docs/testing-strategy.md
- Client memory profile and census: docs/memory-profile-2026-09-19.md
- UI architecture (tui-realm, Elm model): docs/ui-architecture.md
- Runtime layout authoring and migration status: docs/ui-layouts.md
- Implementation plan: docs/plan.md
- Roguelike player guide and standalone play instructions: docs/roguelike.md
- Roguelike playtest and draft fun proposals: docs/proposals/2026-09-06-roguelike-playtest.md
- Implemented settings-screen proposal: docs/proposals/2026-07-12-settings-screen.md
- Implemented transfer flow-control overhaul (BBR, per-transfer streams, DSCP): docs/proposals/2026-07-28-transfer-flow-control.md
- Implemented franchise-granularity List (one row per franchise, franchise commitment, season tree): docs/proposals/2026-08-28-franchise-list.md
- Implemented local-copy offer modal (missing now-playing with auto-download off offers same-episode / near-name local files for mapping): docs/proposals/2026-08-31-local-copy-offer.md
- Houseguest proposal, phases 1–3d + line art implemented (idle Osaka overlay: seam, covering rules, line art, behaviour catalogue, makeshift furniture, goodbye dissolve, phased plan): docs/proposals/2026-09-28-houseguest.md; scene stage: `cargo run -p dessplay --example houseguest`
- Houseguest mind-and-home proposal, phases 0–4 implemented (purposes on things, method table, home rules and repairs, line-glyph structures, phased migration; sofa diagnosis and research surveys alongside; progress in plan.md Phase 38): docs/proposals/2026-10-02-houseguest-mind.md
- Houseguest phase-4 (organising) working design, with its amendments, and the approved decor art (plant, poster) in its `decor/` dir: docs/proposals/2026-10-02-houseguest-mind/phase4-design.md
- Houseguest phase-5a (vignettes: scripts, line pools, splices, chopsticks, sata andagi; implemented 2026-10-03) working design and approved art (its `vignettes/` dir), with the user's 5a/5b decisions (5b: a game clock at ~6×, real-date calendar): docs/proposals/2026-10-02-houseguest-mind/phase5a-design.md
- Houseguest phase-5b (the clock: a game clock at 6×, routine, away with dash-ins, night sleep, real-date calendar and vacations, rarity and pity, window and wall-clock pieces; implemented 2026-10-05, plan.md Phase 38 has the record) working design, with the user's 5b decisions; its code map, critiques and approved art in its `phase5b/` dir: docs/proposals/2026-10-02-houseguest-mind/phase5b-design.md
- Houseguest phase-5c (stillness: in-sight movement band per mood, looking up in place at chat, settling in, mood lingering, floor homework and the paper desk, the window daydream, the TV showing the film; implemented 2026-10-07, plan.md Phase 38 has the record) working design, with the user's 5c decisions; its code map, critiques, baseline numbers and art in its `phase5c/` dir: docs/proposals/2026-10-02-houseguest-mind/phase5c-design.md
- Houseguest door batch (implemented 2026-10-10: her door's reserved space at the screen's edge, the side-on door she walks through with her slippers before it while she's out, parcels through its flap, no furniture in the chat pane; plan.md Phase 38, "The door batch (done 2026-10-10)", has the record and the open questions): the working design (steps, tests, the user's answers) docs/proposals/2026-10-02-houseguest-mind/door/design.md with its critiques beside it, the code map `door/map.md`, the investigation brief `door/brief.md` (partly stale), the door art and its model sheet in `door/art/` (`snippets.md`), and real game frames for review in `door/shots/` (README lists them)
- Houseguest phase 6 (structures; split into 6a shelves and the gremlin, 6b the stepladder, 6c partitions; brief and the user's decisions in plan.md Phase 38, "Phase 6 — structures (brief, 2026-10-10)"): code maps docs/proposals/2026-10-02-houseguest-mind/phase6/map-terrain.md and map-life.md; the 6a working design (implemented 2026-10-12: shelves from a kit, put up in stages, the gremlin, the wishlist, the gaze up; plan.md Phase 38, "Phase 6a — shelves and the gremlin (done 2026-10-12)", has the record and the open questions) docs/proposals/2026-10-02-houseguest-mind/phase6a-design.md, its critiques and the approved gremlin art (`phase6/art/`, `snippets.md` says what was wired) in `phase6/`, and real game frames for review in `phase6/shots/` (README lists them)
- Chosen houseguest art style (bold-outline chibi "sticker" study: easel documents, exports, brief, critique, open pose-box issue): docs/houseguest-style/README.md
- Houseguest v2 proposal ("Isako's Workshop" — data-driven 60–90h IdleFactory, zero-thin-air conservation chain, Day-1 dumb Mojos, evolving `easel` Living Space, 4-friend CRDT Slipstream & arguing, pre-session QUIC `--fetch-trace` + rendezvous trace buffer, 3-phase plan + Phase 4+ destinations hook; v1 frozen behind `HouseguestMode`; progress in plan.md Phase 39): docs/proposals/2026-12-23-houseguest-v2.md

Read the design docs before any planning phase. Update the docs after any design change (the rule in design.md, the reason in decisions.md), and update CLAUDE.md if a document is added.

If anything is unclear, ALWAYS ask the user to clarify.

# Environment

A `.env` file (gitignored) contains `DESSPLAY_PASSWORD` for the default rendezvous server. This is loaded automatically at startup.

# Deployment

The rendezvous server, the primary seeder and the oracle run on **tsugumi.local** as systemd services **`dessplay-rendezvous`**, **`dessplay-seeder`** and **`dessplay-oracle`**. Their NixOS configuration lives in `~/nixos/machines/tsugumi`. The oracle's Anthropic key is the agenix secret `claude-api.key`.

# Update tracks

`install.sh` follows `master` by default. F3 → Account → Update track lets installed
clients choose `stable` for fewer rebuilds on slow computers. The launcher passes
`--update-track-file` with its plain-text choice file outside the checkout; the
setting is disabled without that flag and applies on the next launcher run.

`stable` is a bookmark on the same linear history as `master`, usually some
revisions behind. There is no release branch and no cherry-picking/backporting.
**When committing protocol changes or critical fixes, advance `stable` to that
commit** (`jj bookmark set stable -r @-` after `jj commit`). Routine features and
non-critical fixes leave it alone. Keep `stable` an ancestor of (or equal to)
`master`, and publish the advanced bookmark with master when pushing those
changes. The initial tracks implementation advances both bookmarks once so
stable also understands the launcher flag and settings control.

# Changelog

Every **user-visible** change (a new feature, a fix a user would notice, a
changed default) adds an entry to `CHANGELOG.md` under today's date, in the
same commit. Word it for the player experience, not the implementation
("Added: Shift-Tab cycles panes in reverse", not "refactor focus ring").
Internal refactors, test work, and docs need no entry. The format is
validated by `changelog::tests::embedded_changelog_parses` — day headers
`## YYYY-MM-DD` newest-first, `- Category: text` bullets, continuations
indented two spaces. The client shows unseen entries at startup
(design.md, Changelog), so this file is how users discover new features.

# Revision Control

This project uses **jujutsu** (`jj`) for revision control, not raw git. Use `jj` commands for commits, branches, and history operations.

Commit work units when convenient, but don't try too hard to split overlapping changes. Run `cargo fmt` before committing.

Use `jj commit`, not `jj describe`. Don't bother to check the diff; I don't mix changes.

# Bug fixing

This is important:
- Feel free to add more logging and/or ask the user for assistance.
- Fix the class, not the report. Before implementing, enumerate the sibling
  sites where the same condition arises — the other arms of the same match,
  the symmetric path (install/teardown, open/close, startup/reconnect), the
  same event arriving through another channel. Fix them too, or say in the
  commit why they're immune. A bug report's failure scenario is the floor,
  not the spec.
- Default to adding a regression test *prior* to fixing the bug, executed
  and confirmed to fail. Prefer to do this via property or fuzz tests; a
  property test that happens to catch the bug is superior to a unit test
  that only catches this particular bug.
- Better than either: a fix that makes the bug class **unrepresentable**
  (in the types, or structurally). When you have one, a regression test is
  optional — use your judgment. Never skew a design to keep the bug
  representable just so a test can catch it; provably correct beats tested
  correct. A regression test still earns its place when it models the real
  triggering conditions through the honest interface (e.g. a slow player,
  reordered messages) without bending the design — then write it first and
  confirm it fails, as usual.
- Most crucially: Bugs are often an indication that there are architectural issues.
  Every bug is an opportunity to improve the architecture, or clear up a design doc detail,
  refactor some code, write a fuzz test, or in general reduce the chance you'll need to
  fix another bug in the future.
- Refer to docs/testing-strategy.md for details.

You should ALWAYS strive to leave the code *better* off after bug-fixing.

# Logging

Internal (cross-actor) events should be logged at trace priority. User input should
be logged at debug priority, though user-visible state changes should be info level.

Other events and logging can be added as you see fit; these rules are flexible.

# Testing

Full details in docs/testing-strategy.md. This section covers the practical essentials.

## Running tests

The gate is `cargo nextest run` (parallel across binaries; the stop hook
uses it with `PROPTEST_CASES=32` for a fast gate). The `perf.rs`
wall-clock tests and frozen houseguest v1 (`dessplay-osaka`) are excluded
by the default nextest profile — run everything with
`cargo nextest run --profile full --release` (or Osaka alone with
`cargo nextest run --profile full -p dessplay-osaka`). `PROPTEST_CASES`
does not override hardcoded `with_cases(N)`: pinned counts must go
through `dessplay_core::test_support::proptest_cases(N)`. Details in
docs/testing-strategy.md ("Running the Suite").

## Philosophy

Test comprehensively, especially on high-risk areas (echo suppression, network convergence). Prefer deterministic, reproducible tests — seeded RNG, paused tokio time, no flaky sleeps. Read docs/testing-strategy.md before writing any plan.

### Principles

- **Deterministic and reproducible**: Seeded RNG, paused tokio time, no flaky
  sleeps. Every test failure should be reproducible from the seed alone.
- **Spec-driven**: Write tests from the specification, not the implementation.
  If the spec is unclear, clarify it before writing the test.
- **Regression tests first**: see the Bug fixing section — failing test
  before the fix, property tests preferred, tests confirmed to fail, and the
  unrepresentable-fix exception.
- **High-risk areas get extra coverage**: Echo suppression, CRDT convergence,
  playlist conflict resolution, reconnection/epoch handling.
