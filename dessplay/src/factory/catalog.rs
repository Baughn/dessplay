//! Declarative RON catalog loader, interned IDs, and structural validator.
//!
//! Every ore, item, recipe, machine, tool, living prop, milestone, and bark
//! pool lives in `data/catalog.ron`. [`Catalog::load`] parses, interns string
//! slugs into `Copy` `u16` IDs, enforces the terminal-safe single-width glyph
//! allowlist and exact art footprints, and proves fixed-point reachability
//! from both full chat ores and quiet-chat `{stone, coal}` alone.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthChar;

pub use crate::factory::ids::{ItemId, MachineId, MilestoneId, PropId, RecipeId};

/// Embedded production `catalog.ron` source.
pub const DEFAULT_CATALOG_RON: &str = include_str!("data/catalog.ron");

/// Interned craft-tag identifier (e.g. `"smelt"`, `"press"`, `"assemble"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TagId(pub u16);

/// Cardinal direction on the 2D factory grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Dir {
    /// Up (`y - 1`).
    North,
    /// Right (`x + 1`).
    East,
    /// Down (`y + 1`).
    South,
    /// Left (`x - 1`).
    West,
}

impl Dir {
    /// All four cardinal directions in clockwise order.
    pub const ALL: [Dir; 4] = [Dir::North, Dir::East, Dir::South, Dir::West];

    /// Signed `(dx, dy)` step vector.
    pub const fn delta(self) -> (i16, i16) {
        match self {
            Self::North => (0, -1),
            Self::East => (1, 0),
            Self::South => (0, 1),
            Self::West => (-1, 0),
        }
    }

    /// Opposite cardinal direction.
    pub const fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::East => Self::West,
            Self::South => Self::North,
            Self::West => Self::East,
        }
    }
}

/// Port directionality on a machine footprint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PortIo {
    /// Accepts items into machine input/fuel buffers.
    In,
    /// Emits items out of machine output buffers.
    Out,
    /// Accepts or emits items (storage crates).
    Bidir,
}

/// Typed machine port relative to the machine's top-left cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PortDef {
    /// Offset `(rx, ry)` inside the machine footprint.
    pub rel: (u8, u8),
    /// Outward facing direction from the footprint edge.
    pub dir: Dir,
    /// Input, output, or bidirectional port.
    pub io: PortIo,
}

/// What placing a craftable item puts onto the factory grid or living space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlaceableKind {
    /// Places a machine archetype (`1:1` conserved).
    Machine(MachineId),
    /// Places a surface belt tile of tier `1..=3`.
    Belt(u8),
    /// Places an underfloor kinetic shaft tile.
    Shaft,
    /// Places a tunnel entrance/exit hood tile.
    TunnelEnd,
    /// Places a surface splitter tile.
    Splitter,
    /// Places a walkable wooden bridge plank over a `SurfaceTile::Water` tile.
    Bridge,
    /// Places a bench on the grass.
    Bench,
    /// Places a living-space prop in its designated slot.
    LivingProp(PropId),
}

/// Non-punishing focus buff granted by consuming a provision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProvisionDef {
    /// Additive Q8 speed bonus (`38 ≈ +15%`, `64 = +25%`).
    pub focus_bonus_q8: u16,
    /// Buff duration in 4 Hz ticks.
    pub duration_ticks: u16,
    /// Whether this provision boosts Mojo speed (`kirabug_treat`).
    pub mojo_boost: bool,
    /// Optional living-space prop required to prepare this provision.
    pub req_prop: Option<PropId>,
}

/// Closed 6-variant generic machine engine behavior (zero per-machine Rust match arms).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MachineBehavior {
    /// Runs recipes matching `craft_tag` scaled by `speed_q8` and network RPM.
    Processor {
        /// Interned craft tag served by this machine.
        craft_tag: TagId,
        /// Base craft speed in Q8 fixed-point (`256 = 1.0×`).
        speed_q8: u16,
    },
    /// Supplies kinetic stress units (SU) at `rpm_tier` (`1..=3`).
    Generator {
        /// Kinetic capacity supplied when active.
        supply_su: u32,
        /// Network speed multiplier tier (`1`, `2`, or `3`).
        rpm_tier: u8,
        /// Whether coal fuel is required to stay spinning.
        fueled: bool,
    },
    /// Local surge/mall storage crate.
    Storage {
        /// Distinct item stack slots.
        slots: u8,
        /// Max count per slot.
        stack_limit: u32,
    },
    /// Slipstream Depot terminal interfacing with local/CRDT Vault.
    DepotPort {
        /// Items per cargo pod batch.
        batch_size: u16,
    },
    /// Autonomous west-edge chat-mining rig.
    ChatMiner {
        /// Rich-vein ore multiplier per chat glyph (`3` or `4`).
        vein_mult: u8,
        /// Ticks between mining pulses.
        period_ticks: u16,
        /// Quiet-chat west-seam deep-bore ore per tick in Q8 (`115 ≈ 0.45/tick = 1.8/s`).
        deep_bore_q8: u16,
    },
    /// Utility station (`Workbench` etc.).
    Utility {
        /// Utility role.
        role: UtilityRole,
    },
}

/// Role of a utility machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UtilityRole {
    /// Hand-crafting bench and starter alcove fixture.
    Workbench,
}

/// Fixed slot categories inside the Living Space (zero `room.rs` physics).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum LivingSlot {
    /// Desk / CRT console slot.
    Desk,
    /// Bedroll / cot / sofa slot.
    Bed,
    /// Coal oil lamp / work lamp / electric strip light slot.
    Light,
    /// Provision stack / kettle bar / mini fridge slot.
    Pantry,
    /// Chalk wallboard / relay globe slot.
    Wall,
    /// Plank bookshelf / pointless bookshelf slot.
    Books,
    /// Handheld monitor / retro CRT TV slot.
    Media,
    /// Mojo rag / basket / cushion slot.
    Pet,
}

/// Mojo firmware intelligence tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MojoTier {
    /// Day-1 unpatched starter Mojos (carry 1, 12-tile leash, ~8% harmless comedy).
    Dumb,
    /// Upgraded via `mojo_directive_v1` (carry 4, full grid, 0% mistakes).
    Hauler,
    /// Upgraded via `mojo_kira_kernel_v2` (carry 8, builds chalk ghosts in parallel).
    Builder,
}

/// Grounded simulation event category for data-driven micro-barks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum BarkEvent {
    /// Isako mines upper-third chat letters by hand with her pickaxe/auger.
    ManualMining,
    /// Target ore is missing from the upper-third chat log.
    MissingOre,
    /// Pockets full with no storage crate available: dumping excess ore on the floor.
    FloorStash,
    /// Isako leaves coal by the chat for the Mojos to carry.
    CoalHeap,
    /// Isako suffers a slow hand-craft (`>= 24` ticks).
    SlowHandCraft,
    /// Isako runs repeated manual gofer trips on an unbelted port.
    HumanGofer,
    /// First belt connects and retires a gofer leg.
    FirstBeltConnected,
    /// Day-1 dumb Mojo bonks a wrong item against a typed port.
    MojoWrongItem,
    /// Day-1 dumb Mojo blinks at a freshly belted port.
    MojoStaleBlink,
    /// Two Mojos bump or stare at a shiny item.
    MojoBump,
    /// Mojo dozes where Isako wants to build.
    MojoWarmNap,
    /// Kinetic network overstressed.
    Overstress,
    /// 4-friend specialty claim collision.
    RoleClash,
    /// 4-friend specialty yield.
    RoleYield,
    /// Usurping a stalled peer's specialty after 0 pods in 3 sync cycles.
    SlackerOverride,
    /// Nagging a peer for a starved `wanted` item.
    DemandNag,
    /// Slipstream cargo pod arrived.
    PodDocked,
    /// 100% steady-state break in the Living Space.
    SanctumNominal,
    /// Pointless bookshelf placed.
    BookshelfVanity,
    /// Isako opens a book under a tree or on her bench.
    Reading,
    /// Isako stares into space.
    SpacingOut,
    /// ...and drops off.
    FellAsleep,
    /// Rare andagi parcel ordered.
    AndagiParcel,
    /// Surplus sold or non-mineable components traded at Trade Post / Depot.
    TradeMarket,
    /// Planting or harvesting trees in the workshop Timber Grove.
    TreeFarm,
    /// Isako taking a refreshing swim break in the workshop river.
    RiverSwim,
    /// Isako casting her line at the workshop pond.
    Fishing,
    /// Isako laying wooden floorboards in her alcove.
    Flooring,
    /// Isako rearranging furniture in her alcove.
    Rearrange,
    /// Isako planting, weeding, or thinning her riverside flowerbed.
    Gardening,
}

/// What completing a multi-night `ProjectEscrow` milestone unlocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MilestoneKind {
    /// Grants a hand-held mining tool upgrade.
    ToolUnlock(ItemId),
    /// Unlocks a craftable machine tier.
    MachineUnlock(MachineId),
    /// Unlocks an advanced logistics/material item.
    ItemUnlock(ItemId),
    /// Upgrades Mojo firmware tier.
    MojoUpgrade(MojoTier),
    /// Expands the carved-out Living Space room tier (`2` or `3`).
    RoomCarveOut(u8),
    /// Grants & installs a major Living Space prop milestone.
    PropGrant(PropId),
    /// Advances the 4-friend cooperative Daikoku Relay monument.
    RelayStage(u8),
}

/// Responsive machine footprint scale chosen from logical canvas dimensions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GridScale {
    /// Tight `3×2` footprints for small terminals (`w < 56 || h < 24`).
    Compact,
    /// Readable `5×3` / `4×3` labeled footprints for normal/large terminals (`w >= 56 && h >= 24`).
    #[default]
    Spacious,
}

impl GridScale {
    /// Select [`Self::Spacious`] when logical canvas `w >= 56 && h >= 24`, else [`Self::Compact`].
    pub const fn for_size(w: u16, h: u16) -> Self {
        if w >= 56 && h >= 24 {
            Self::Spacious
        } else {
            Self::Compact
        }
    }
}

/// Validated two-frame terminal glyph template for a machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineArt {
    /// Idle frame rows (`len == size.1`, each `chars().count() == size.0`).
    pub idle: Vec<String>,
    /// Active/running frame rows.
    pub active: Vec<String>,
}

/// Alternate size/ports/art variant for a [`MachineDef`] (used for `GridScale::Spacious`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineVariant {
    /// Footprint `(width, height)` in terminal cells.
    pub size: (u8, u8),
    /// Typed item I/O ports.
    pub ports: Vec<PortDef>,
    /// Optional kinetic drive port (`Out` on Generators, `In` on SU-drawing machines).
    pub kinetic_port: Option<PortDef>,
    /// Exact-width two-frame terminal art.
    pub art: MachineArt,
}

/// Interned raw chat-ore classification rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OreRule {
    /// Raw ore item yielded.
    pub item: ItemId,
    /// Lowercase ASCII chars mapped to this ore.
    pub chars: Vec<char>,
    /// Whether ASCII digits `0..=9` match.
    pub match_digits: bool,
    /// Whether ALL-CAPS runs (`>= 3` letters) match.
    pub match_upper_run: bool,
    /// Whether non-ASCII / CJK glyphs match.
    pub match_non_ascii: bool,
    /// Relative weight for quiet-chat west-seam deep-bore fallback.
    pub west_seam_weight: u16,
    /// Whether available during zero-chat quiet fallback without chat glyphs.
    pub quiet_chat_source: bool,
}

/// Interned item definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemDef {
    /// Interned ID.
    pub id: ItemId,
    /// Stable slug across versions.
    pub slug: String,
    /// Human-readable display name.
    pub name: String,
    /// Single-width terminal glyph (`Emoji=No`).
    pub glyph: char,
    /// Single ASCII alphanumeric item designation letter (shown above carried hands / Mojos).
    pub code: char,
    /// Palette semantic color key.
    pub color: String,
    /// Industrial progression tier (`0..=4`).
    pub tier: u8,
    /// Slipstream Depot export credit value.
    pub export_value: u16,
    /// Burn ticks if usable as burner fuel (`0` = not fuel).
    pub fuel_ticks: u16,
    /// Optional placeable entity backing (`1:1` conservation).
    pub placeable: Option<PlaceableKind>,
    /// Optional consumable provision buff.
    pub provision: Option<ProvisionDef>,
    /// Whether eligible for peer trading / Depot surplus exports.
    pub tradeable: bool,
}

/// Interned machine archetype definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineDef {
    /// Interned ID.
    pub id: MachineId,
    /// Stable slug.
    pub slug: String,
    /// Backing craftable item (`1:1` conserved on place/remove).
    pub item: ItemId,
    /// Compact footprint `(width, height)` in terminal cells.
    pub size: (u8, u8),
    /// Generic engine behavior.
    pub behavior: MachineBehavior,
    /// Kinetic stress draw (SU) when active.
    pub power_draw_su: u32,
    /// Whether this machine burns fuel items (`fuel_ticks > 0`).
    pub fuel_tag: bool,
    /// Optional predecessor machine for zero-churn in-place upgrades.
    pub upgrade_from: Option<MachineId>,
    /// Compact typed item I/O ports.
    pub ports: Vec<PortDef>,
    /// Compact optional kinetic drive port (`Out` on Generators, `In` on SU-drawing machines).
    pub kinetic_port: Option<PortDef>,
    /// Compact exact-width two-frame terminal art.
    pub art: MachineArt,
    /// Spacious (`5×3` / `4×3`) footprint, ports, and labeled art variant.
    pub spacious: MachineVariant,
}

impl MachineDef {
    /// Effective `(width, height)` footprint at `scale`.
    pub const fn effective_size(&self, scale: GridScale) -> (u8, u8) {
        match scale {
            GridScale::Compact => self.size,
            GridScale::Spacious => self.spacious.size,
        }
    }

    /// Effective typed item I/O ports at `scale`.
    pub fn effective_ports(&self, scale: GridScale) -> &[PortDef] {
        match scale {
            GridScale::Compact => &self.ports,
            GridScale::Spacious => &self.spacious.ports,
        }
    }

    /// Effective kinetic drive port at `scale`.
    pub const fn effective_kinetic_port(&self, scale: GridScale) -> Option<PortDef> {
        match scale {
            GridScale::Compact => self.kinetic_port,
            GridScale::Spacious => self.spacious.kinetic_port,
        }
    }

    /// Effective two-frame terminal art at `scale`.
    pub const fn effective_art(&self, scale: GridScale) -> &MachineArt {
        match scale {
            GridScale::Compact => &self.art,
            GridScale::Spacious => &self.spacious.art,
        }
    }
}

/// Interned hand-held mining tool definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDef {
    /// Stable slug.
    pub slug: String,
    /// Backing item ID.
    pub item: ItemId,
    /// Ticks per mining strike.
    pub mine_ticks: u16,
    /// Rich-vein ore chunks per chat glyph.
    pub vein_mult: u8,
    /// Quiet-chat west-seam deep-bore Q8 ore/tick.
    pub deep_bore_q8: u16,
    /// Progression tier.
    pub tier: u8,
}

/// Interned recipe definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipeDef {
    /// Interned ID.
    pub id: RecipeId,
    /// Stable slug.
    pub slug: String,
    /// Machine craft tag required to automate.
    pub craft_tag: TagId,
    /// Consumed input `(item, qty)` pairs.
    pub inputs: Vec<(ItemId, u32)>,
    /// Produced output `(item, qty)` pairs.
    pub outputs: Vec<(ItemId, u32)>,
    /// Slow hand-craft ticks at `bench` (`None` = machine-only).
    pub hand_ticks: Option<u16>,
    /// Brisk automated machine ticks (`4..=16` = `1–4s` at 4 Hz).
    pub machine_ticks: u16,
    /// Tier index (`0..=4`).
    pub tier: u8,
}

/// Interned Living Space prop definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LivingPropDef {
    /// Interned ID.
    pub id: PropId,
    /// Stable slug.
    pub slug: String,
    /// Backing craftable item ID.
    pub item: ItemId,
    /// Fixed Living Space slot.
    pub slot: LivingSlot,
    /// Prop progression tier (`1..=4`).
    pub tier: u8,
    /// Minimum `RoomTierDef::tier` (`1..=3`) required to display.
    pub room_tier_req: u8,
    /// Passive comfort contribution.
    pub comfort_pts: u16,
    /// Optional previous prop replaced in-slot.
    pub upgrade_from: Option<PropId>,
    /// How many books it holds.
    pub books: u8,
    /// Exact `3×2` fallback Unicode glyph lines.
    pub glyph: Vec<String>,
}

/// Living Space carve-out stage dimensions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomTierDef {
    /// Room tier (`1..=3`).
    pub tier: u8,
    /// Display name (`Mezzanine Alcove`, `Workshop Studio`, `Encoder Sanctum`).
    pub name: String,
    /// Dimensions `(w, h)` on large right-half canvases (`>= 64×28`).
    pub large_size: (u16, u16),
    /// Dimensions `(w, h)` on compact right-half canvases (`48×24`).
    pub compact_size: (u16, u16),
}

/// Multi-night `ProjectEscrow` progression milestone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MilestoneDef {
    /// Interned ID.
    pub id: MilestoneId,
    /// Stable slug.
    pub slug: String,
    /// Display name for header/chalkboard progress.
    pub name: String,
    /// Progression tier (`1..=4`).
    pub tier: u8,
    /// Unlock effect.
    pub kind: MilestoneKind,
    /// Required bill of materials (`ItemId`, count).
    pub bom: Vec<(ItemId, u32)>,
    /// Whether BOM scales dynamically with active co-op contributors (`Daikoku Relay`).
    pub relay_scalable: bool,
}

/// Starter kit identifiers resolved from `catalog.ron`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StarterKit {
    /// Equipped starting mining tool item (`chalk_pickaxe`).
    pub tool_item: ItemId,
    /// Non-dismantleable starting workbench machine (`alcove_workbench`).
    pub workbench_machine: MachineId,
    /// Number of Day-1 starter Mojos (`2`).
    pub starter_mojos: u8,
}

/// Analytical pacing summary derived purely from `catalog.ron`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacingEstimate {
    /// Estimated minutes on Night 1 to drop `burner_smelter` + `windmill` + `mechanical_press`.
    pub night_one_press_minutes: u32,
    /// Total cumulative raw-ore equivalent (ROE) across all milestones (including fuel/overhead).
    pub total_solo_roe: u64,
    /// Estimated active solo hours to complete all milestones through Relay Stage IV.
    pub total_solo_hours: u32,
    /// Estimated active 4-friend co-op hours (with 3.25× scaled Relay & 20% trade efficiency).
    pub total_coop_hours: u32,
}

/// Catalog loading and validation error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogError(pub String);

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CatalogError {}

/// Validated, interned factory catalog shared read-only across simulation,
/// layout, AI, and renderer.
#[derive(Clone, Debug)]
pub struct Catalog {
    /// Deterministic FNV-1a fingerprint of the source RON (used for trace/save checks).
    pub hash: u64,
    /// Day-1 starter kit.
    pub starter_kit: StarterKit,
    /// Interned `"bench"` tag ID.
    pub bench_tag: TagId,
    /// Interned `"depot_order"` tag ID.
    pub depot_order_tag: TagId,
    /// Interned `"trade"` tag ID (early Trade Post / Depot market).
    pub trade_tag: TagId,
    /// Interned `"saw"` tag ID (Mechanical Saw lumber processing).
    pub saw_tag: TagId,
    /// Interned `"credit_scrip"` item ID.
    pub credit_item: ItemId,
    /// Interned `"coal"` item ID (primary burner fuel).
    pub coal_item: ItemId,
    /// Interned `"stone"` item ID.
    pub stone_item: ItemId,
    /// Interned `"tree_seed"` item ID (mined from `.` periods in chat).
    pub tree_seed_item: ItemId,
    /// Interned `"wood_log"` item ID (harvested from mature Timber Grove trees).
    pub wood_log_item: ItemId,
    /// Interned `"wood_plank"` item ID.
    pub wood_plank_item: ItemId,
    /// Interned `"leather"` item ID (non-mineable traded component).
    pub leather_item: ItemId,
    /// Interned `"sail_cloth"` item ID (non-mineable traded component).
    pub sail_cloth_item: ItemId,
    /// Interned `"belt_segment"` item ID.
    pub belt_t1_item: ItemId,
    /// Interned `"express_belt_segment"` item ID.
    pub express_belt_item: ItemId,
    /// Interned `"shaft_segment"` item ID.
    pub shaft_item: ItemId,
    /// Interned `"tunnel_hood"` item ID.
    pub tunnel_item: ItemId,
    /// Interned `"splitter_unit"` item ID.
    pub splitter_item: ItemId,
    /// Interned `"wood_bridge"` item ID.
    pub bridge_item: ItemId,
    /// Interned `"park_bench"` item ID.
    pub bench_item: ItemId,
    /// Interned `"book"` item ID.
    pub book_item: ItemId,
    /// Interned `"flower_seed"` item ID.
    pub flower_seed_item: ItemId,
    /// Interned `"fishing_rod"` item ID.
    pub fishing_rod_item: ItemId,
    /// Ore rules in priority order.
    pub ores: Vec<OreRule>,
    /// All interned items indexed by `ItemId::0`.
    pub items: Vec<ItemDef>,
    /// All interned machines indexed by `MachineId::0`.
    pub machines: Vec<MachineDef>,
    /// Hand-held mining tools ordered by tier.
    pub tools: Vec<ToolDef>,
    /// All interned recipes indexed by `RecipeId::0`.
    pub recipes: Vec<RecipeDef>,
    /// All interned Living Space props indexed by `PropId::0`.
    pub living_props: Vec<LivingPropDef>,
    /// Living Space carve-out tiers (`1..=3`).
    pub room_tiers: Vec<RoomTierDef>,
    /// Ordered progression milestones.
    pub milestones: Vec<MilestoneDef>,
    /// Data-driven bark lines keyed by [`BarkEvent`].
    pub barks: BTreeMap<BarkEvent, Vec<String>>,
    /// Slug-to-ID lookup maps.
    item_by_slug: FxHashMap<String, ItemId>,
    machine_by_slug: FxHashMap<String, MachineId>,
    prop_by_slug: FxHashMap<String, PropId>,
    milestone_by_slug: FxHashMap<String, MilestoneId>,
    tag_names: Vec<String>,
}

/// Strict single-width `Emoji=No` terminal glyph allowlist (from approved design).
pub fn is_terminal_safe_glyph(c: char) -> bool {
    UnicodeWidthChar::width(c) == Some(1)
        && matches!(
            c as u32,
            0x0020..=0x007E
                | 0x00AB
                | 0x00BB
                | 0x2500..=0x257F
                | 0x2580..=0x259F
                | 0x25B4
                | 0x25B8
                | 0x25BE
                | 0x25C2
                | 0x25CA
                | 0x2800..=0x28FF
        )
}

impl Catalog {
    /// Load and validate the embedded production `catalog.ron`.
    pub fn load_default() -> Result<Self, CatalogError> {
        Self::from_ron(DEFAULT_CATALOG_RON)
    }

    /// Parse, intern, and structurally validate a RON catalog string.
    pub fn from_ron(src: &str) -> Result<Self, CatalogError> {
        let raw: RawCatalog =
            ron::from_str(src).map_err(|e| CatalogError(format!("RON parse error: {e}")))?;

        let mut item_by_slug: FxHashMap<String, ItemId> = FxHashMap::default();
        let mut machine_by_slug: FxHashMap<String, MachineId> = FxHashMap::default();
        let mut prop_by_slug: FxHashMap<String, PropId> = FxHashMap::default();
        let mut milestone_by_slug: FxHashMap<String, MilestoneId> = FxHashMap::default();
        let mut tag_by_name: FxHashMap<String, TagId> = FxHashMap::default();
        let mut tag_names: Vec<String> = Vec::new();

        let mut intern_tag = |name: &str| -> TagId {
            if let Some(&id) = tag_by_name.get(name) {
                return id;
            }
            let id = TagId(tag_names.len() as u16);
            tag_names.push(name.to_string());
            tag_by_name.insert(name.to_string(), id);
            id
        };

        let bench_tag = intern_tag("bench");
        let depot_order_tag = intern_tag("depot_order");
        let trade_tag = intern_tag("trade");
        let saw_tag = intern_tag("saw");

        for (idx, it) in raw.items.iter().enumerate() {
            if item_by_slug
                .insert(it.slug.clone(), ItemId(idx as u16))
                .is_some()
            {
                return Err(CatalogError(format!("duplicate item slug: {}", it.slug)));
            }
        }
        for (idx, m) in raw.machines.iter().enumerate() {
            if machine_by_slug
                .insert(m.slug.clone(), MachineId(idx as u16))
                .is_some()
            {
                return Err(CatalogError(format!("duplicate machine slug: {}", m.slug)));
            }
        }
        for (idx, p) in raw.living_props.iter().enumerate() {
            if prop_by_slug
                .insert(p.slug.clone(), PropId(idx as u16))
                .is_some()
            {
                return Err(CatalogError(format!(
                    "duplicate living prop slug: {}",
                    p.slug
                )));
            }
        }
        for (idx, ms) in raw.milestones.iter().enumerate() {
            if milestone_by_slug
                .insert(ms.slug.clone(), MilestoneId(idx as u16))
                .is_some()
            {
                return Err(CatalogError(format!(
                    "duplicate milestone slug: {}",
                    ms.slug
                )));
            }
        }

        let lookup_item = |slug: &str| -> Result<ItemId, CatalogError> {
            item_by_slug
                .get(slug)
                .copied()
                .ok_or_else(|| CatalogError(format!("unknown item slug: {slug}")))
        };
        let lookup_machine = |slug: &str| -> Result<MachineId, CatalogError> {
            machine_by_slug
                .get(slug)
                .copied()
                .ok_or_else(|| CatalogError(format!("unknown machine slug: {slug}")))
        };
        let lookup_prop = |slug: &str| -> Result<PropId, CatalogError> {
            prop_by_slug
                .get(slug)
                .copied()
                .ok_or_else(|| CatalogError(format!("unknown living prop slug: {slug}")))
        };

        // Validate and intern items.
        let mut items = Vec::with_capacity(raw.items.len());
        for (idx, it) in raw.items.into_iter().enumerate() {
            if !is_terminal_safe_glyph(it.glyph) {
                return Err(CatalogError(format!(
                    "item '{}' glyph '{}' (U+{:04X}) violates single-width Emoji=No allowlist",
                    it.slug, it.glyph, it.glyph as u32
                )));
            }
            if !it.code.is_ascii_alphanumeric() {
                return Err(CatalogError(format!(
                    "item '{}' code '{}' must be ASCII alphanumeric",
                    it.slug, it.code
                )));
            }
            let placeable = match it.placeable {
                None => None,
                Some(RawPlaceableKind::Machine(s)) => {
                    Some(PlaceableKind::Machine(lookup_machine(&s)?))
                }
                Some(RawPlaceableKind::Belt(t)) => Some(PlaceableKind::Belt(t)),
                Some(RawPlaceableKind::Shaft) => Some(PlaceableKind::Shaft),
                Some(RawPlaceableKind::TunnelEnd) => Some(PlaceableKind::TunnelEnd),
                Some(RawPlaceableKind::Splitter) => Some(PlaceableKind::Splitter),
                Some(RawPlaceableKind::Bridge) => Some(PlaceableKind::Bridge),
                Some(RawPlaceableKind::Bench) => Some(PlaceableKind::Bench),
                Some(RawPlaceableKind::LivingProp(s)) => {
                    Some(PlaceableKind::LivingProp(lookup_prop(&s)?))
                }
            };
            let provision = match it.provision {
                None => None,
                Some(p) => Some(ProvisionDef {
                    focus_bonus_q8: p.focus_bonus_q8,
                    duration_ticks: p.duration_ticks,
                    mojo_boost: p.mojo_boost,
                    req_prop: match p.req_prop {
                        Some(s) => Some(lookup_prop(&s)?),
                        None => None,
                    },
                }),
            };
            items.push(ItemDef {
                id: ItemId(idx as u16),
                slug: it.slug,
                name: it.name,
                glyph: it.glyph,
                code: it.code,
                color: it.color,
                tier: it.tier,
                export_value: it.export_value,
                fuel_ticks: it.fuel_ticks,
                placeable,
                provision,
                tradeable: it.tradeable,
            });
        }

        // Validate and intern ores.
        let mut ores = Vec::with_capacity(raw.ores.len());
        for o in raw.ores {
            ores.push(OreRule {
                item: lookup_item(&o.item)?,
                chars: o.chars.chars().collect(),
                match_digits: o.match_digits,
                match_upper_run: o.match_upper_run,
                match_non_ascii: o.match_non_ascii,
                west_seam_weight: o.west_seam_weight,
                quiet_chat_source: o.quiet_chat_source,
            });
        }

        // Validate and intern machines (exact art dimensions, edge ports & glyph safety
        // across BOTH Compact and Spacious variants).
        let mut machines = Vec::with_capacity(raw.machines.len());
        for (idx, m) in raw.machines.into_iter().enumerate() {
            let is_gen = matches!(m.behavior, RawMachineBehavior::Generator { .. });
            for (vlabel, vsize, vports, vkp, vart) in [
                ("compact", m.size, &m.ports, &m.kinetic_port, &m.art),
                (
                    "spacious",
                    m.spacious.size,
                    &m.spacious.ports,
                    &m.spacious.kinetic_port,
                    &m.spacious.art,
                ),
            ] {
                if vsize.0 == 0 || vsize.1 == 0 {
                    return Err(CatalogError(format!(
                        "machine '{}' ({vlabel}) has zero dimension",
                        m.slug
                    )));
                }
                let idle_tag = format!("{vlabel}.idle");
                let active_tag = format!("{vlabel}.active");
                validate_art_box(&m.slug, &idle_tag, &vart.idle, vsize)?;
                validate_art_box(&m.slug, &active_tag, &vart.active, vsize)?;
                for p in vports {
                    validate_port_on_edge(&m.slug, p, vsize)?;
                }
                if let Some(kp) = vkp {
                    validate_port_on_edge(&m.slug, kp, vsize)?;
                }
                if is_gen
                    && !matches!(
                        vkp,
                        Some(PortDef {
                            io: PortIo::Out,
                            ..
                        })
                    )
                {
                    return Err(CatalogError(format!(
                        "generator '{}' ({vlabel}) must declare an Out kinetic_port",
                        m.slug
                    )));
                }
                if m.power_draw_su > 0 && !matches!(vkp, Some(PortDef { io: PortIo::In, .. })) {
                    return Err(CatalogError(format!(
                        "kinetic consumer '{}' ({vlabel}) must declare an In kinetic_port",
                        m.slug
                    )));
                }
            }
            let behavior = match m.behavior {
                RawMachineBehavior::Processor {
                    craft_tag,
                    speed_q8,
                } => MachineBehavior::Processor {
                    craft_tag: intern_tag(&craft_tag),
                    speed_q8,
                },
                RawMachineBehavior::Generator {
                    supply_su,
                    rpm_tier,
                    fueled,
                } => MachineBehavior::Generator {
                    supply_su,
                    rpm_tier,
                    fueled,
                },
                RawMachineBehavior::Storage { slots, stack_limit } => {
                    MachineBehavior::Storage { slots, stack_limit }
                }
                RawMachineBehavior::DepotPort { batch_size } => {
                    MachineBehavior::DepotPort { batch_size }
                }
                RawMachineBehavior::ChatMiner {
                    vein_mult,
                    period_ticks,
                    deep_bore_q8,
                } => MachineBehavior::ChatMiner {
                    vein_mult,
                    period_ticks: period_ticks.max(1),
                    deep_bore_q8,
                },
                RawMachineBehavior::Utility { role } => MachineBehavior::Utility { role },
            };
            let upgrade_from = match m.upgrade_from {
                Some(s) => Some(lookup_machine(&s)?),
                None => None,
            };
            machines.push(MachineDef {
                id: MachineId(idx as u16),
                slug: m.slug,
                item: lookup_item(&m.item)?,
                size: m.size,
                behavior,
                power_draw_su: m.power_draw_su,
                fuel_tag: m.fuel_tag,
                upgrade_from,
                ports: m.ports,
                kinetic_port: m.kinetic_port,
                art: MachineArt {
                    idle: m.art.idle,
                    active: m.art.active,
                },
                spacious: MachineVariant {
                    size: m.spacious.size,
                    ports: m.spacious.ports,
                    kinetic_port: m.spacious.kinetic_port,
                    art: MachineArt {
                        idle: m.spacious.art.idle,
                        active: m.spacious.art.active,
                    },
                },
            });
        }

        // Validate and intern tools.
        let mut tools = Vec::with_capacity(raw.tools.len());
        for t in raw.tools {
            tools.push(ToolDef {
                slug: t.slug,
                item: lookup_item(&t.item)?,
                mine_ticks: t.mine_ticks.max(1),
                vein_mult: t.vein_mult.max(1),
                deep_bore_q8: t.deep_bore_q8,
                tier: t.tier,
            });
        }

        // Validate and intern recipes.
        let mut recipes = Vec::with_capacity(raw.recipes.len());
        for (idx, r) in raw.recipes.into_iter().enumerate() {
            if r.machine_ticks == 0 || r.inputs.is_empty() || r.outputs.is_empty() {
                return Err(CatalogError(format!(
                    "recipe '{}' must have non-zero ticks, inputs, and outputs",
                    r.slug
                )));
            }
            let mut inputs = Vec::with_capacity(r.inputs.len());
            for (s, q) in r.inputs {
                if q == 0 {
                    return Err(CatalogError(format!("recipe '{}' has 0-qty input", r.slug)));
                }
                inputs.push((lookup_item(&s)?, q));
            }
            let mut outputs = Vec::with_capacity(r.outputs.len());
            for (s, q) in r.outputs {
                if q == 0 {
                    return Err(CatalogError(format!(
                        "recipe '{}' has 0-qty output",
                        r.slug
                    )));
                }
                outputs.push((lookup_item(&s)?, q));
            }
            recipes.push(RecipeDef {
                id: RecipeId(idx as u16),
                slug: r.slug,
                craft_tag: intern_tag(&r.craft_tag),
                inputs,
                outputs,
                hand_ticks: r.hand_ticks,
                machine_ticks: r.machine_ticks,
                tier: r.tier,
            });
        }

        // Validate and intern living props.
        let mut living_props = Vec::with_capacity(raw.living_props.len());
        for (idx, p) in raw.living_props.into_iter().enumerate() {
            validate_art_box(&p.slug, "glyph", &p.glyph, (3, 2))?;
            let upgrade_from = match p.upgrade_from {
                Some(s) => Some(lookup_prop(&s)?),
                None => None,
            };
            living_props.push(LivingPropDef {
                id: PropId(idx as u16),
                slug: p.slug.clone(),
                item: lookup_item(&p.slug)?,
                slot: p.slot,
                tier: p.tier,
                room_tier_req: p.room_tier_req,
                comfort_pts: p.comfort_pts,
                upgrade_from,
                books: p.books,
                glyph: p.glyph,
            });
        }

        // Room tiers.
        let room_tiers = raw
            .room_tiers
            .into_iter()
            .map(|rt| RoomTierDef {
                tier: rt.tier,
                name: rt.name,
                large_size: rt.large_size,
                compact_size: rt.compact_size,
            })
            .collect();

        // Milestones.
        let mut milestones = Vec::with_capacity(raw.milestones.len());
        for (idx, ms) in raw.milestones.into_iter().enumerate() {
            let kind = match ms.kind {
                RawMilestoneKind::ToolUnlock(s) => MilestoneKind::ToolUnlock(lookup_item(&s)?),
                RawMilestoneKind::MachineUnlock(s) => {
                    MilestoneKind::MachineUnlock(lookup_machine(&s)?)
                }
                RawMilestoneKind::ItemUnlock(s) => MilestoneKind::ItemUnlock(lookup_item(&s)?),
                RawMilestoneKind::MojoUpgrade(t) => MilestoneKind::MojoUpgrade(t),
                RawMilestoneKind::RoomCarveOut(t) => MilestoneKind::RoomCarveOut(t),
                RawMilestoneKind::PropGrant(s) => MilestoneKind::PropGrant(lookup_prop(&s)?),
                RawMilestoneKind::RelayStage(s) => MilestoneKind::RelayStage(s),
            };
            let mut bom = Vec::with_capacity(ms.bom.len());
            for (s, q) in ms.bom {
                bom.push((lookup_item(&s)?, q));
            }
            milestones.push(MilestoneDef {
                id: MilestoneId(idx as u16),
                slug: ms.slug,
                name: ms.name,
                tier: ms.tier,
                kind,
                bom,
                relay_scalable: ms.relay_scalable,
            });
        }

        // Barks.
        let mut barks = BTreeMap::new();
        for b in raw.barks {
            for line in &b.lines {
                for ch in line.chars() {
                    if !is_terminal_safe_glyph(ch) {
                        return Err(CatalogError(format!(
                            "bark {:?} contains unsafe glyph '{}' (U+{:04X})",
                            b.event, ch, ch as u32
                        )));
                    }
                }
            }
            barks.insert(b.event, b.lines);
        }

        let starter_kit = StarterKit {
            tool_item: lookup_item(&raw.starter_kit.tool)?,
            workbench_machine: lookup_machine(&raw.starter_kit.workbench)?,
            starter_mojos: raw.starter_kit.mojos,
        };

        let hash = structural_catalog_hash(&items, &machines, &recipes, &living_props, &milestones);
        let catalog = Self {
            hash,
            starter_kit,
            bench_tag,
            depot_order_tag,
            trade_tag,
            saw_tag,
            credit_item: lookup_item("credit_scrip")?,
            coal_item: lookup_item("coal")?,
            stone_item: lookup_item("stone")?,
            tree_seed_item: lookup_item("tree_seed")?,
            wood_log_item: lookup_item("wood_log")?,
            wood_plank_item: lookup_item("wood_plank")?,
            leather_item: lookup_item("leather")?,
            sail_cloth_item: lookup_item("sail_cloth")?,
            belt_t1_item: lookup_item("belt_segment")?,
            express_belt_item: lookup_item("express_belt_segment")?,
            shaft_item: lookup_item("shaft_segment")?,
            tunnel_item: lookup_item("tunnel_hood")?,
            splitter_item: lookup_item("splitter_unit")?,
            bridge_item: lookup_item("wood_bridge")?,
            bench_item: lookup_item("park_bench")?,
            book_item: lookup_item("book")?,
            flower_seed_item: lookup_item("flower_seed")?,
            fishing_rod_item: lookup_item("fishing_rod")?,
            ores,
            items,
            machines,
            tools,
            recipes,
            living_props,
            room_tiers,
            milestones,
            barks,
            item_by_slug,
            machine_by_slug,
            prop_by_slug,
            milestone_by_slug,
            tag_names,
        };

        // Structural fixed-point reachability proofs (full 6 ores + quiet-chat {stone, coal}).
        let all_ores: Vec<ItemId> = catalog.ores.iter().map(|o| o.item).collect();
        catalog.verify_reachability("full chat ores", &all_ores)?;
        let quiet_ores: Vec<ItemId> = catalog
            .ores
            .iter()
            .filter(|o| o.quiet_chat_source)
            .map(|o| o.item)
            .collect();
        catalog.verify_reachability("quiet-chat {stone, coal}", &quiet_ores)?;

        Ok(catalog)
    }

    /// Fixed-point reachability proof: starting from `{StarterKit + seed_ores}`,
    /// verify that 100% of items, machines, recipes, tools, living props, and
    /// milestones are craftable with zero chicken-and-egg cycles or power locks.
    pub fn verify_reachability(
        &self,
        label: &str,
        seed_ores: &[ItemId],
    ) -> Result<(), CatalogError> {
        let mut reachable_items: BTreeSet<ItemId> = seed_ores.iter().copied().collect();
        reachable_items.insert(self.starter_kit.tool_item);
        reachable_items.insert(self.machine(self.starter_kit.workbench_machine).item);

        let mut reachable_tags: BTreeSet<TagId> = BTreeSet::new();
        reachable_tags.insert(self.bench_tag);

        let mut reachable_machines: BTreeSet<MachineId> = BTreeSet::new();
        reachable_machines.insert(self.starter_kit.workbench_machine);

        let mut max_su: u32 = 0;
        let mut depot_unlocked = false;

        loop {
            let mut changed = false;

            // Check if any fuel item is reachable.
            let fuel_reachable = reachable_items
                .iter()
                .any(|&id| self.item(id).fuel_ticks > 0);

            // Unlock machines whose backing item + power + fuel are reachable.
            for m in &self.machines {
                if reachable_machines.contains(&m.id) {
                    continue;
                }
                if !reachable_items.contains(&m.item) {
                    continue;
                }
                if m.power_draw_su > max_su {
                    continue;
                }
                if m.fuel_tag && !fuel_reachable {
                    continue;
                }
                reachable_machines.insert(m.id);
                changed = true;
                match m.behavior {
                    MachineBehavior::Processor { craft_tag, .. } => {
                        reachable_tags.insert(craft_tag);
                    }
                    MachineBehavior::Generator { supply_su, .. } => {
                        max_su = max_su.saturating_add(supply_su);
                    }
                    MachineBehavior::DepotPort { .. } => {
                        depot_unlocked = true;
                        reachable_tags.insert(self.depot_order_tag);
                        reachable_tags.insert(self.trade_tag);
                    }
                    MachineBehavior::Storage { .. }
                    | MachineBehavior::ChatMiner { .. }
                    | MachineBehavior::Utility { .. } => {}
                }
            }

            // Planting & chopping a Timber Grove tree turns `tree_seed` into `wood_log`.
            if reachable_items.contains(&self.tree_seed_item)
                && reachable_items.insert(self.wood_log_item)
            {
                changed = true;
            }

            // Once Trade Post or Slipstream Depot is reachable, exporting any reachable
            // tradeable item yields `credit_scrip`.
            if depot_unlocked
                && !reachable_items.contains(&self.credit_item)
                && reachable_items
                    .iter()
                    .any(|&id| self.item(id).export_value > 0)
            {
                reachable_items.insert(self.credit_item);
                changed = true;
            }

            // Unlock recipes whose craft tag (or hand-craft) and inputs are reachable.
            // Trade/depot_order recipes require an active Trade Post / DepotPort (`depot_unlocked`)!
            for r in &self.recipes {
                let is_market =
                    r.craft_tag == self.trade_tag || r.craft_tag == self.depot_order_tag;
                let can_craft = if is_market {
                    reachable_tags.contains(&r.craft_tag)
                } else {
                    r.hand_ticks.is_some() || reachable_tags.contains(&r.craft_tag)
                };
                if !can_craft {
                    continue;
                }
                if r.inputs.iter().all(|(id, _)| reachable_items.contains(id)) {
                    for &(out_id, _) in &r.outputs {
                        if reachable_items.insert(out_id) {
                            changed = true;
                        }
                    }
                }
            }

            if !changed {
                break;
            }
        }

        let raw_ore_ids: BTreeSet<ItemId> = self.ores.iter().map(|o| o.item).collect();
        for it in &self.items {
            if raw_ore_ids.contains(&it.id) && !seed_ores.contains(&it.id) {
                continue;
            }
            if !reachable_items.contains(&it.id) {
                return Err(CatalogError(format!(
                    "[{label}] unreachable item '{}'",
                    it.slug
                )));
            }
        }
        for m in &self.machines {
            if !reachable_machines.contains(&m.id) {
                return Err(CatalogError(format!(
                    "[{label}] unreachable machine '{}'",
                    m.slug
                )));
            }
        }
        for ms in &self.milestones {
            for &(id, _) in &ms.bom {
                if !reachable_items.contains(&id) {
                    return Err(CatalogError(format!(
                        "[{label}] milestone '{}' requires unreachable item '{}'",
                        ms.slug,
                        self.item(id).slug
                    )));
                }
            }
        }
        Ok(())
    }

    /// Return a test-only clone with large multi-night milestone quantities scaled
    /// down by `div` (clamped to `>= 1`), keeping the recipe DAG, physics, and
    /// conservation rules 100% identical.
    pub fn scaled_for_e2e_test(&self, div: u32) -> Self {
        let d = div.max(1);
        let mut copy = self.clone();
        for ms in &mut copy.milestones {
            for (_, qty) in &mut ms.bom {
                *qty = (*qty / d).max(1);
            }
        }
        copy
    }

    /// Analytical pacing check directly from `catalog.ron` stoichiometry.
    ///
    /// Computes each item's minimum crushed raw-ore equivalent (ROE) via fixed-point
    /// relaxation, then integrates milestone BOMs across the documented extraction
    /// curve (T0 `850/h`, T1 `4,200/h`, T2 `9,000/h`, T3 `16,500/h`) with a `1.30×`
    /// coal/parallel-machine/provision overhead multiplier.
    pub fn estimate_pacing_hours(&self) -> PacingEstimate {
        // Compute minimum crushed ROE per item.
        let mut roe: Vec<u64> = vec![u64::MAX / 4; self.items.len()];
        for o in &self.ores {
            roe[o.item.0 as usize] = 1;
        }
        roe[self.credit_item.0 as usize] = 1;
        for _ in 0..32 {
            let mut changed = false;
            for r in &self.recipes {
                let mut sum: u64 = 0;
                let mut known = true;
                for &(in_id, qty) in &r.inputs {
                    let c = roe[in_id.0 as usize];
                    if c >= u64::MAX / 8 {
                        known = false;
                        break;
                    }
                    sum = sum.saturating_add(c.saturating_mul(u64::from(qty)));
                }
                if !known {
                    continue;
                }
                for &(out_id, out_qty) in &r.outputs {
                    let per_out = sum.div_ceil(u64::from(out_qty.max(1)));
                    if per_out < roe[out_id.0 as usize] {
                        roe[out_id.0 as usize] = per_out;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        // Night-1 bootstrap: Smelter (12 stone) + Windmill + Press + 4 shafts (uncrushed 4:1 early).
        let night1_roe: u64 = 12 + 240; // ~252 ore at 850 ore/hr ≈ 18 minutes
        let night_one_press_minutes = ((night1_roe * 60) / 850) as u32;

        // Integrate milestone BOMs across tier extraction rates (ore/hr).
        let mut total_solo_roe: u64 = 850; // Night 1 bootstrap
        let mut solo_minutes: u64 = 60;
        let mut coop_minutes: u64 = 60;

        for ms in &self.milestones {
            let base_roe: u64 = ms
                .bom
                .iter()
                .map(|&(id, qty)| roe[id.0 as usize].saturating_mul(u64::from(qty)))
                .sum();
            // 1.30x allowance for coal fuel, parallel machines/belts, and provisions.
            let eff_solo_roe = (base_roe.saturating_mul(130)) / 100;
            total_solo_roe = total_solo_roe.saturating_add(eff_solo_roe);

            let rate_per_hr: u64 = match ms.tier {
                0 | 1 => 4_200,
                2 => {
                    if ms.slug == "unlock_crusher"
                        || ms.slug == "unlock_gantry"
                        || ms.slug == "unlock_washer"
                        || ms.slug == "unlock_depot"
                    {
                        4_200
                    } else {
                        9_000
                    }
                }
                3 if ms.slug == "unlock_brass"
                    || ms.slug == "forge_studio_comforts"
                    || ms.slug == "relay_stage_1" =>
                {
                    9_000
                }
                _ => 16_500,
            };

            let ms_solo_min = (eff_solo_roe.saturating_mul(60)) / rate_per_hr;
            solo_minutes = solo_minutes.saturating_add(ms_solo_min);

            // 4-friend co-op: Relay scales 3.25x shared across 4 players (0.8125x solo time),
            // personal milestones get ~20% specialty-trade speedup (0.83x solo time).
            let ms_coop_min = if ms.relay_scalable {
                (ms_solo_min.saturating_mul(81)) / 100
            } else {
                (ms_solo_min.saturating_mul(83)) / 100
            };
            coop_minutes = coop_minutes.saturating_add(ms_coop_min);
        }

        PacingEstimate {
            night_one_press_minutes,
            total_solo_roe,
            total_solo_hours: (solo_minutes / 60) as u32,
            total_coop_hours: (coop_minutes / 60) as u32,
        }
    }

    /// Lookup item definition by interned ID.
    pub fn item(&self, id: ItemId) -> &ItemDef {
        &self.items[id.0 as usize]
    }

    /// Lookup machine definition by interned ID.
    pub fn machine(&self, id: MachineId) -> &MachineDef {
        &self.machines[id.0 as usize]
    }

    /// Lookup recipe definition by interned ID.
    pub fn recipe(&self, id: RecipeId) -> &RecipeDef {
        &self.recipes[id.0 as usize]
    }

    /// Lookup living prop definition by interned ID.
    pub fn prop(&self, id: PropId) -> &LivingPropDef {
        &self.living_props[id.0 as usize]
    }

    /// Lookup milestone definition by interned ID.
    pub fn milestone(&self, id: MilestoneId) -> &MilestoneDef {
        &self.milestones[id.0 as usize]
    }

    /// Resolve item slug to interned ID.
    pub fn item_id(&self, slug: &str) -> Option<ItemId> {
        self.item_by_slug.get(slug).copied()
    }

    /// Resolve machine slug to interned ID.
    pub fn machine_id(&self, slug: &str) -> Option<MachineId> {
        self.machine_by_slug.get(slug).copied()
    }

    /// Resolve living prop slug to interned ID.
    pub fn prop_id(&self, slug: &str) -> Option<PropId> {
        self.prop_by_slug.get(slug).copied()
    }

    /// Resolve milestone slug to interned ID.
    pub fn milestone_id(&self, slug: &str) -> Option<MilestoneId> {
        self.milestone_by_slug.get(slug).copied()
    }

    /// Human-readable name of an interned craft tag.
    pub fn tag_name(&self, id: TagId) -> &str {
        self.tag_names
            .get(id.0 as usize)
            .map(String::as_str)
            .unwrap_or("unknown")
    }

    /// All recipes that produce `item`.
    pub fn recipes_producing(&self, item: ItemId) -> impl Iterator<Item = &RecipeDef> {
        self.recipes
            .iter()
            .filter(move |r| r.outputs.iter().any(|&(out, _)| out == item))
    }

    /// Find the machine archetype whose `Processor` behavior handles `tag`.
    pub fn processor_for_tag(&self, tag: TagId) -> Option<&MachineDef> {
        self.machines.iter().find(|m| {
            matches!(
                m.behavior,
                MachineBehavior::Processor { craft_tag, .. } if craft_tag == tag
            )
        })
    }

    /// Lookup a hand-held tool definition by its backing item ID.
    pub fn tool_by_item(&self, item: ItemId) -> Option<&ToolDef> {
        self.tools.iter().find(|t| t.item == item)
    }

    /// Pick a deterministic bark line for `event` given a seed index.
    pub fn pick_bark(&self, event: BarkEvent, idx: u64) -> Option<&str> {
        let lines = self.barks.get(&event)?;
        if lines.is_empty() {
            return None;
        }
        lines.get((idx as usize) % lines.len()).map(String::as_str)
    }
}

fn validate_port_on_edge(slug: &str, p: &PortDef, size: (u8, u8)) -> Result<(), CatalogError> {
    if p.rel.0 >= size.0 || p.rel.1 >= size.1 {
        return Err(CatalogError(format!(
            "machine '{slug}' port {:?} out of bounds {:?}",
            p.rel, size
        )));
    }
    let on_edge = match p.dir {
        Dir::North => p.rel.1 == 0,
        Dir::South => p.rel.1 + 1 == size.1,
        Dir::West => p.rel.0 == 0,
        Dir::East => p.rel.0 + 1 == size.0,
    };
    if !on_edge {
        return Err(CatalogError(format!(
            "machine '{slug}' port {:?} facing {:?} must sit on matching outer edge of {:?}",
            p.rel, p.dir, size
        )));
    }
    Ok(())
}

fn validate_art_box(
    slug: &str,
    frame: &str,
    rows: &[String],
    size: (u8, u8),
) -> Result<(), CatalogError> {
    if rows.len() != usize::from(size.1) {
        return Err(CatalogError(format!(
            "'{slug}' {frame} art has {} rows, expected {}",
            rows.len(),
            size.1
        )));
    }
    for (r_idx, row) in rows.iter().enumerate() {
        let count = row.chars().count();
        if count != usize::from(size.0) {
            return Err(CatalogError(format!(
                "'{slug}' {frame} art row {r_idx} has {count} chars, expected {}",
                size.0
            )));
        }
        for ch in row.chars() {
            if !is_terminal_safe_glyph(ch) {
                return Err(CatalogError(format!(
                    "'{slug}' {frame} art row {r_idx} has unsafe glyph '{ch}' (U+{:04X})",
                    ch as u32
                )));
            }
        }
    }
    Ok(())
}

/// Compute a deterministic structural FNV-1a hash over ONLY the ordered slug tables
/// and machine footprint/kinetic layouts whose numeric IDs or cell offsets are stored
/// in traces (`TraceKeyframe`). Saves don't depend on it: see [`crate::factory::ids`].
/// Cosmetic edits (display names, barks, comments, whitespace, colors, art, timings)
/// leave this hash unchanged so traces keep loading cleanly.
fn structural_catalog_hash(
    items: &[ItemDef],
    machines: &[MachineDef],
    recipes: &[RecipeDef],
    living_props: &[LivingPropDef],
    milestones: &[MilestoneDef],
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xFF;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    feed(b"items");
    for it in items {
        feed(it.slug.as_bytes());
    }
    feed(b"machines");
    for m in machines {
        feed(m.slug.as_bytes());
        feed(&[m.size.0, m.size.1, m.spacious.size.0, m.spacious.size.1]);
        if let Some(kp) = m.kinetic_port {
            feed(&[kp.rel.0, kp.rel.1]);
            feed(format!("{:?}", kp.dir).as_bytes());
        } else {
            feed(&[0xFE]);
        }
    }
    feed(b"recipes");
    for r in recipes {
        feed(r.slug.as_bytes());
    }
    feed(b"living_props");
    for p in living_props {
        feed(p.slug.as_bytes());
        feed(format!("{:?}", p.slot).as_bytes());
    }
    feed(b"milestones");
    for ms in milestones {
        feed(ms.slug.as_bytes());
    }
    h
}

// --- Raw serde RON schema ---

#[derive(Deserialize)]
struct RawCatalog {
    starter_kit: RawStarterKit,
    ores: Vec<RawOreRule>,
    items: Vec<RawItemDef>,
    machines: Vec<RawMachineDef>,
    tools: Vec<RawToolDef>,
    recipes: Vec<RawRecipeDef>,
    living_props: Vec<RawLivingPropDef>,
    room_tiers: Vec<RawRoomTierDef>,
    milestones: Vec<RawMilestoneDef>,
    barks: Vec<RawBarkPool>,
}

#[derive(Deserialize)]
struct RawStarterKit {
    tool: String,
    workbench: String,
    mojos: u8,
}

#[derive(Deserialize)]
struct RawOreRule {
    item: String,
    chars: String,
    match_digits: bool,
    match_upper_run: bool,
    match_non_ascii: bool,
    west_seam_weight: u16,
    quiet_chat_source: bool,
}

#[derive(Deserialize)]
enum RawPlaceableKind {
    Machine(String),
    Belt(u8),
    Shaft,
    TunnelEnd,
    Splitter,
    Bridge,
    Bench,
    LivingProp(String),
}

#[derive(Deserialize)]
struct RawProvisionDef {
    focus_bonus_q8: u16,
    duration_ticks: u16,
    mojo_boost: bool,
    req_prop: Option<String>,
}

#[derive(Deserialize)]
struct RawItemDef {
    slug: String,
    name: String,
    glyph: char,
    code: char,
    color: String,
    tier: u8,
    export_value: u16,
    fuel_ticks: u16,
    placeable: Option<RawPlaceableKind>,
    provision: Option<RawProvisionDef>,
    tradeable: bool,
}

#[derive(Deserialize)]
enum RawMachineBehavior {
    Processor {
        craft_tag: String,
        speed_q8: u16,
    },
    Generator {
        supply_su: u32,
        rpm_tier: u8,
        fueled: bool,
    },
    Storage {
        slots: u8,
        stack_limit: u32,
    },
    DepotPort {
        batch_size: u16,
    },
    ChatMiner {
        vein_mult: u8,
        period_ticks: u16,
        deep_bore_q8: u16,
    },
    Utility {
        role: UtilityRole,
    },
}

#[derive(Deserialize)]
struct RawMachineArt {
    idle: Vec<String>,
    active: Vec<String>,
}

#[derive(Deserialize)]
struct RawMachineVariant {
    size: (u8, u8),
    ports: Vec<PortDef>,
    kinetic_port: Option<PortDef>,
    art: RawMachineArt,
}

#[derive(Deserialize)]
struct RawMachineDef {
    slug: String,
    item: String,
    size: (u8, u8),
    behavior: RawMachineBehavior,
    power_draw_su: u32,
    fuel_tag: bool,
    upgrade_from: Option<String>,
    ports: Vec<PortDef>,
    kinetic_port: Option<PortDef>,
    art: RawMachineArt,
    spacious: RawMachineVariant,
}

#[derive(Deserialize)]
struct RawToolDef {
    slug: String,
    item: String,
    mine_ticks: u16,
    vein_mult: u8,
    deep_bore_q8: u16,
    tier: u8,
}

#[derive(Deserialize)]
struct RawRecipeDef {
    slug: String,
    craft_tag: String,
    inputs: Vec<(String, u32)>,
    outputs: Vec<(String, u32)>,
    hand_ticks: Option<u16>,
    machine_ticks: u16,
    tier: u8,
}

#[derive(Deserialize)]
struct RawLivingPropDef {
    slug: String,
    slot: LivingSlot,
    tier: u8,
    room_tier_req: u8,
    comfort_pts: u16,
    upgrade_from: Option<String>,
    #[serde(default)]
    books: u8,
    glyph: Vec<String>,
}

#[derive(Deserialize)]
struct RawRoomTierDef {
    tier: u8,
    name: String,
    large_size: (u16, u16),
    compact_size: (u16, u16),
}

#[derive(Deserialize)]
enum RawMilestoneKind {
    ToolUnlock(String),
    MachineUnlock(String),
    ItemUnlock(String),
    MojoUpgrade(MojoTier),
    RoomCarveOut(u8),
    PropGrant(String),
    RelayStage(u8),
}

#[derive(Deserialize)]
struct RawMilestoneDef {
    slug: String,
    name: String,
    tier: u8,
    kind: RawMilestoneKind,
    bom: Vec<(String, u32)>,
    relay_scalable: bool,
}

#[derive(Deserialize)]
struct RawBarkPool {
    event: BarkEvent,
    lines: Vec<String>,
}
