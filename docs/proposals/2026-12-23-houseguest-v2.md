# Proposal: Houseguest v2 ("Isako's Workshop")

> Synthesized across five design waves (2026-12-23) — codebase postmortem, game & visual design, algorithmic architecture, and host-constraints critique — tuned for a **60–90 hour IdleFactory arc** (1 hr/day × 2–3 months) with brisk, visually lively belts and a visibly evolving Living Space.

## Status

**Design approved (2026-12-23).** Phase 1 implementation in progress (see `docs/plan.md`, Phase 39). v1 houseguest (Osaka) is frozen untouched behind `Settings → Houseguest → Mode` (`Classic` initially remains the default; one-time flip to Isako planned once battle-tested).

---

## 1. Why v1 Couldn't Scale & Core v2 Guardrails

`dessplay/src/ui/houseguest/` totals **121,809 lines of Rust** (77,118 prod + 44,408 tests across 49 `.rs` files + 5 SVGs) — **larger than the rest of `dessplay` (107,769 L) and `dessplay-core` (13,954 L) combined**.

Root causes of bloat and why v1 could never scale to an assembly line:
1. **Everything hardcoded in Rust enums/match arms, nothing in data files:** `osaka.rs` (24.6k L), `room.rs` (10.4k L), `rules.rs` (4.9k L), `script.rs` (4.2k L), with ~19 hand-kept `match self.act` classification sites. Adding one item cascaded across 8+ modules.
2. **Fragmented intent across 7+ agent slots** (`task`, `goal`, `making`, `errand`, `rest`, `watch_*`, `at_work`, `pending`), with ~11 interrupt sites each clearing a different subset (`docs/proposals/2026-10-02-houseguest-mind/sofa-diagnosis.md`).
3. **Exact-struct plan re-validation** (`Chances::offers` using `contains` on full structs), silently dropping cross-floor jobs whenever chat scrolled one row.
4. **Fighting the terminal cell model with Kitty graphics:** `resvg` pose rig (`art.rs`, 4.6k L) + pixel-redrawn box borders + `ab_glyph` rasterization (`graphics.rs`, 1.7k L) + a 1,024-entry dynamic compositing cache consuming **30–43 MiB client RAM**.
5. **No 2D spatial/economy kernel:** `room.rs` stored 1D pane-relative offsets with hardcoded `Furniture::room()` categories; `terrain.rs` only scanned 1D horizontal border floors.
6. **Leaked side-systems in client glue:** `tv_feed.rs`, `dissolve.rs`, `run.rs` private screenshot slot, `dump.rs` special-casing.

### Carried forward into v2
- **Post-render single-frame overlay seam** (`dessplay/src/ui/shell.rs`): injected monotonic millis + seeded RNG for 100% deterministic replay and proptests.
- **World-owned intents, reservations, and `ProjectEscrow`** + RimWorld-style short `Toils` with `FailOn` guards so interrupts never silently lose intent.
- **Pure terminal cell-safety helper** (`dessplay/src/ui/houseguest/cells.rs`, 184 L) lifted to `dessplay/src/ui/cells.rs` (`Ink`, `untouchable`, `width`, `put`).
- **Unified pose bounding boxes & lifted dark-hair silhouettes** (`docs/houseguest-style/README.md`: OKLCH L ≥ 0.45 against `#1e2127` so silhouettes separate from dark terminals).

### Freeze, Initial Default & Future One-Time Flip
- Freeze v1 untouched behind `Settings → Houseguest → Mode`:
  `HouseguestMode { Off, Classic, FactoryOnPlay, FactoryAlways }` persisted under SQLite settings KV key `"houseguest_mode"` (zero `user_version` SQLite migration).
- **Initial default stays Osaka (`Classic`):** When `"houseguest_mode"` is absent, derive from existing `"houseguest"` (`Houseguest::Off => HouseguestMode::Off`, otherwise `HouseguestMode::Classic`), leaving existing users 100% untouched. Keep `"houseguest"` (idle delay) and `"houseguest_resident"` intact for `Classic`.
- **Future one-time flip to Isako:** Add a one-time KV flag `"houseguest_isako_default_applied"`. On `Settings::load`, if absent and effective mode is untouched `Classic`, flip once to `FactoryOnPlay` and record `"true"`. Users who chose `Off` stay `Off`, and users who manually switch back to `Classic` afterward never re-migrate.
- **Activation when `FactoryOnPlay`:** `dessplay_core::derive::playback_active(&view, &peers) && ui.held_now_playing().is_some()`. Pausing or hitting EOF automatically uncovers `Users` and `Playlist` with zero extra keypresses, while intermission chat stays in `#chat-log-frame` as fresh ore when the next episode starts.

---

## 2. 60–90 Hour IdleFactory Pacing: Lively Belts × Compound Compression

**Design rule:** Never slow individual machines down to a crawl. Every machine finishes a cycle every **`1.0s–4.0s` (`4–16 ticks` at `4 Hz`)** so pistons keep stamping and belts stay **50–85% full**. Reach the **2–3 month (60–90 active hours @ 1 hr/day)** horizon via rich-vein scaling, multi-stage material compression (`844 : 1` apex ratio), affordable unit machines, and multi-night `ProjectEscrow` sinks.

### A. Rich-Vein Chat Scaling + Tool-Scaled West-Seam Deep-Bore
A typical watch party produces `~5,000` non-space chat chars/hr (`~1.4 chars/s`). Scaling **ore yield per chat glyph** plus **west-seam overburden** by miner tier keeps T2/T3 belts visibly bustling even during silent episodes while live chat bursts deliver 2–3× richer veins plus Copper/Zinc/Kira:

| Miner Tier | Cycle Speed | Chat Vein Yield / Glyph | Quiet West-Seam Deep-Bore | Effective Watch-Party Yield | Belt Visual Density |
|---|---|---|---|---:|---|
| **T0 Chalk Pickaxe** *(Hr 0–1)* | `3t` (`0.75s`) + walk | **`1×` ore/glyph** | `0.5 ore/s` (`stone/iron/coal`) | **`~850 ore/hr`** | Manual gofer bursts |
| **T1 Hand Auger** *(Hr 1–3.3)* | `1t` (`0.25s`) + windup | **`2×` ore/glyph** | `1.0 ore/s` into wall chute | **`~4,200 ore/hr`** | 1 lively T1 belt (`~1.2/s`) |
| **T2 Gantry Rig** *(Hr 3.3–35)* | `2.0–3.0/s` (RPM 1→2) | **`3×` ore/glyph** | `1.8 ore/s` autonomous | **`~9,000 ore/hr`** *(1–2 rigs)* | 2 bustling T2 belts (`~2.5/s`) |
| **T3 Brass Gantry** *(Hr 35–90)* | `4.5–5.5/s` (RPM 3) | **`4×` ore/glyph** *(+`2×` Zn/Kira)* | `3.5 ore/s` autonomous | **`~16,500 ore/hr`** *(2 rigs)* | Express brass buses (`~4.6/s`) |

### B. Complete Zero-Thin-Air Production Chain (`catalog.ron`)

**Hard Conservation Invariant:** Nothing is created from thin air — every belt tile, shaft tile, tunnel, splitter, machine, tool, Mojo firmware chip, and Living Space prop is a real crafted `ItemId` consumed `1:1` on `PlaceGhost` and refunded `1:1` on `RemoveEntity`.

**Minimal Day-1 Starter Kit (`t = 0`, never spawned again):** `1× chalk_pickaxe`, `1× alcove_workbench` (`4×2`, non-dismantleable), `2× starter_mojo` (`MojoTier::Dumb`). **Zero** free ores, ingots, belts, shafts, machines, or props.

**Exact Per-Tick Conservation Equation (`u64` ledgers, `proptest` verified on every tick):**
```text
WorkersInv(x) + PlacedEntities(x) + MachineBuffers(x) + BeltAndTunnelItems(x)
  + StorageCrates(x) + ProjectEscrowDelivered(x) + EquippedTools(x)
== StarterKit(x) + Mined(x) + RecipeOut(x) + DepotImported(x)
  - RecipeIn(x) - ConsumedProvisions(x) - DepotExported(x) - RelaySent(x)
```
*(Fixed-point reachability verified at `Catalog::load`: 100% of items, machines, tools, and props are reachable from raw chat ores AND from quiet-chat `{stone, coal}` alone.)*

#### Raw Chat Ores (6 Items)
- `stone` (`▒`): vowels + punctuation (~35% + west-seam)
- `iron_ore` (`o`): hard consonants `t n r d l b p` + brackets/slashes (~28%; emergency hand-pan `6 stone -> 1 iron_ore` in `32t` prevents vowel-only softlock)
- `coal` (`▴`): `s h f w m ~ ^ * #` (~18% + west-seam; burns `48t` in Smelter/Mixer, `32t` in Flywheel/Boiler)
- `copper_ore` (`⠶`): `c g y v k : ; + = & @` (~11%)
- `zinc_ore` (`◊`): digits `0-9` + `z x j q $ %` (~5% — episode numbers `03`, timestamps `12:34`, `1080p` spawn Brass veins)
- `kira_shard` (`*`): `! ?`, ≥3-char CAPS runs, CJK/Unicode (~3% — hype anime moments spawn Kirabug crystals)

#### Multi-Stage Material Compression (`1.0–4.0s` Machine Cycles, `844 : 1` Apex Ratio)

| Item (`glyph`) | Painful Hand Ticks (`bench`) | Fast Machine Recipe (`ticks @ 4 Hz`) | Crushed Raw-Ore Equiv (`ROE`) |
|---|---|---|---:|
| `iron_ingot` / `copper_ingot` (`▄`) | **—** *(forces `burner_smelter` #1)* | *Uncrushed*: `4 ore -> 1 ingot` (**`8t = 2.0s`**); *Crushed (`1 ore -> 1 crushed`, `4t`)*: `2 crushed -> 1 ingot` (**`6t = 1.5s`**, **`2×` yield**); *Quiet crush sifts*: `3 stone -> 1 crushed_iron`, `5 stone -> 1 crushed_copper`, `6 stone + 1 coal -> 1 zinc_ore` | **`2 ROE`** *(4 uncrushed)* |
| `andesite_alloy` (`#`) | `2 stone + 1 iron_ingot -> 1` (**`24t = 6s`**) | `mix`: `2 stone + 1 iron_ingot -> 2` (**`6t = 1.5s`**) | **`2 ROE`** |
| `cured_belt_strip` (`~`) | `2 coal + 1 stone -> 1` (**`28t = 7s`**) | `wash`: `2 coal + 2 stone -> 2` (**`6t = 1.5s`**) | **`2 ROE`** |
| `iron_sheet` / `copper_sheet` (`=`) | `2 ingot -> 1` (**`44t = 11.0s`**) | `press`: `2 ingot -> 1` (**`4t = 1.0s`** — **`11×` faster**) | **`4 ROE`** *(8 uncrushed)* |
| `cogwheel` (`+`) | `1 alloy + 1 iron_sheet -> 1` (**`32t = 8s`**) | `assemble`: `1 alloy + 1 iron_sheet -> 1` (**`4t = 1.0s`**) | **`6 ROE`** |
| `brass_ingot` (`▄` gold) | **—** | `mix_heated`: `2 copper_ingot + 2 zinc_ore -> 1` (**`6t = 1.5s`**); *Quiet condense*: `2 zinc_ore + 2 copper_sheet + 2 coal -> 1 kira_shard` (`16t`) | **`8 ROE`** |
| `precision_mech` (`%`) | **—** | `assemble`: `3 brass_ingot + 2 cogwheel + 3 iron_sheet -> 1` (**`8t = 2.0s`**) | **`48 ROE`** |
| `logic_coil` (`@`) | **—** | `assemble`: `3 precision_mech + 6 copper_sheet + 3 kira_shard -> 1` (**`10t = 2.5s`**) | **`186 ROE`** |
| `dennou_core` (`╬`) | **—** | `assemble`: `4 logic_coil + 8 brass_ingot + 6 kira_shard -> 1` (**`16t = 4.0s`**) | **`844 ROE`** *(~1,100 w/ fuel)* |

*(At T3/T4 `16,500 ore/hr`, intake belts stream `4.6/s`, Smelters output `2.0/s`, Presses stamp `1.0/s`, and `1` `dennou_core` (`╬`) rolls off the final Assembler every ~4 minutes.)*

#### Two-Tier Cost Architecture: Affordable Unit Machines vs Multi-Night `ProjectEscrow`
1. **Unit Machines & Logistics Stay Cheap (`1–60` items — built every watch-party night from Mall `operational_reserve`):**
   - *Logistics (5):* `shaft_segment` (×2: `1 alloy`, hand `20t` / machine `4t`), `belt_segment` (×2: `1 iron_sheet + 1 cured_belt_strip`, hand `28t` / machine `4t` ×4), `tunnel_hood` (×2: `2 alloy + 1 belt`), `splitter_unit` (`2 alloy + 1 cog + 1 sheet`), `express_belt_segment` (×2: `2 belt + 1 brass + 1 cog`, machine-only).
   - *Unit Machines (12):* `burner_smelter` (`12 stone`, 0 SU), `storage_crate` (`4 stone + 2 alloy`), `windmill` (`4 alloy + 2 sheet + 1 cog`, `+48 SU`), `mechanical_press` (`3 alloy + 2 ingot + 1 cog`, `-16 SU`), `deployer_assembler` (`6 alloy + 6 sheet + 3 cog`, `-24 SU`; `16 + 24 = 40 <= 48 SU` on 1 starter Windmill), `millstone_crusher` (`12 stone + 8 alloy + 4 cog`, `-16 SU`), plus T2/T3 unit processors (`bulk_washer`, `gantry_rig`, `coal_flywheel` `+160 SU`, `slipstream_depot`, `heated_mixer`, `steam_boiler` `+512 SU`) costing `25–60` parts once their tier unlock finishes.
2. **Tier Unlocks, Room Carve-Outs, Factory Living Props, Firmware & Relay Stages Use `ProjectEscrow` (`100–3,500` items across nights):**
   - Swept continuously via belts/Slipstream Depot from surplus above `operational_reserve` (`16–32` belts/sheets/coal kept free in the Mall Crate — zero earmark starvation), persisted in local SQLite, with live header progress (`[Sanctum 42% · brass 1,008/2,400]`).

### C. Verified 60–90 Hour Milestone Timeline (`1 hr/day × 2–3 Months`)
*(Includes `1.30×` allowance for coal fuel, parallel machines/belts, and Provisions. **Daikoku Relay** stages scale dynamically with active contributors `N ∈ 1..=4` via `target(N) = solo_base × (1 + 0.75 × (N - 1))` = **`3.25×` for 4 friends**.)*

- **Night 1 (`Hour 0.0 – 1.0`, `~850 ROE` — Immediate Gratification, Zero Slog):**
  - `Min 00–03`: Pickaxes `12 stone` → drops beltless **`1st Burner Smelter`**; `Mojo-1`/`Mojo-2` begin coal-tending & rock-bonking comedy.
  - `Min 03–16`: Smelts `~20 iron_ingot`, suffers **just 4 slow hand-hammered `iron_sheet`s** (`44t = 11s` each, complaining) → drops **`Windmill + 4 Shafts + Mechanical Press`** (11× faster sheets) and human-gofers ingots; hand-crafts cheap makeshift Living Space basics (`coal_oil_lamp`, `bedroll_pallet`, `crate_planning_table`, `corner_provision_stack`) so her alcove feels lived-in right away.
  - `Min 16–36`: Crafts & lays **first `12` `belt_segment`s**, retiring the `Smelter → Press` gofer route live mid-episode.
  - `Min 36–55`: Places **`1st Deployer Assembler`** + Mall Crate + `2nd Smelter` as Night 1 wraps.
- **Week 1 (`Hours 1.0 – 7.0`, `@ ~4,200 ore/hr`, Cum `~22.5k ROE`):** `Hand Auger` + `Millstone Crusher` (`4:1 → 2:1` ore doubling) → `West-Edge Gantry Rig` (autonomous chat mining) → `Bulk Washer` → **`Slipstream Depot` + 4-Friend Trade & `canned_coffee` on Night 6–7**.
- **Weeks 2–4 / Month 1 (`Hours 7.0 – 32.4`, `@ ~9,000 ore/hr`, Cum `~258k ROE`):** `Mojo Directive v1` (`Hauler`, `0%` rock bonks) → `Coal Flywheel` (`2× RPM`) + `Chalk Wallboard` → **`Workshop Studio` (`24×9`)** → **`Heated Mixer` & T3 Brass + 4-Friend Arguing** → `Brass Kettle Bar` + `Sage Sofa Futon` + **`Pointless Bookshelf`** → `Daikoku Relay Stage I`.
- **Months 2–3 (`Hours 32.4 – 89.4 Solo / ~74.2 Co-op`, `@ ~16,500 ore/hr`, Cum `~1.20M ROE`):** `Brass Fortune Gantry` + `Express Belts` → `Steam Boiler` (`3× RPM`) + **`Electric Lights`** → `Mojo Cushion` (`Mojo-3`) + `Mojo Kira Kernel v2` (`Builder` bots) → `Daikoku Relay Stage II` → **`Encoder Sanctum` (`30×10`)** → **`Mini Fridge` + `Retro CRT TV` + `Triple-CRT Rack` (`76.7h` solo / `~64h` co-op)** → **`Daikoku Relay III–IV` (`89.4h` solo / `~74h` co-op)** → `relay_globe` Trophy + infinite `Relay V+` & Provisions upkeep.

---

## 3. Living Space: Cheap Makeshift → Factory-Forged Evolution (`easel`)

Taking Osaka's best trick — and making it **100% data-driven via `upgrade_from` on fixed `LivingSlot`s** in `catalog.ron` (zero `room.rs` code) — Isako's Living Space is the most persistent part of her workshop and visibly evolves across all 3 months. Missing snacks never stall or nag; consumables (`canned_coffee`, `pour_over_tea`, `cup_ramen`, `andagi_parcel`, `kirabug_treat`) are funded by Export Credits (`₵`, `1.5×` bonus when fulfilling a friend's `wanted` pod) and smoothly grant `+15%`–`+35%` focus/speed buffs and cozy rest animations.

| `LivingSlot` | **Cheap Hand-Crafted (Night 1–2)** | **Mid-Tier Upgrade (Weeks 1–4)** | **Factory-Forged Sanctum (Months 2–3)** |
|---|---|---|---|
| **Desk** | `crate_planning_table` *(makeshift table to sketch chalk plans beside `alcove_workbench`)* | `iron_drafting_desk` *(T2 alloy/sheet)* | `triple_crt_rack` *(T4 logic coils + sheets — full Slipstream console)* |
| **Bed** | `bedroll_pallet` *(cheap hand-crafted floor mat)* | `camp_cot` *(iron frame + belt strips)* | `sage_sofa_futon` *(T3 brass/belts — cozy knees-up lounge)* |
| **Light** | `coal_oil_lamp` *(hand-crafted coal-powered light, warm flickering ember glow)* | `amber_work_lamp` *(T3 brass + kira halo)* | `electric_strip_light` *(factory-built clean overhead/desk lighting, zero coal)* |
| **Pantry** | `corner_provision_stack` *(cardboard boxes & cans stacked in a corner)* | `brass_kettle_bar` *(unlocks `pour_over_tea` & `cup_ramen`)* | `mini_fridge` *(factory-built copper/brass refrigeration unit + cold drinks)* |
| **Wall** | `chalk_wallboard` *(functional geometric Role badge)* | — | `relay_globe` *(Daikoku Relay holographic trophy)* |
| **Books** | `plank_bookshelf` *(planks on stone blocks, first evening; holds 4)* | `pointless_bookshelf` *(from the Studio on; holds 12; not quite pointless any more, but she still has AR glasses)* | — |
| **Media** | *(empty until Studio)* | `handheld_monitor` *(small T2 diagnostic screen)* | `retro_crt_tv` *(T4 warm flicker synced to `playback_active` — zero `tv_feed` polling)* |
| **Pet** | `folded_rag` *(Day-1 nap spot for `Mojo-1` & `Mojo-2`)* | `mojo_basket` *(T2 alloy/belt)* | `mojo_cushion` *(spawns `Mojo-3` + `kirabug_treat` dish)* |

- **What she builds by herself:** cheap basics first, then the plank bookshelf, then all remaining slot props and upgrades (`upgrade_from`) once the room tier and recipe inputs are in stock (never hijacking factory production just for decor). Each piece is placed at a stored alcove coordinate according to per-slot placement preferences (wall fixtures on the back wall, desk beside the workbench, bed tucked away from the hatch), and Isako physically moves misplaced pieces when her room expands.
- **Alcove floor:** starts as textured bare dirt; Isako lays wooden planks tile-by-tile (`wood_plank`, conserved 1:1) and extends planking across newly carved floor when her room grows to Studio/Sanctum (refunding out-of-bounds planks into alcove storage on viewport shrinks).
- **Offline `easel` pipeline (`/etc/profiles/per-user/svein/bin/easel`):** Pre-export compact `@2x.png` transparent sticker sprites (`< 200 KB` total embedded via `include_bytes!`): 6 unified-scale Isako poses (`#3d3546` dark hair + crimson AR visor), 3 Mojo poses, and static slot props.
- **Single-Canvas Opaque Blit (~100 LOC, `< 2 MiB` RAM, zero `resvg`, zero LRU cache):** Top-right `LivingZone` (inside `series` so focusing `users`/`playlist` never intersects it) composites `solid #1e2127 backdrop + owned props + actors` via `image::imageops::overlay` into **one** `RgbaImage` + **one** `ratatui_image::Protocol` slot, re-encoded **only on Living Space state change** (`0 Hz` when Isako is on the factory floor).
- **Diegetic *Dennou Coil* Threshold (`╠╤╣` Airlock):** Crossing out of `LivingZone`, `5×5` visual `easel` Isako snaps her crimson visor (`hatch_visor`, 1t) → cyan scanline (`░▒`) → emerges onto the factory floor as her `2×2` Unicode cyber-glyph (`╭═`/`▐.`).
- **Z-Order & Terminal Fallbacks:** Whenever any modal/overlay opens or `panes.bounds(focus.name())` intersects `living_rect`, the protocol `Image` widget is suppressed completely. Visual pixel mode activates on `Kitty | Iterm2` (opt-in `Sixel`); `Halfblocks`, `ColorDepth::Limited`, `tmux`, and SSH auto-fallback to strict single-width Unicode glyphs (`unicode-width == 1, Emoji = No`, enforced at `Catalog::load`).
- **3 `RoomTierDef` Carve-Out Stages:** `Mezzanine Alcove` (`16×7` on `78×34` / `14×5` on `48×24`) → `Workshop Studio` (`24×9` / `16×5`) → `Encoder Sanctum` (`30×10` / `18×5`, keeping all prop buffs active on small terminals).

### Phase 4+ Expansion Hook: Endgame Destinations (Zero Code Needed Now)
Once Isako hits endgame and her automated factory + `Builder` Mojos no longer need her hands, the **exact same `ProjectEscrow` + `catalog.ron` + `Rest/Away` mechanism** cleanly supports building parts for off-screen destinations she can visit while the factory hums (e.g., **parts for a theme park she visits with Yasako**, **benches for a hiking trail**, etc.) — giving her somewhere fun to go during steady-state operation without any architectural rewrite.

---

## 4. Dual-Track Pain-ROI Brain, Human-Gofer Phase & Day-1 Dumb Mojos

- **Dual-Track `Director` (~210 LOC):**
  - `world.macro_project: Option<ProjectEscrow>` fills passively from surplus above `operational_reserve` across nights (`[Sanctum 42% · brass 1,008/2,400 · ~2.1h]`).
  - **What Isako does is weighed, not scripted** (`chores.rs`). The Director still decides *what to chalk out*; what she does next is a choice between `Chore`s: build, furnish, grove, snack, trade, each part of the project, coal, tend machines, tidy, swim, loaf. Each has a *worth* to the workshop, with diminishing returns in what there is already, times how much she *likes* it (building and treats high, manual labour low), times how *fresh* it feels. Boredom grows while she does a thing, halves in about 6 minutes, and wears off treats faster. A machine she has never built is worth half as much again. What she is in the middle of counts double, so she finishes a batch before wandering off. She's twelve: it needn't be efficient.
  - *Time off* is a swim, fishing at the pond, a snack, a read, or just sitting. Each kind also carries half the boredom of the others, so a second kind doesn't simply follow the first.
  - *Pond fishing:* a small permanent pond (`SurfaceTile::Pond { fish }`) sits in a quiet edge clearing clear of factory lanes; Isako crafts a `fishing_rod` from `wood_plank`s, casts a line from the bank (catch & release), and puts the rod away in her alcove afterward.
  - *Reusable terrain (`terrain.rs`):* edge-to-edge ground cover (`Dirt`, `Meadow`, `Pebble`, `Moss`, `Wildflower`, `Reed`) plus clearable `Bush`es, harvestable `Rock`s, river, and pond are composable `FeatureBounds` stamps reusable by Phase 4 destinations.
  - *Swimming:* every few seconds she drifts to a neighbouring water tile, always one she can get home from.
  - *Books:* 20 scrip each, never sold on. A new book is read once and then goes on the shelf. While the shelf has room she buys new ones and doesn't reread; when it's full she stops buying and takes old ones down. Without a shelf she doesn't buy or read.
  - *Where she sits:* under a grown tree or on the bench, to read or to space out. Under a tree she may fall asleep. The tree she's under isn't felled.
  - *The bridge* gets a short dirt path at both ends when it's finished (once; machines and belts may be built over it). After that she may put a bench beside it, on the far side only. She plants no trees where the bench would go.
  - *The flowerbed & beauty drive:* once the bridge is finished, a tilled flowerbed (`GroundTile::Flowerbed`) sits on the southwest side of the river beside her bench. Cheap `flower_seed`s (4 scrip for 4 at the Trade Post, never resold) sow four varieties (`Cosmos`, `Marigold`, `Bellflower`, `Daisy`). Left untended, mature blooms slowly spread into bare soil, spill strays onto adjacent far-bank grass, and vigorous varieties slowly outcompete delicate ones. Isako's environmental beauty drive (`Whims::beauty_need`) rises on the plain factory floor and drains simply by being in her organised living space or beside her blooming flowerbed; tending the bed (`Chore::Garden`) and organising her alcove (`Furnish`, `Flooring`, `Rearrange`) also help directly, and when the bed is already in order she knows reading a book on her bench beside it will fulfill her beauty drive.
  - *Across the river:* without a bridge, nothing on the far bank is counted, fetched, felled, planted or built on (`World::cut_off`). The river runs on under the status line, so there's no way round its end.
  - *Not weighed:* overfull pockets, and clearing machines out of a workshop that shrank.
  - *Coal:* having some (`world.coal_heap`, a pile by the chat that nobody tidies away) is worth a lot to her, putting it in a furnace very little. While a furnace is cold and there is coal, she finds something else to do. After 2 minutes cold it starts to nag at her, more and more, until she does it herself.
  - On micro-cycles, `Director` never stalls on `macro_project`; it interleaves short wins: `Emergency` → `SpeedUpMacro` (pain/ROI scoring in `u64` over **rolling-window** `recent_demand` — emergently building `Smelter → Press → Belts → Assembler → Crusher → Gantry` and adding parallel processors) → `CoopPod` (`1.5×` credit bonus) → `LifeAndUpkeep` (cheap Night-1 makeshift furniture, coffee/tea/ramen, Sanctum upgrades & breaks).
- **Automatic Gofer-to-Belt Handoff:** `port_needs_gofer(world, pos, port)` is true iff no properly oriented belt connects to that port. Isako fills hungry ports in bounded bursts (`< 2` → `6`), leaving craft windows to lay belts tile-by-tile (pulling from partial belt dead-ends while building); the exact tick a belt connects, gofering stops automatically. Emits grounded `ComplainEvent` barks (`SlowHandCraft`, `HumanGofer`, `FirstBeltConnected`).
- **Day-1 Dumb Mojos → Upgraded Bots (Same `WorkerPool`, ~80 LOC, 0% Griefing):**
  - `Mojo-1` & `Mojo-2` start at `MojoTier::Dumb` (`carry_cap = 1`, `0.5×` speed): Coal-Boy + Copycat-Crumb. Typed machine slots structurally reject wrong items; Mojos never touch Isako's inventory, machine inputs (except furnace fuel and the alcove's storage), or `world.reserved`. Safe ~8% seeded comedy (`WrongItemBonk` rock-into-firebox → *"That's andesite, genius. It doesn't burn."*, `StaleBeltBlink`, `HeadBonk`/`ShinyStare`, `WarmNap`).
  - *What they carry*, in order: coal to any furnace holding less than 4 (from the heap, storage, or a machine), parts for what Isako is making (to the alcove), finished goods from unbelted machines while they're for any active project requirement or storage is short of them (into the nearest crate), then litter. Each looks at what the others are already on, so no two go for the same thing.
  - `mojo_directive_v1` → `MojoTier::Hauler` (`carry 4`, `0%` mistakes); `mojo_kira_kernel_v2` → `MojoTier::Builder` (`carry 8`, constructs `world.ghosts` in parallel with Isako).

---

## 5. Layout Engine, CRDT Slipstream, Trace Buffer & Testing

- **Algorithmic 2-Plane Layout (`layout.rs`, `< 2 ms`):** Production DAG + area-budgeted scoping (`≤ 55%` floor) → proportional zones (`LivingZone`, `WestFrontier`, `PowerSpine`, `EastDock`, `ProductionFloor`) with Sugiyama layering + heavy `existing_machine_reuse_bonus` → negotiated-congestion A\* surface belts (`0.2` same-item tap emergently creates main buses) + ~60-LOC underfloor `KineticTile` shafts → machine-first world ghosts + resize immunity (transient shrinks clip viewport only).
- **Chat Mining (`chat_mine.rs`):** Post-render upper-third `Buffer` scan (skipping `image_regions()` and unrevealed spoilers), visibly erasing mined cells (`' '`) while at the live tail — even when chat is focused — while Isako invades the chat box with her pickaxe, and cleanly hiding her holes/sprite whenever the user scrolls back, selects text, or searches; duplicate-line-safe positional scroll window `quarry_rows`.
  - *No magic:* unmined letters are rock, blank and mined-out cells are open. She enters and leaves through the east margin, walks only open cells connected to it (word gaps included), and strikes only letters orthogonally next to her. She rides along with her line when chat scrolls.
  - *Mineshafts:* when the ore she wants is buried, she takes the cheapest dig to it, which favours horizontal shafts on every third row (two intact rows between, keyed on the line's `seq_id` so they survive scrolling) and picks ore out of the rows directly above and below. Digging in from a line's end, or a short crosscut up or down through intact rows, is chosen when it is cheaper than a new shaft. Miner rigs use the same targeting.
- **Walking (`step_avoiding_obstacles`):** the Living Space walls are solid; the only way in or out, for Isako and Mojos alike, is `ZoneRects::hatch()`, the same cell the renderer draws and the crossing animation plays at.
- **Bottom-right HUD (`ZoneRects::hud`):** one reserved column holding `Recent` and, directly above it if there is space, `Inventory 12/16`: what Isako is carrying, a row for each kind (`Iron Ore 14`), in catalog order. It is always 4 rows and borders, never fewer: when `[ Slipstream Comms ]` pushes the HUD up, `Recent` gets shorter instead. Space means those 6 rows (and up to 3 spare for the push) once the largest Living Space, an east dock machine and everything already built there have theirs. Nobody builds, walks, or mines rocks under the HUD; dock machines that no longer fit the dock go beside it on the production floor.
- **Mouse-hover inspection (`factory_view/inspect.rs`):** Coalesced pointer motion (`Delivery::Latest(UpdateKey::MouseHover)`, zero redraws outside the active canvas) displays a smart floating tooltip card for every object on the workshop map—header project BOM, Isako's pockets and current chore, Mojos, machines (recipe, status badge, fuel/power, itemized input/output buffers), Storage Crates, Alcove Workbench storage, Living Space props & floorboards (docking cleanly outside the Kitty/iTerm2 pixel image rect when `easel` pixel mode is active), chalk blueprint ghosts, belts/splitters/tunnels, shafts, trees (including overhanging `Spacious` canopies), pond, river, and every outdoor ground tile—never painting over `focus_punch`.
- **What Isako can carry:** 4 kinds, 16 items in all (`POCKET_KINDS`, `POCKET_ITEMS`). Slipstream Scrip is money, not a load, and takes no space. Mojos keep their own `carry_cap`.
  - *The alcove is storage:* `alcove_workbench` holds any amount of anything. Hand-crafts draw on her pockets and the alcove together, so a craft bigger than one load is gathered there in trips; a floor `storage_crate` is kept beside the production floor for factory ingredients and project batches, and escrow sweeps from crates and the alcove alike above one workshop-wide `operational_reserve`, never from her pockets.
  - *Assembler fallbacks:* `deployer_assembler` can slowly assemble ingredients whose dedicated machines unlock at higher tiers (`andesite_alloy`, `cured_belt_strip`, `wood_plank`), yielding automatically once a faster dedicated machine (`sawmill`, `bulk_washer`, `heated_mixer`) is placed. Final hand-craftable machines, tools, props, and benches stay handmade at her workbench. Once a processor is fed and running for a project batch, Isako releases the chore to take a break while Mojos haul finished goods to the nearby crate.
  - *Making room:* she first puts down what the current job doesn't need, in the nearest crate or the alcove, or on the ground when that is more than 20 tiles away. What the job does need only ever goes to the alcove.
  - *Mining:* ore she has no room for stays behind as rubble. It was never collected, so it isn't in the ledger.
  - *Older saves:* pockets over the limit are walked to the alcove first.
- **Saves outlive catalog changes (`ids.rs`):** a save lists the names its item, machine, recipe, prop and milestone numbers stand for, and they are looked up by name when it is read. Adding entries to `catalog.ron`, anywhere, needs no migration. Only removing or renaming something a workshop uses, or changing the size of a machine it has, makes that save unreadable. A new field needs `#[serde(default)]`.
- **Forestry & Early Trade Economy (Phase 2.5):**
  - Periods (`.`) mined from upper-third chat yield `tree_seed`s; Isako plants and grows a physical Timber Grove (`SurfaceTile::Tree` sprout → sapling → mature) inside `zones.grove` to harvest `wood_log` → `wood_plank` for wooden Windmills, Cogwheels, Crates, and Living Space furniture (with T2 `Sawmill` automating planks & grove harvest, and `smelt_charcoal` converting surplus wood into coal when coal is scarcer than wood).
  - Early `trade_post` (`0 SU`, built from stone) trades surplus items for `credit_scrip` and imports non-mineable `leather` (T1 belts, graduated to T2 synthetic belts via `Bulk Washer`) and `sail_cloth` (Windmill sails) plus emergency wood when empty, all governed by a single integer **marginal scarcity valuation** (`marginal_value(item)`) so Isako plants scarce seeds, protects scarce wood from the kiln, and sells only true surplus.
  - Multi-machine scaling (2nd Windmill when SU is tight, parallel dual Smelters behind `Millstone Crusher` via `Splitter`), in-place `upgrade_from` machine/belt upgrades, active Provisions consumption (`canned_coffee`, `pour_over_tea`, `cup_ramen`, `kirabug_treat`), and RPM-scaled belt/machine cadence.
- **4-Friend CRDT Slipstream & Arguing (`CrdtState::factory_depot`, Phase 2 `v17`):**
  - Single `LwwMap<UserId, FactoryDepotManifest>` (≤ 4 keys, `< 2 KiB`, string slugs so `catalog.ron` edits never bump `PROTOCOL_VERSION` again).
  - Fields: `tech_tier`, `last_active_sec`, `vault`, `wanted`, `shipped_to`, `received_from` (atomic multi-device peer-pod claim + adoption gate + component-wise `max()` merge-on-write), `relay_contrib`, `role_claim`.
  - Active specialty claims gated by live `UiSnapshot.peers` (`Present`) + `last_active_sec <= 5 min`; strict deterministic total priority tie-break + SLA decay converges in 1 sync cycle with zero oscillation; **0 wire strings** (derived `[ Slipstream Comms ]` banter seeded by `(epoch, ts, slug)`).
  - Flushed ≤ once/60s via dedicated `UserAction::SyncFactoryDepot` (bypasses immediate `refresh_ui()` `GetView` allocation).
- **Rendezvous Trace Buffer & Pre-Session `--fetch-trace` (`Phase 2 v17`):**
  - Strictly OFF `CrdtState` (`ServerControl::FactoryTraceBatch`, reliable control stream every 30–60s, dropped silently while disconnected).
  - **Input-only deterministic stream:** `2–3 KiB` deflated keyframes every 5–10 min + external inputs only (`ChatOreSample` ore-class coords, viewport/focus changes, depot syncs, `DecisionMark`s — **zero raw chat text**, zero speaker names, zero belt/tick spam).
  - At `~60–80 KiB/hr`, **`2 MiB/user` retains ~25–33 active hours (~3–4 weeks of 1 hr/day sessions)** in 8 MiB server RAM (hard server caps: `32 KiB` max batch, `1 batch / 15s` token bucket, `16 MiB` global cap across max 16 users).
  - Retrieved via **pre-session `ServerControl::FetchFactoryTrace`** (mirroring `TransferAuth` at accept/classify so `dessplay --fetch-trace <user>` reuses `.env` / saved password + TOFU cert and **never kicks/supersedes the operator's live TUI**!) and replayed via `cargo run -p dessplay --example factory_replay` (`< 5 ms` seek → exact ANSI frame + AI Inspector + regression-test export).
- **Fast 3-Layer Testing (`< 1.5s` under `cargo nextest run`):**
  1. *Unmodified `catalog.ron` analytical gates (`< 20 ms`):* strict single-width non-emoji glyph allowlist, exact art dimensions, fixed-point reachability (full + quiet `{stone, coal}`), and `catalog_pacing_in_bounds` (`[50h, 100h]` build-out, `[10m, 45m]` Night-1 Smelter+Press).
  2. *Unscaled windowed sims (`~300 ms`):* full `1.0h` Night-1 headless run (`14,400` ticks) + tier-seeded `proptest_cases(32)` with random resizes, quiet-chat droughts, overstress, and `RoleClaim` clashes.
  3. *Scaled-quantity E2E `proptest` (`~500 ms`):* `Catalog::scaled_for_e2e_test(div)` runs Day-1 empty alcove → full T4 Sanctum + Relay per seed, verifying per-tick conservation of mass and zero deadlocks.
  4. *`perf.rs` gates:* `< 3%` idle CPU, `< 10%` playback CPU, `< 50 ms` UI latency, constant `< 15 KiB` SQLite save blob.

---

## 6. Phased Delivery & Maintainability Budget (~4,445 Prod LOC vs v1's 77,118)

| Phase | Scope | Est. Prod LOC | Wire / `stable` Impact |
|---|---|---:|---|
| **Phase 1: Core Vertical Slice** | Freeze v1 behind `HouseguestMode` (initial default stays untouched Osaka + one-time flip ready); lift `ui/cells.rs`; add `ron`; headless `dessplay/src/factory/` + `ui/factory_view/`; zero-thin-air `catalog.ron` (T0–T2 core + cheap makeshift furniture + analytical pacing & reachability tests); `ProjectEscrow` + Dual-Track Pain-ROI Director + gofer bootstrap + Day-1 Dumb Mojos → `Hauler`; underfloor kinetic shafts; chalk ghosts; local SQLite `DepotBridge`; focus punch-through; 3-layer `proptest` suites + `perf.rs` `< 3%` CPU gate. | **~2,775** | **None** (0 protocol bump, 0 SQLite migration) |
| **Phase 2: CRDT Slipstream + Arguing + Rendezvous Trace** | `CrdtState::factory_depot` + deterministic export negotiation + derived `[ Slipstream Comms ]` arguing; non-CRDT `FactoryTraceBatch` + bounded server ring + pre-session `dessplay --fetch-trace <user>` + `factory_replay` example; `snapshot-v16.bin` + `CrdtStateV16` + `compact::rebuild`. | **~850** | **Single clean `v16 → v17` bump + `stable` advance** |
| **Phase 2.5: Trees, Early Trade & Marginal Scarcity Economy** | Periods (`.`) → `tree_seed` → Timber Grove (`SurfaceTile::Tree`) → `wood_log`/`wood_plank` + `Sawmill` + charcoal kiln; early `trade_post` importing non-mineable `leather` & `sail_cloth`; unified integer `marginal_value` scarcity heuristic; multi-machine scaling (2nd Windmill, Crusher → Splitter → dual Smelters), in-place `upgrade_from`, active Provisions buffs, RPM speedup, live crate fill bars & stock readout. | **~650** | **None** |
| **Phase 3: Visual `easel` Living Space + Full `catalog.ron`** | `LivingZone` + 3 `RoomTierDef` stages + full cheap→mid→factory Living Space slot ladder (incl. coal lamp → electric lights, corner stack → fridge, pointless bookshelf) + single-canvas `easel` PNG compositor (`< 2 MiB` RAM) + diegetic `╠╤╣` threshold switch; expand `catalog.ron` to full chain + `mojo_kira_kernel_v2` + Relay Stages I–IV & `V+` with zero engine edits. | **~820** *(+ `easel` PNGs & RON)* | **None** |
| **Phase 4+ (Future)** | Endgame destinations via existing `ProjectEscrow` + `Away` states (theme park with Yasako, hiking-trail benches, etc.) | Data-driven | **None** |
| **Total v2 (Phases 1–3)** | Complete 60–90h IdleFactory + Day-1 Mojos + evolving visual Living Space + 4-friend co-op + time-travel traces | **~4,445 prod** *(~6.5k w/ tests)* | **~17–18× smaller than v1 (121,809 LOC)** |
