//! Pure deterministic 2-plane factory world state, backpressure belt/tunnel
//! transport, union-find kinetic networks, `ProjectEscrow`, and strict `u64`
//! per-tick mass conservation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::factory::catalog::{
    BarkEvent, Catalog, Dir, GridScale, ItemId, LivingSlot, MachineBehavior, MachineId,
    MilestoneId, MojoTier, PlaceableKind, PortIo, PropId, RecipeId,
};
pub use crate::factory::terrain::GroundTile;
use crate::factory::terrain::{self, FeatureBounds};

/// 2D grid coordinate (`u16` cell space).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Pos {
    /// Column index (`0..width`).
    pub x: u16,
    /// Row index (`0..height`).
    pub y: u16,
}

impl Pos {
    /// Construct a new grid position.
    pub const fn new(x: u16, y: u16) -> Self {
        Self { x, y }
    }

    /// Manhattan distance between two grid positions.
    pub const fn manhattan(self, other: Self) -> u16 {
        self.x.abs_diff(other.x) + self.y.abs_diff(other.y)
    }

    /// Step one tile in `dir`, returning `None` if out of bounds `(w, h)`.
    pub fn step(self, dir: Dir, w: u16, h: u16) -> Option<Self> {
        let (dx, dy) = dir.delta();
        let nx = i32::from(self.x) + i32::from(dx);
        let ny = i32::from(self.y) + i32::from(dy);
        if nx < 0 || ny < 0 || nx >= i32::from(w) || ny >= i32::from(h) {
            return None;
        }
        Some(Self {
            x: nx as u16,
            y: ny as u16,
        })
    }
}

/// Axis-aligned grid rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    /// Left column.
    pub x: u16,
    /// Top row.
    pub y: u16,
    /// Width in cells.
    pub w: u16,
    /// Height in cells.
    pub h: u16,
}

impl Rect {
    /// Construct a rectangle.
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    /// Whether `pos` lies inside this rectangle.
    pub const fn contains(self, pos: Pos) -> bool {
        pos.x >= self.x
            && pos.x < self.x.saturating_add(self.w)
            && pos.y >= self.y
            && pos.y < self.y.saturating_add(self.h)
    }

    /// Rightmost exclusive column.
    pub const fn right(self) -> u16 {
        self.x.saturating_add(self.w)
    }

    /// Bottom exclusive row.
    pub const fn bottom(self) -> u16 {
        self.y.saturating_add(self.h)
    }
}

/// Tunnel hood endpoint role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TunnelRole {
    /// Submerges surface items underground along `dir`.
    Entry,
    /// Resurfaces items back onto surface belts along `dir`.
    Exit,
}

/// Maximum items held in one [`SurfaceTile::FloorPile`].
pub const FLOOR_PILE_CAP: u32 = 32;

/// Maximum simultaneous [`SurfaceTile::FloorPile`] tiles on the workshop floor.
pub const MAX_FLOOR_PILES: usize = 8;

/// Growth ticks per Timber Grove tree stage (`0 -> 1 -> 2` = `120` ticks = `30s`).
pub const TREE_STAGE_TICKS: u16 = 60;

/// Growth ticks per flower stage (`0` sprout -> `1` bud -> `2` bloom = `240` ticks = `1 min`).
pub const FLOWER_STAGE_TICKS: u16 = 120;

/// How often mature flowers roll to slowly spread or outcompete neighbours (`60` ticks = `15s`).
pub const FLOWER_ECOLOGY_INTERVAL: u64 = 60;

/// How many cells wide a bench is.
pub const BENCH_WIDTH: u16 = 4;

/// Cultivated flower varieties growing in (and occasionally escaping) Isako's flowerbed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FlowerSpecies {
    /// Rose-pink cosmos: lively spreader that loves to spill over the bed edge.
    Cosmos,
    /// Warm amber marigold: hardy, steady garden bloom.
    Marigold,
    /// Delicate periwinkle bellflower: slow grower, easily crowded out if unmaintained.
    Bellflower,
    /// Ivory-white daisy: vigorous spreader that slowly outcompetes neighbours if untended.
    Daisy,
}

impl FlowerSpecies {
    /// Every flower variety in canonical order.
    pub const ALL: [Self; 4] = [Self::Cosmos, Self::Marigold, Self::Bellflower, Self::Daisy];

    /// Display name for inspection cards and logs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cosmos => "Cosmos",
            Self::Marigold => "Marigold",
            Self::Bellflower => "Bellflower",
            Self::Daisy => "Daisy",
        }
    }

    /// Competitive vigor (`1` = delicate, `3` = vigorous spreader).
    pub const fn vigor(self) -> u8 {
        match self {
            Self::Bellflower => 1,
            Self::Marigold | Self::Cosmos => 2,
            Self::Daisy => 3,
        }
    }

    /// Expected number of [`FLOWER_ECOLOGY_INTERVAL`] checks between spread attempts
    /// for one mature bloom (lower = spreads faster; tuned for slow watch-party drift).
    pub const fn spread_period(self) -> u64 {
        match self {
            Self::Daisy => 54,
            Self::Cosmos => 72,
            Self::Marigold => 84,
            Self::Bellflower => 144,
        }
    }

    /// Dense array index (`0..4`).
    pub const fn index(self) -> usize {
        match self {
            Self::Cosmos => 0,
            Self::Marigold => 1,
            Self::Bellflower => 2,
            Self::Daisy => 3,
        }
    }
}

/// Next maintenance step needed to bring the riverside flowerbed into order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowerbedAction {
    /// Pull a stray flower that escaped outside the tilled flowerbed.
    Weed(Pos),
    /// Sow a seed of `FlowerSpecies` into bare tilled flowerbed soil.
    Plant(Pos, FlowerSpecies),
    /// Thin out an overcrowded dominant species inside the bed to make room for variety.
    Thin(Pos),
}

/// Summary of the riverside flowerbed's current state (for beauty scoring & inspection).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlowerbedSummary {
    /// Total tilled `GroundTile::Flowerbed` cells.
    pub bed_tiles: u16,
    /// Tilled bed cells currently occupied by a flower.
    pub planted: u16,
    /// Tilled bed cells currently in full bloom (`stage == 2`).
    pub blooming: u16,
    /// Distinct [`FlowerSpecies`] present inside the bed (`0..=4`).
    pub species_count: u8,
    /// Per-species counts inside the bed (indexed by [`FlowerSpecies::index`]).
    pub by_species: [u16; 4],
    /// Escaped stray flowers growing outside the tilled bed.
    pub strays: u16,
    /// True when one species crowds out more than 55% of a `>= 4`-tile bed.
    pub overcrowded: bool,
    /// Overall environmental beauty score (`0..=100`).
    pub beauty: u32,
}

/// Surface layer tile (machines, belts, splitters, tunnels, floor piles, trees).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurfaceTile {
    /// Open walkable floor.
    #[default]
    Empty,
    /// One cell of a multi-tile placed machine (`machine_id` key into `World::machines`).
    MachinePart {
        /// Key into `World::machines`.
        machine_uid: u32,
        /// Relative X inside machine footprint.
        rel_x: u8,
        /// Relative Y inside machine footprint.
        rel_y: u8,
    },
    /// Directional conveyor belt segment (`1:1` backed by `belt_item`).
    Belt {
        /// Flow direction.
        dir: Dir,
        /// Belt tier (`1` Andesite, `3` Express).
        tier: u8,
        /// Backing item ID for exact 1:1 conservation.
        backing_item: ItemId,
        /// Optional carried item + ticks remaining before advancing.
        item: Option<(ItemId, u8)>,
    },
    /// 1×1 splitter / optional item filter (`1:1` backed by `splitter_unit`).
    Splitter {
        /// Primary flow direction.
        dir: Dir,
        /// Optional item routed to right-hand side port.
        filter: Option<ItemId>,
        /// Round-robin toggle when `filter == None`.
        toggle: bool,
        /// Backing item ID.
        backing_item: ItemId,
        /// Carried item.
        item: Option<(ItemId, u8)>,
    },
    /// Underground tunnel hood (`1:1` backed by `tunnel_hood`).
    Tunnel {
        /// Tunnel direction.
        dir: Dir,
        /// Entry or exit hood.
        role: TunnelRole,
        /// Paired span distance (`2..=6`).
        span: u8,
        /// Backing item ID.
        backing_item: ItemId,
        /// Carried item.
        item: Option<(ItemId, u8)>,
    },
    /// Loose stashed floor pile of excess/unneeded items (`<= 32` per tile,
    /// `100%` mass-conserved in `assert_conservation`).
    FloorPile {
        /// Stashed item ID.
        item: ItemId,
        /// Number of items stacked on this tile (`1..=32`).
        count: u32,
    },
    /// Growing or mature Timber Grove tree (`1:1` backed by `tree_seed` until chopped).
    /// Stages: `0` = sprout, `1` = sapling, `2` = mature (harvestable into `4 wood_log + 2 tree_seed`).
    Tree {
        /// Growth stage (`0..=2`).
        stage: u8,
        /// Ticks accumulated toward next growth stage (`0..TREE_STAGE_TICKS`).
        grow_ticks: u16,
    },
    /// Natural rock outcrop (`boulder == false` yields `3 stone`; `boulder == true`
    /// yields `8 stone + 2 iron_ore` into `ledger.mined` when cleared).
    Rock {
        /// Large boulder (`true`) vs small stone outcrop (`false`).
        boulder: bool,
    },
    /// Flowing workshop river water (unwalkable & unbuildable except via `Bridge`,
    /// or leisure swimming during `LifeAndUpkeep`).
    Water,
    /// Calm fishing pond water (unwalkable & unbuildable, stays clear of factory lanes;
    /// `fish == true` marks tiles where fish glints dart and Isako can cast her line).
    Pond {
        /// Whether a fish periodically surfaces on this pond tile.
        fish: bool,
    },
    /// Decorative meadow shrub (walkable-around and auto-cleared when anything is
    /// built on it — zero conflict with factory expansion).
    Bush,
    /// Soft meadow grass bordering the river banks (walkable; cleared automatically
    /// when a machine, belt, floor pile, or tree is placed on it).
    Grass,
    /// Trodden earth leading up to the bridge. Walkable, and may be built over.
    Path,
    /// One cell of a bench, [`BENCH_WIDTH`] cells wide (walkable).
    Bench {
        /// Which cell, from the left. The first one stands for the item.
        part: u8,
        /// Backing item ID (`park_bench`) for exact 1:1 conservation.
        backing_item: ItemId,
    },
    /// Walkable timber plank bridge over water (`1:1` backed by `wood_bridge`).
    Bridge {
        /// Backing item ID (`wood_bridge`) for exact 1:1 conservation.
        backing_item: ItemId,
    },
    /// Cultivated flower (walkable; sown from consumed `flower_seed`s, slowly spreads
    /// and outcompetes neighbours when unmaintained).
    Flower {
        /// Botanical variety.
        species: FlowerSpecies,
        /// Growth stage (`0` = sprout, `1` = bud, `2` = full bloom).
        stage: u8,
        /// Ticks accumulated toward next growth stage (`0..FLOWER_STAGE_TICKS`).
        grow_ticks: u16,
    },
}

impl SurfaceTile {
    /// Bare ground: something can be built here.
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Empty | Self::Grass | Self::Path | Self::Bush)
    }
}

/// Somewhere to sit outdoors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seat {
    /// On the bench across the river.
    Bench,
    /// Against the trunk of this tree.
    Tree(Pos),
}

/// Underfloor kinetic layer tile (zero surface belt conflict!).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum KineticTile {
    /// No shaft under this cell.
    #[default]
    None,
    /// Underfloor kinetic shaft (`1:1` backed by `shaft_segment`).
    Shaft {
        /// Connects East-West.
        horiz: bool,
        /// Connects North-South.
        vert: bool,
        /// Backing item ID.
        backing_item: ItemId,
    },
    /// Built-in drive coupling directly under a kinetic machine/generator footprint.
    MachineDrive {
        /// Machine UID coupled to this cell.
        machine_uid: u32,
    },
}

/// Combined two-plane cell with background outdoor ground texture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    /// Background outdoor ground texture (bare dirt, meadow, pebbles, wildflowers, reeds, moss).
    #[serde(default)]
    pub ground: GroundTile,
    /// Surface layer (machines, belts, tunnels, splitters).
    pub surface: SurfaceTile,
    /// Underfloor kinetic shaft layer.
    pub kinetic: KineticTile,
}

/// In-progress recipe craft holding its consumed inputs until completion so
/// dismantling mid-craft refunds 100% cleanly (`Δ = 0`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveCraft {
    /// Recipe being crafted.
    pub recipe: RecipeId,
    /// Held inputs (counted in `MachineBuffers` / `WorkersInv` until completion).
    pub held_inputs: Vec<(ItemId, u32)>,
    /// Remaining ticks (in Q8 sub-ticks for smooth RPM/focus scaling).
    pub remaining_q8: u32,
}

/// A live machine instance on the factory floor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineInstance {
    /// Stable monotonic UID.
    pub uid: u32,
    /// Interned machine archetype.
    pub kind: MachineId,
    /// Top-left grid coordinate.
    pub pos: Pos,
    /// Configured recipe (for `Processor`).
    pub recipe: Option<RecipeId>,
    /// Targeted ore (for `ChatMiner`).
    pub target_ore: Option<ItemId>,
    /// Typed input slots (or general crate contents for `Storage`/`DepotPort`).
    pub inputs: BTreeMap<ItemId, u32>,
    /// Output buffer awaiting belt push or worker pickup.
    pub outputs: BTreeMap<ItemId, u32>,
    /// Buffered unburned fuel quantity (conserved until burned).
    pub fuel_item: Option<ItemId>,
    /// Count of unburned fuel items held in the firebox.
    pub fuel_qty: u32,
    /// Remaining burn ticks from the currently lit fuel item.
    pub fuel_ticks_left: u16,
    /// Currently executing craft (inputs held inside until completion).
    pub active_craft: Option<ActiveCraft>,
    /// Whether temporarily disabled (0 SU draw during overstress recovery).
    pub disabled: bool,
    /// Connected kinetic network ID (recomputed every tick).
    pub network_id: u16,
    /// Chat miner tick phase.
    pub miner_cooldown: u16,
    /// Telemetry: consecutive ticks starved of inputs/fuel.
    pub starved_ticks: u32,
    /// Telemetry: consecutive ticks blocked on full outputs.
    pub blocked_ticks: u32,
}

impl MachineInstance {
    /// Check if this machine structurally accepts `item` as a recipe/storage input.
    /// Wrong items are structurally rejected (slot contamination unrepresentable).
    pub fn accepts_input(&self, catalog: &Catalog, item: ItemId) -> bool {
        let def = catalog.machine(self.kind);
        match def.behavior {
            MachineBehavior::Processor { .. } => {
                let Some(rid) = self.recipe else {
                    return false;
                };
                let r = catalog.recipe(rid);
                r.inputs.iter().any(|&(req, qty)| {
                    req == item
                        && self.inputs.get(&item).copied().unwrap_or(0)
                            < qty.saturating_mul(4).max(8)
                })
            }
            MachineBehavior::Storage { slots, stack_limit } => {
                let cur = self.inputs.get(&item).copied().unwrap_or(0);
                if cur > 0 {
                    cur < stack_limit
                } else {
                    self.inputs.len() < usize::from(slots)
                }
            }
            MachineBehavior::DepotPort { batch_size } => {
                let cur = self.inputs.get(&item).copied().unwrap_or(0);
                cur < u32::from(batch_size).saturating_mul(4)
            }
            MachineBehavior::Generator { .. } | MachineBehavior::ChatMiner { .. } => false,
            // The workbench doubles as the alcove's storage, which takes anything.
            MachineBehavior::Utility { .. } => self.kind == catalog.starter_kit.workbench_machine,
        }
    }

    /// Check if this machine structurally accepts `item` as burner fuel.
    pub fn accepts_fuel(&self, catalog: &Catalog, item: ItemId) -> bool {
        let def = catalog.machine(self.kind);
        def.fuel_tag && catalog.item(item).fuel_ticks > 0 && self.fuel_qty < 16
    }

    /// World-space coordinates of every `(port_cell, outward_neighbor, dir, io)` on this machine.
    pub fn world_ports(
        &self,
        catalog: &Catalog,
        scale: GridScale,
        w: u16,
        h: u16,
    ) -> Vec<(Pos, Option<Pos>, Dir, PortIo)> {
        let def = catalog.machine(self.kind);
        def.effective_ports(scale)
            .iter()
            .map(|p| {
                let cell = Pos::new(
                    self.pos.x.saturating_add(u16::from(p.rel.0)),
                    self.pos.y.saturating_add(u16::from(p.rel.1)),
                );
                let out = cell.step(p.dir, w, h);
                (cell, out, p.dir, p.io)
            })
            .collect()
    }
}

/// Summary of one connected kinetic shaft network.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KineticNetworkInfo {
    /// Total SU supplied by active generators on this network.
    pub supply_su: u32,
    /// Total SU demanded by enabled machines on this network.
    pub demand_su: u32,
    /// Active speed multiplier tier (`1..=3`, or `0` if unpowered/overstressed).
    pub rpm_tier: u8,
    /// True iff `demand_su > supply_su` (authentic Create overstress halt).
    pub overstressed: bool,
}

/// World-owned blueprint ghost operation (intent lives in world state!).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GhostOp {
    /// Place a machine (`1:1` consumes `item` from inventory).
    BuildMachine {
        /// Machine archetype to place.
        kind: MachineId,
        /// Optional recipe to pre-configure on placement.
        recipe: Option<RecipeId>,
        /// Optional target ore for `ChatMiner`.
        target_ore: Option<ItemId>,
    },
    /// Place a surface conveyor belt (`1:1` consumes `backing_item`).
    BuildBelt {
        /// Belt flow direction.
        dir: Dir,
        /// Belt tier (`1` or `3`).
        tier: u8,
        /// Backing item (`belt_segment` or `express_belt_segment`).
        backing_item: ItemId,
    },
    /// Place an underfloor kinetic shaft (`1:1` consumes `shaft_segment`).
    BuildShaft {
        /// Connects horizontally.
        horiz: bool,
        /// Connects vertically.
        vert: bool,
    },
    /// Place a tunnel entrance or exit hood (`1:1` consumes `tunnel_hood`).
    BuildTunnel {
        /// Flow direction.
        dir: Dir,
        /// Entry or Exit.
        role: TunnelRole,
        /// Span to matching hood.
        span: u8,
    },
    /// Place a surface splitter (`1:1` consumes `splitter_unit`).
    BuildSplitter {
        /// Primary direction.
        dir: Dir,
        /// Optional filter item.
        filter: Option<ItemId>,
    },
    /// In-place upgrade of an existing machine (`upgrade_from` -> `kind`, `1:1` conserved).
    UpgradeMachine {
        /// Upgraded machine archetype.
        kind: MachineId,
    },
    /// In-place upgrade of an existing surface belt (`belt_segment` -> `express_belt_segment`).
    UpgradeBelt {
        /// Target belt tier (`3`).
        tier: u8,
        /// Target backing item (`express_belt_segment`).
        backing_item: ItemId,
    },
    /// Place a walkable wooden bridge plank over a `SurfaceTile::Water` tile.
    BuildBridge {
        /// Backing item ID (`wood_bridge`).
        backing_item: ItemId,
    },
    /// Place a bench, whose leftmost cell is here.
    BuildBench {
        /// Backing item ID (`park_bench`).
        backing_item: ItemId,
    },
    /// Dismantle an obsolete surface entity (`1:1` refunds into inventory).
    DeconstructSurface,
}

impl GhostOp {
    /// Priority tier for machine-first execution:
    /// `0` = Deconstruct, `1` = Trade Post / DepotPort (0 SU, unlocks market goods
    /// needed by Generators), `2` = Generators, `3` = Underfloor Shafts,
    /// `4` = Processors/Storage/Miners/Upgrades/Bridges, `5` = Surface Belts/Tunnels/Splitters.
    /// Building DepotPorts + Generators + Shafts before SU-drawing Machines prevents
    /// both market-dependency deadlocks and construction-time overstress faults.
    pub fn build_priority(&self, catalog: &Catalog) -> u8 {
        match self {
            Self::DeconstructSurface => 0,
            Self::BuildMachine { kind, .. } => match catalog.machine(*kind).behavior {
                MachineBehavior::DepotPort { .. } => 1,
                MachineBehavior::Generator { .. } => 2,
                _ => 4,
            },
            Self::BuildShaft { .. } => 3,
            Self::UpgradeMachine { .. } | Self::BuildBridge { .. } | Self::BuildBench { .. } => 4,
            Self::BuildBelt { .. }
            | Self::BuildTunnel { .. }
            | Self::BuildSplitter { .. }
            | Self::UpgradeBelt { .. } => 5,
        }
    }

    /// The exact `1:1` crafted item required to execute this build ghost (`None` for Deconstruct).
    pub fn required_item(&self, catalog: &Catalog) -> Option<ItemId> {
        match self {
            Self::BuildMachine { kind, .. } | Self::UpgradeMachine { kind } => {
                Some(catalog.machine(*kind).item)
            }
            Self::BuildBelt { backing_item, .. }
            | Self::UpgradeBelt { backing_item, .. }
            | Self::BuildBench { backing_item }
            | Self::BuildBridge { backing_item } => Some(*backing_item),
            Self::BuildShaft { .. } => Some(catalog.shaft_item),
            Self::BuildTunnel { .. } => Some(catalog.tunnel_item),
            Self::BuildSplitter { .. } => Some(catalog.splitter_item),
            Self::DeconstructSurface => None,
        }
    }
}

/// Multi-night incremental construction escrow (`100%` mass-conserved).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEscrow {
    /// Milestone being funded.
    pub milestone: MilestoneId,
    /// Required bill of materials.
    pub required: BTreeMap<ItemId, u32>,
    /// Physically delivered items so far (persisted in SQLite, counted in ledger).
    pub delivered: BTreeMap<ItemId, u32>,
    /// Site coordinate for deliveries (Workbench / Slipstream Depot).
    pub site_pos: Pos,
}

impl ProjectEscrow {
    /// Remaining needed count for `item`.
    pub fn remaining(&self, item: ItemId) -> u32 {
        let req = self.required.get(&item).copied().unwrap_or(0);
        let del = self.delivered.get(&item).copied().unwrap_or(0);
        req.saturating_sub(del)
    }

    /// True when every required item has been delivered.
    pub fn is_complete(&self) -> bool {
        self.required
            .iter()
            .all(|(&id, &req)| self.delivered.get(&id).copied().unwrap_or(0) >= req)
    }

    /// Progress in basis points (`0..=10000`).
    pub fn progress_bps(&self) -> u16 {
        let total_req: u64 = self.required.values().map(|&v| u64::from(v)).sum();
        if total_req == 0 {
            return 10_000;
        }
        let total_del: u64 = self
            .required
            .iter()
            .map(|(&id, &req)| u64::from(self.delivered.get(&id).copied().unwrap_or(0).min(req)))
            .sum();
        ((total_del.saturating_mul(10_000)) / total_req).min(10_000) as u16
    }
}

/// Ephemeral visual feedback event (32-slot ring read by `ui/factory_view/`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FxKind {
    /// 1-tick cyan chalk-compile flash when a ghost becomes a real entity.
    CompileFlash,
    /// Mining strike spark on chat cell or west border.
    Strike {
        /// Chat `(row, col)` if striking a visible chat cell.
        chat_cell: Option<(u8, u8)>,
    },
    /// Day-1 dumb Mojo bonked a wrong item against a typed port (`?`).
    MojoBonk,
    /// Speech bubble / workshop log micro-bark.
    Bark {
        /// Bark category.
        event: BarkEvent,
        /// Rendered data-driven line.
        text: String,
    },
    /// Slipstream cargo pod arrival.
    PodLand {
        /// Item delivered.
        item: ItemId,
        /// Quantity delivered.
        qty: u32,
    },
    /// Brief right-edge / trade-post parcel flash (`» +8c` / `« +2 leather`).
    TradeParcel {
        /// True when receiving bought goods, false when dispatching exported goods.
        incoming: bool,
        /// Compact label for renderer display.
        text: String,
    },
}

/// Timed VFX entry inside `World::fx_ring`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FxEvent {
    /// Grid position.
    pub pos: Pos,
    /// Event payload.
    pub kind: FxKind,
    /// Remaining ticks until expiry.
    pub ttl: u8,
}

/// Cumulative `u64` conservation-of-mass ledger (verified every tick in tests).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConservationLedger {
    /// Exact Day-1 starter kit items (`t = 0`, never mutated afterward).
    pub starter_kit: BTreeMap<ItemId, u64>,
    /// Cumulative raw ores mined from chat / west-seam overburden.
    pub mined: BTreeMap<ItemId, u64>,
    /// Cumulative outputs produced by completed hand/machine recipes.
    pub recipe_out: BTreeMap<ItemId, u64>,
    /// Cumulative inputs consumed by completed recipes + burned fuel.
    pub recipe_in: BTreeMap<ItemId, u64>,
    /// Cumulative provisions consumed for focus/Mojo buffs.
    pub consumed_provisions: BTreeMap<ItemId, u64>,
    /// Cumulative items exported to off-screen Vault / DepotBridge.
    pub depot_exported: BTreeMap<ItemId, u64>,
    /// Cumulative items imported from off-screen Vault / DepotBridge.
    pub depot_imported: BTreeMap<ItemId, u64>,
    /// Cumulative items permanently contributed to Daikoku Relay or Milestones.
    pub relay_sent: BTreeMap<ItemId, u64>,
}

/// Conservation mismatch error reported by [`World::assert_conservation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConservationError {
    /// Item that failed conservation.
    pub item_slug: String,
    /// Physical count observed in world + workers + escrow.
    pub actual: u64,
    /// Expected ledger balance.
    pub expected: i128,
}

impl fmt::Display for ConservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "mass conservation violated for '{}': actual={} expected={}",
            self.item_slug, self.actual, self.expected
        )
    }
}

impl std::error::Error for ConservationError {}

/// One entry in the recent workshop constructions log (capped at 8 entries).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildLogEntry {
    /// Human-readable display name (e.g. `"Burner Smelter"`, `"Shaft"`, `"Belt"`).
    pub name: String,
    /// Coalesced count (`1` for machines/props, `N` for consecutive shafts/belts).
    pub count: u32,
    /// Simulation tick of the most recent placement in this entry.
    pub tick: u64,
}

/// Unique worker ID inside `WorkerPool` (`0` = Isako, `1..` = Mojos).
pub type WorkerId = u8;

/// Dynamic zone layout rectangles computed by `layout.rs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneRects {
    /// Top-right carved-out Living Space (`Mezzanine Alcove` → `Encoder Sanctum`).
    pub living: Rect,
    /// Single-cell threshold doorway connecting `living` to the factory floor.
    pub threshold: Pos,
    /// Left border mining frontier adjacent to upper-third chat.
    pub west_frontier: Rect,
    /// Power/kinetic generator spine.
    pub power_spine: Rect,
    /// Right-edge Slipstream Depot & Mall dock.
    pub east_dock: Rect,
    /// Central stratified production floor.
    pub production: Rect,
    /// Compact reserved Timber Grove patch for planting & harvesting trees.
    #[serde(default)]
    pub grove: Rect,
    /// Floor reserved for the bottom-right HUD column (`None` when tiny): the
    /// `Recent` box ([`compute_build_log_rect`]) at its foot, and `Inventory` in
    /// whatever is left above it. Nothing is built there and nobody walks there.
    #[serde(rename = "build_log")]
    pub hud: Option<Rect>,
}

impl ZoneRects {
    /// Move the top edge of the HUD column; the east dock takes up the slack.
    fn set_hud_top(&mut self, top: u16) {
        if let Some(hud) = &mut self.hud {
            hud.h = hud.bottom().saturating_sub(top);
            hud.y = top;
            self.east_dock.h = top.saturating_sub(1).saturating_sub(self.east_dock.y);
        }
    }

    /// The one opening in the Living Space walls: the bottom-wall cell above
    /// [`Self::threshold`]. `None` when the room is too small to have walls.
    ///
    /// Drawing, walking and the crossing animation all share this cell.
    pub fn hatch(&self) -> Option<Pos> {
        let l = self.living;
        (l.w >= 6 && l.h >= 4).then(|| {
            Pos::new(
                self.threshold.x.clamp(l.x + 1, l.right() - 2),
                l.bottom() - 1,
            )
        })
    }

    /// Whether `p` is solid Living Space wall (the border ring minus the hatch).
    pub fn is_living_wall(&self, p: Pos) -> bool {
        let l = self.living;
        self.hatch().is_some_and(|hatch| {
            l.contains(p)
                && p != hatch
                && (p.x == l.x || p.x == l.right() - 1 || p.y == l.y || p.y == l.bottom() - 1)
        })
    }
}

/// Complete serializable headless factory world state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct World {
    /// Logical grid width in terminal cells.
    pub width: u16,
    /// Logical grid height in terminal cells.
    pub height: u16,
    /// Active responsive machine footprint scale (`Spacious` `5×3` vs `Compact` `3×2`).
    pub scale: GridScale,
    /// Current settled viewport size (transient shrinks clip without tearing down).
    pub viewport: (u16, u16),
    /// Consecutive ticks the viewport has stayed significantly smaller than logical bounds.
    pub shrink_ticks: u16,
    /// Current 4 Hz simulation tick.
    pub tick: u64,
    /// Dense `width * height` two-plane grid.
    pub cells: Vec<Cell>,
    /// Dynamic macro-zone rects.
    pub zones: ZoneRects,
    /// Placed machines keyed by monotonic `uid`.
    pub machines: BTreeMap<u32, MachineInstance>,
    /// Next machine UID.
    next_machine_uid: u32,
    /// Kinetic networks recomputed each tick.
    pub networks: Vec<KineticNetworkInfo>,
    /// World-owned surface blueprint ghosts (`Pos -> GhostOp`).
    pub ghosts: BTreeMap<Pos, GhostOp>,
    /// World-owned underfloor kinetic shaft ghosts (`Pos -> GhostOp::BuildShaft`),
    /// kept structurally disjoint from `ghosts` so crossing surface belts can
    /// never drop an underfloor kinetic shaft!
    pub kinetic_ghosts: BTreeMap<Pos, GhostOp>,
    /// Chalk reveal sweep cursor (`0..=total_ghosts`, strictly `+1` tile/tick).
    pub chalk_revealed: u16,
    /// Upstream→downstream emission order of active ghosts (for progressive 1-tile/tick reveal).
    #[serde(default)]
    pub ghost_order: Vec<Pos>,
    /// World-owned tile reservations (`Pos -> WorkerId`) preventing Mojo/Isako races.
    pub reserved: FxHashMap<Pos, WorkerId>,
    /// Installed Living Space props by slot (`1:1` conserved).
    pub living_props: BTreeMap<LivingSlot, PropId>,
    /// Actual interior alcove top-left coordinates for each installed Living Space prop.
    #[serde(default)]
    pub living_prop_pos: BTreeMap<LivingSlot, Pos>,
    /// Interior Living Space floor tiles paved with wooden planks (`1:1` conserved
    /// `wood_plank` items; unplanked interior tiles show textured bare dirt).
    #[serde(default)]
    pub living_planks: BTreeMap<Pos, ItemId>,
    /// Active Living Space carve-out room tier (`1..=3`).
    pub room_tier: u8,
    /// Unlocked machine archetypes beyond Night-1 T1 defaults.
    pub unlocked_machines: BTreeSet<MachineId>,
    /// Unlocked milestones (`MilestoneId`s completed).
    pub completed_milestones: BTreeSet<MilestoneId>,
    /// Current Mojo intelligence tier (`Dumb` → `Hauler` → `Builder`).
    pub mojo_tier: MojoTier,
    /// Active multi-night background project escrow.
    pub macro_project: Option<ProjectEscrow>,
    /// Where Isako leaves coal for the Mojos, next to the chat.
    #[serde(default)]
    pub coal_heap: Option<Pos>,
    /// The books on Isako's shelf, all of which she has read.
    #[serde(default)]
    pub shelved_books: u32,
    /// The tree Isako is sitting under, or on her way to. Nobody fells it.
    #[serde(default)]
    pub shade: Option<Pos>,
    /// Current Isako focus speed multiplier in Q8 (`256 = 1.0×` baseline, never `< 256`).
    pub focus_q8: u16,
    /// Remaining ticks on active provision focus buff.
    pub focus_buff_ticks: u16,
    /// Display name of the currently active provision buff (e.g. `"Coffee"`), if any.
    #[serde(default)]
    pub active_provision_name: Option<String>,
    /// Remaining ticks on active Mojo kirabug treat speed buff.
    pub mojo_buff_ticks: u16,
    /// Ephemeral VFX / bark ring (bounded to 32 entries).
    pub fx_ring: Vec<FxEvent>,
    /// Recent completed constructions (chronological, newest at back, capped at 8 entries).
    pub recent_builds: VecDeque<BuildLogEntry>,
    /// Exact per-tick conservation-of-mass ledger.
    pub ledger: ConservationLedger,
}

/// Which cells are out of reach: see [`World::cut_off`].
#[derive(Debug, Clone, Default)]
pub struct CutOff {
    width: u16,
    cells: Vec<bool>,
}

impl CutOff {
    /// Whether `p` is out of reach.
    pub fn contains(&self, p: Pos) -> bool {
        p.x < self.width
            && self
                .cells
                .get(usize::from(p.y) * usize::from(self.width) + usize::from(p.x))
                .copied()
                .unwrap_or(false)
    }
}

impl World {
    /// Initialize a clean Day-1 workshop with the exact starter kit:
    /// `1× alcove_workbench`, `0` ores/belts/machines/props (tool & Mojos held by `WorkerPool`).
    pub fn new(catalog: &Catalog, width: u16, height: u16) -> Self {
        let w = width.max(32);
        let h = height.max(16);
        let scale = GridScale::for_size(w, h);
        let mut world = Self {
            width: w,
            height: h,
            scale,
            viewport: (w, h),
            shrink_ticks: 0,
            tick: 0,
            cells: vec![Cell::default(); usize::from(w) * usize::from(h)],
            zones: compute_zones(catalog, w, h, 1),
            machines: BTreeMap::new(),
            next_machine_uid: 1,
            networks: Vec::new(),
            ghosts: BTreeMap::new(),
            kinetic_ghosts: BTreeMap::new(),
            chalk_revealed: 0,
            ghost_order: Vec::new(),
            reserved: FxHashMap::default(),
            living_props: BTreeMap::new(),
            living_prop_pos: BTreeMap::new(),
            living_planks: BTreeMap::new(),
            room_tier: 1,
            unlocked_machines: default_t1_machines(catalog),
            completed_milestones: BTreeSet::new(),
            mojo_tier: MojoTier::Dumb,
            macro_project: None,
            shelved_books: 0,
            shade: None,
            coal_heap: None,
            focus_q8: 256,
            focus_buff_ticks: 0,
            active_provision_name: None,
            mojo_buff_ticks: 0,
            fx_ring: Vec::new(),
            recent_builds: VecDeque::new(),
            ledger: ConservationLedger::default(),
        };

        // Place starter non-dismantleable alcove_workbench inside the Mezzanine Alcove.
        let wb_id = catalog.starter_kit.workbench_machine;
        let wb_item = catalog.machine(wb_id).item;
        let wb_pos = Pos::new(
            world.zones.living.x.saturating_add(1),
            world.zones.living.y.saturating_add(1),
        );
        let _ = world.place_machine_raw(catalog, wb_id, wb_pos, None, None);
        *world.ledger.starter_kit.entry(wb_item).or_insert(0) += 1;
        *world
            .ledger
            .starter_kit
            .entry(catalog.starter_kit.tool_item)
            .or_insert(0) += 1;

        // Pre-seed Recent Constructions with Day-1 starter fixtures so the pane is informative at t = 0.
        world.recent_builds.push_back(BuildLogEntry {
            name: catalog.item(wb_item).name.clone(),
            count: 1,
            tick: 0,
        });
        if catalog.starter_kit.starter_mojos > 0 {
            world.recent_builds.push_back(BuildLogEntry {
                name: "Starter Mojo".to_string(),
                count: u32::from(catalog.starter_kit.starter_mojos),
                tick: 0,
            });
        }

        world.seed_natural_terrain();
        world
    }

    /// Re-anchor or extend natural terrain after a terminal canvas growth:
    /// - On a fresh workshop (only starter `alcove_workbench`, e.g. frame-1 grow from
    ///   `48×24` to the real terminal size), cleanly re-seed terrain at the real bottom-left.
    /// - On an active workshop with placed entities, extend the river's lowest `Water`
    ///   tiles smoothly south-east through `Empty`/`Grass` down to `bottom_y` so it never
    ///   hangs mid-screen (100% mass-conserved, never overwriting built entities!).
    pub fn update_terrain_after_grow(&mut self, catalog: &Catalog) {
        let wb = catalog.starter_kit.workbench_machine;
        let is_fresh = self.machines.values().all(|m| m.kind == wb)
            && self.ghosts.is_empty()
            && self.kinetic_ghosts.is_empty()
            && self.cells.iter().all(|c| {
                matches!(
                    c.surface,
                    SurfaceTile::Empty
                        | SurfaceTile::MachinePart { .. }
                        | SurfaceTile::Rock { .. }
                        | SurfaceTile::Water
                        | SurfaceTile::Pond { .. }
                        | SurfaceTile::Bush
                        | SurfaceTile::Grass
                ) && matches!(
                    c.kinetic,
                    KineticTile::None | KineticTile::MachineDrive { .. }
                )
            });
        if is_fresh {
            for c in &mut self.cells {
                if matches!(
                    c.surface,
                    SurfaceTile::Rock { .. }
                        | SurfaceTile::Water
                        | SurfaceTile::Pond { .. }
                        | SurfaceTile::Bush
                        | SurfaceTile::Grass
                ) {
                    c.surface = SurfaceTile::Empty;
                }
                c.ground = GroundTile::Dirt;
            }
            self.seed_natural_terrain();
        } else {
            terrain::extend_river_to_bottom(self);
            let bounds = FeatureBounds::workshop(self);
            terrain::stamp_workshop_pond(self, &bounds, 0x15a4_0001);
            terrain::stamp_ground_biome(self, &bounds, 0x15a4_0001);
        }
    }

    /// Deterministically seed natural workshop terrain via reusable [`terrain`]
    /// feature stamps: meandering SE river + banks, quiet edge fishing pond,
    /// edge-to-edge ground biome texture, decorative bushes, and stone outcrops.
    pub fn seed_natural_terrain(&mut self) {
        let bounds = FeatureBounds::workshop(self);
        let seed = 0x15a4_0001u64;
        terrain::stamp_river(self, &bounds);
        terrain::stamp_workshop_pond(self, &bounds, seed);
        terrain::stamp_ground_biome(self, &bounds, seed);
        terrain::stamp_shrubs_and_outcrops(self, &bounds, seed);
    }

    /// Backfill ground textures, pond (if space allows), and prop positions when
    /// restoring an older save, and refund any out-of-bounds floor planks to alcove.
    pub fn ensure_terrain_and_living_layout(&mut self, catalog: &Catalog) {
        let has_textured_ground = self.cells.iter().any(|c| c.ground != GroundTile::Dirt);
        let bounds = FeatureBounds::workshop(self);
        if !has_textured_ground {
            terrain::stamp_workshop_pond(self, &bounds, 0x15a4_0001);
            terrain::stamp_ground_biome(self, &bounds, 0x15a4_0001);
        }
        self.reconcile_living_planks(catalog);
        self.ensure_living_prop_positions(catalog);
    }

    /// Strict interior rectangle of `zones.living` (excluding its 1-cell border).
    pub fn living_inner_rect(&self) -> Rect {
        let l = self.zones.living;
        if l.w <= 2 || l.h <= 2 {
            return Rect::default();
        }
        Rect::new(
            l.x.saturating_add(1),
            l.y.saturating_add(1),
            l.w.saturating_sub(2),
            l.h.saturating_sub(2),
        )
    }

    /// Refund any wooden floor planks that fell outside `zones.living`'s interior
    /// (e.g., after a viewport shift/shrink) 1:1 back into the alcove workbench.
    pub fn reconcile_living_planks(&mut self, catalog: &Catalog) {
        let inner = self.living_inner_rect();
        let mut removed: Vec<(Pos, ItemId)> = Vec::new();
        self.living_planks.retain(|&pos, &mut item| {
            if inner.contains(pos) {
                true
            } else {
                removed.push((pos, item));
                false
            }
        });
        for (_, item) in removed {
            self.store_in_alcove(catalog, item, 1);
        }
    }

    /// Next interior Living Space tile that still has a bare dirt floor.
    pub fn next_unplanked_living_tile(&self) -> Option<Pos> {
        let inner = self.living_inner_rect();
        for y in inner.y..inner.bottom() {
            for x in inner.x..inner.right() {
                let p = Pos::new(x, y);
                if !self.living_planks.contains_key(&p) {
                    return Some(p);
                }
            }
        }
        None
    }

    /// Count of interior Living Space tiles not yet planked.
    pub fn unplanked_living_count(&self) -> usize {
        let inner = self.living_inner_rect();
        let total = usize::from(inner.w) * usize::from(inner.h);
        total.saturating_sub(self.living_planks.len())
    }

    /// Lay `1× backing_item` (`wood_plank`) onto bare interior dirt tile `pos`.
    pub fn lay_living_plank(&mut self, pos: Pos, backing_item: ItemId) -> bool {
        if !self.living_inner_rect().contains(pos) || self.living_planks.contains_key(&pos) {
            return false;
        }
        self.living_planks.insert(pos, backing_item);
        true
    }

    /// Ensure every installed prop in `living_props` has a stored position inside
    /// `living_prop_pos` (initializing legacy saves without moving existing props).
    pub fn ensure_living_prop_positions(&mut self, catalog: &Catalog) {
        self.living_prop_pos
            .retain(|slot, _| self.living_props.contains_key(slot));
        let missing: Vec<LivingSlot> = self
            .living_props
            .keys()
            .copied()
            .filter(|slot| !self.living_prop_pos.contains_key(slot))
            .collect();
        for slot in missing {
            if let Some((pos, _)) = self.preferred_prop_pos(catalog, slot, Some(slot)) {
                self.living_prop_pos.insert(slot, pos);
            } else {
                let inner = self.living_inner_rect();
                if inner.w > 0 && inner.h > 0 {
                    self.living_prop_pos
                        .insert(slot, Pos::new(inner.x, inner.y));
                }
            }
        }
    }

    /// Score a candidate top-left interior cell `pos` for a `3×2` prop in `slot`
    /// against an arbitrary `placed` map (lower is better; `None` if out of bounds,
    /// overlapping the workbench, blocking the hatch doorway cell, or colliding with
    /// another placed prop other than `exclude`).
    fn score_prop_pos_against(
        &self,
        catalog: &Catalog,
        slot: LivingSlot,
        pos: Pos,
        exclude: Option<LivingSlot>,
        placed: &BTreeMap<LivingSlot, Pos>,
    ) -> Option<i32> {
        const PROP_W: u16 = 3;
        const PROP_H: u16 = 2;
        let inner = self.living_inner_rect();
        if inner.w < PROP_W || inner.h < PROP_H {
            return None;
        }
        if pos.x < inner.x
            || pos.y < inner.y
            || pos.x + PROP_W > inner.right()
            || pos.y + PROP_H > inner.bottom()
        {
            return None;
        }
        let rect = Rect::new(pos.x, pos.y, PROP_W, PROP_H);
        let wb_kind = catalog.starter_kit.workbench_machine;
        if let Some(wb) = self.machines.values().find(|m| m.kind == wb_kind) {
            let sz = catalog.machine(wb_kind).effective_size(self.scale);
            let wb_rect = Rect::new(wb.pos.x, wb.pos.y, u16::from(sz.0), u16::from(sz.1));
            if rect.x < wb_rect.right()
                && wb_rect.x < rect.right()
                && rect.y < wb_rect.bottom()
                && wb_rect.y < rect.bottom()
            {
                return None;
            }
        }
        // Never block the doorway tile directly inside the Living Space hatch.
        if let Some(hatch) = self.zones.hatch() {
            let doorway = Pos::new(hatch.x, hatch.y.saturating_sub(1));
            if rect.contains(doorway) {
                return None;
            }
        }
        // Check overlap against other already-placed props.
        for (&other_slot, &opos) in placed {
            if Some(other_slot) == exclude || !self.living_props.contains_key(&other_slot) {
                continue;
            }
            let orect = Rect::new(opos.x, opos.y, PROP_W, PROP_H);
            if rect.x < orect.right()
                && orect.x < rect.right()
                && rect.y < orect.bottom()
                && orect.y < rect.bottom()
            {
                return None;
            }
        }

        // Architectural preferences per slot (normalized `(fx_pct, fy_pct)` in `0..=100`
        // + whether the slot strongly prefers hugging the back wall). Spaced so all 7
        // Mezzanine Alcove props (14×5 inner) and all 8 Studio/Sanctum props fit cleanly
        // with zero overlap and an unobstructed doorway.
        let (fx, fy, wall_slot): (i32, i32, bool) = match slot {
            LivingSlot::Wall => (32, 0, true),
            LivingSlot::Light => (60, 0, true),
            LivingSlot::Books => (82, 0, true),
            LivingSlot::Media => (100, 0, true),
            LivingSlot::Pet => (0, 100, false),
            LivingSlot::Desk => (28, 100, false),
            LivingSlot::Bed => (72, 100, false),
            LivingSlot::Pantry => (100, 100, false),
        };
        let span_x = i32::from(inner.w.saturating_sub(PROP_W));
        let span_y = i32::from(inner.h.saturating_sub(PROP_H));
        let target_x = i32::from(inner.x) + (span_x * fx) / 100;
        let target_y = i32::from(inner.y) + (span_y * fy) / 100;
        let dx = i32::from(pos.x) - target_x;
        let dy = i32::from(pos.y) - target_y;
        let mut score = dx * dx + (dy * dy) * 3;
        if wall_slot && pos.y != inner.y {
            score += 24;
        }
        if !wall_slot && inner.h >= 4 && pos.y == inner.y {
            score += 10;
        }
        if let Some(hatch) = self.zones.hatch() {
            let door_dist = i32::from(pos.x + 1).abs_diff(i32::from(hatch.x))
                + i32::from(pos.y + 1).abs_diff(i32::from(hatch.y.saturating_sub(1)));
            if door_dist <= 1 {
                score += 16;
            }
        }
        Some(score)
    }

    /// Score a candidate top-left interior cell `pos` for a `3×2` prop in `slot`
    /// (lower is better; `None` if out of bounds, overlapping the workbench, blocking
    /// the hatch doorway cell, or colliding with another prop other than `exclude`).
    pub fn score_prop_pos(
        &self,
        catalog: &Catalog,
        slot: LivingSlot,
        pos: Pos,
        exclude: Option<LivingSlot>,
    ) -> Option<i32> {
        self.score_prop_pos_against(catalog, slot, pos, exclude, &self.living_prop_pos)
    }

    /// Best interior position and score for `slot` inside `zones.living`, evaluated
    /// against `placed`.
    fn preferred_prop_pos_against(
        &self,
        catalog: &Catalog,
        slot: LivingSlot,
        exclude: Option<LivingSlot>,
        placed: &BTreeMap<LivingSlot, Pos>,
    ) -> Option<(Pos, i32)> {
        let inner = self.living_inner_rect();
        if inner.w < 3 || inner.h < 2 {
            return None;
        }
        let mut best: Option<(i32, Pos)> = None;
        for y in inner.y..=inner.bottom().saturating_sub(2) {
            for x in inner.x..=inner.right().saturating_sub(3) {
                let p = Pos::new(x, y);
                if let Some(score) = self.score_prop_pos_against(catalog, slot, p, exclude, placed)
                    && best.is_none_or(|(bs, bp)| (score, p) < (bs, bp))
                {
                    best = Some((score, p));
                }
            }
        }
        best.map(|(score, pos)| (pos, score))
    }

    /// Best interior position and score for `slot` inside `zones.living`.
    pub fn preferred_prop_pos(
        &self,
        catalog: &Catalog,
        slot: LivingSlot,
        exclude: Option<LivingSlot>,
    ) -> Option<(Pos, i32)> {
        self.preferred_prop_pos_against(catalog, slot, exclude, &self.living_prop_pos)
    }

    /// Compute a clean, globally non-overlapping target layout for all currently owned
    /// Living Space props, independent of their current (possibly piled-up) positions.
    pub fn ideal_living_layout(&self, catalog: &Catalog) -> BTreeMap<LivingSlot, Pos> {
        const ORDER: [LivingSlot; 8] = [
            LivingSlot::Wall,
            LivingSlot::Light,
            LivingSlot::Books,
            LivingSlot::Media,
            LivingSlot::Pet,
            LivingSlot::Desk,
            LivingSlot::Bed,
            LivingSlot::Pantry,
        ];
        let mut layout = BTreeMap::new();
        for slot in ORDER {
            if !self.living_props.contains_key(&slot) {
                continue;
            }
            if let Some((pos, _)) =
                self.preferred_prop_pos_against(catalog, slot, Some(slot), &layout)
            {
                layout.insert(slot, pos);
            }
        }
        layout
    }

    /// Count owned props currently sitting in an invalid/overlapping spot (e.g., stacked
    /// on top of the workbench or another prop, blocking the hatch, or out of bounds).
    pub fn invalid_living_prop_count(&self, catalog: &Catalog) -> usize {
        self.living_props
            .keys()
            .filter(|&&slot| {
                self.living_prop_pos.get(&slot).is_none_or(|&pos| {
                    self.score_prop_pos(catalog, slot, pos, Some(slot))
                        .is_none()
                })
            })
            .count()
    }

    /// Find an installed prop that is out of place (invalid/overlapping spot, or away
    /// from the clean [`Self::ideal_living_layout`]) so Isako can physically move it,
    /// including unblocking two props that sit in each other's ideal spots.
    pub fn find_prop_to_rearrange(&self, catalog: &Catalog) -> Option<(LivingSlot, Pos, Pos)> {
        let ideal = self.ideal_living_layout(catalog);

        // Pass 1: Move a prop directly to its ideal spot (invalid/overlapping props first,
        // then props that are out of place or blocking another prop's ideal spot).
        let mut best_direct: Option<(u8, i32, LivingSlot, Pos, Pos)> = None;
        for (&slot, &target) in &ideal {
            let Some(&cur) = self.living_prop_pos.get(&slot) else {
                if self
                    .score_prop_pos(catalog, slot, target, Some(slot))
                    .is_some()
                {
                    return Some((slot, target, target));
                }
                continue;
            };
            if cur == target {
                continue;
            }
            let Some(target_score) = self.score_prop_pos(catalog, slot, target, Some(slot)) else {
                continue;
            };
            let cur_score = self.score_prop_pos(catalog, slot, cur, Some(slot));
            let (tier, gain) = match cur_score {
                None => (2u8, 10_000),
                Some(cs) => {
                    // Check if `cur` overlaps another prop's ideal spot (making room!).
                    let cur_rect = Rect::new(cur.x, cur.y, 3, 2);
                    let blocking_other = ideal.iter().any(|(&os, &op)| {
                        os != slot
                            && cur_rect.x < op.x + 3
                            && op.x < cur_rect.right()
                            && cur_rect.y < op.y + 2
                            && op.y < cur_rect.bottom()
                    });
                    let g = cs - target_score;
                    if blocking_other {
                        (1u8, g.max(100))
                    } else if g >= 2 {
                        (0u8, g)
                    } else {
                        continue;
                    }
                }
            };
            if best_direct.is_none_or(|(bt, bg, bs, _, _)| (tier, gain, slot) > (bt, bg, bs)) {
                best_direct = Some((tier, gain, slot, cur, target));
            }
        }
        if let Some((_, _, slot, from, to)) = best_direct {
            return Some((slot, from, to));
        }

        // Pass 2: If a prop is invalid/overlapping or two props are deadlocked blocking
        // each other's ideal spots, move one misplaced prop to any valid open tile so
        // the next step can seat everything cleanly.
        for (&slot, &target) in &ideal {
            let cur = self.living_prop_pos.get(&slot).copied();
            if cur == Some(target) {
                continue;
            }
            let is_invalid =
                cur.is_none_or(|p| self.score_prop_pos(catalog, slot, p, Some(slot)).is_none());
            if let Some((alt, alt_score)) = self.preferred_prop_pos(catalog, slot, Some(slot))
                && Some(alt) != cur
            {
                let cur_score = cur.and_then(|p| self.score_prop_pos(catalog, slot, p, Some(slot)));
                if is_invalid || cur_score.is_none_or(|cs| cs - alt_score >= 2) {
                    let from = cur.unwrap_or(alt);
                    return Some((slot, from, alt));
                }
            }
        }
        None
    }

    /// Install `prop_id` into its `LivingSlot` at `pos` (or its preferred spot),
    /// returning any replaced lower-tier prop's `ItemId` so the caller conserves it.
    pub fn install_living_prop(
        &mut self,
        catalog: &Catalog,
        prop_id: PropId,
        pos: Option<Pos>,
    ) -> Option<ItemId> {
        let prop = catalog.prop(prop_id);
        let slot = prop.slot;
        let chosen = pos
            .or_else(|| self.living_prop_pos.get(&slot).copied())
            .or_else(|| {
                self.preferred_prop_pos(catalog, slot, Some(slot))
                    .map(|(p, _)| p)
            });
        if let Some(p) = chosen {
            self.living_prop_pos.insert(slot, p);
        }
        self.living_props
            .insert(slot, prop_id)
            .map(|old| catalog.prop(old).item)
    }

    /// Find a walkable bank cell orthogonally adjacent to a [`SurfaceTile::Pond`]
    /// tile (preferring `fish == true` pond tiles) that Isako can walk to.
    pub fn find_pond_fishing_spot(&self) -> Option<(Pos, Pos)> {
        let cut_off = self.cut_off();
        let (eff_w, eff_h) = self.active_bounds();
        let bottom = eff_h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H);
        let mut fallback: Option<(Pos, Pos)> = None;
        for y in 1..bottom.min(self.height) {
            for x in 0..eff_w.min(self.width) {
                let water = Pos::new(x, y);
                let Some(SurfaceTile::Pond { fish }) = self.cell(water).map(|c| c.surface) else {
                    continue;
                };
                for dir in Dir::ALL {
                    let Some(bank) = water.step(dir, self.width, self.height) else {
                        continue;
                    };
                    if bank.y < 1
                        || bank.y >= bottom
                        || bank.x >= eff_w
                        || cut_off.contains(bank)
                        || !self.walkable(bank)
                    {
                        continue;
                    }
                    if fish {
                        return Some((bank, water));
                    }
                    fallback.get_or_insert((bank, water));
                }
            }
        }
        fallback
    }

    /// Whether `p` is a [`SurfaceTile::Rock`] a worker can walk up to. The HUD may
    /// be laid over rocks, which are then out of reach.
    pub fn is_harvestable_rock(&self, p: Pos) -> bool {
        matches!(
            self.cell(p).map(|c| c.surface),
            Some(SurfaceTile::Rock { .. })
        ) && self.zones.hud.is_none_or(|hud| !hud.contains(p))
    }

    /// [`compute_zones`] for the current viewport and room, with `Inventory` cut
    /// down to floor that is still free: what already stands there stays put.
    ///
    /// Nothing gets built inside the HUD, so the result is a fixed point.
    pub fn fitted_zones(&self, catalog: &Catalog) -> ZoneRects {
        let (w, h) = self.active_bounds();
        let mut zones = compute_zones(catalog, w, h, self.room_tier);
        let (Some(hud), Some(recent)) = (
            zones.hud,
            compute_build_log_rect(w, h, DEFAULT_BUILD_LOG_FOOTER_H),
        ) else {
            return zones;
        };
        let ghost_covers = |p: Pos| {
            self.kinetic_ghosts.contains_key(&p)
                || self.ghosts.iter().any(|(&gp, g)| {
                    let (gw, gh) = match g {
                        GhostOp::BuildMachine { kind, .. } => {
                            catalog.machine(*kind).effective_size(self.scale)
                        }
                        _ => (1, 1),
                    };
                    Rect::new(gp.x, gp.y, u16::from(gw), u16::from(gh)).contains(p)
                })
        };
        let taken = |p: Pos| {
            self.cell(p).is_some_and(|c| {
                !matches!(
                    c.surface,
                    SurfaceTile::Empty
                        | SurfaceTile::Grass
                        | SurfaceTile::Path
                        | SurfaceTile::Bush
                        | SurfaceTile::Rock { .. }
                ) || !matches!(c.kinetic, KineticTile::None)
            }) || ghost_covers(p)
        };
        let lowest_taken = (hud.y..recent.y)
            .rev()
            .find(|&y| (hud.x..hud.right()).any(|x| taken(Pos::new(x, y))));
        if let Some(y) = lowest_taken {
            let top = y + 1;
            let top = if recent.y - top >= INVENTORY_H {
                top
            } else {
                recent.y
            };
            zones.set_hud_top(top);
        }
        zones
    }

    /// The cells that nobody can walk to from the alcove, for want of a bridge. Pick
    /// nothing there to fetch, cut down, plant or build on.
    pub fn cut_off(&self) -> CutOff {
        self.out_of_reach(true)
    }

    /// As [`World::cut_off`], if need be without using the `bridge`.
    fn out_of_reach(&self, bridge: bool) -> CutOff {
        let (w, h) = (self.width, self.height);
        let index = |p: Pos| usize::from(p.y) * usize::from(w) + usize::from(p.x);
        let surface = |p: Pos| self.cell(p).map(|c| c.surface);
        let barred = |p: Pos| {
            matches!(
                surface(p),
                Some(SurfaceTile::Water | SurfaceTile::Pond { .. })
            ) || !bridge && matches!(surface(p), Some(SurfaceTile::Bridge { .. }))
                || self.zones.hud.is_some_and(|hud| hud.contains(p))
        };
        // The river runs on below its last row, so there's no way round its end.
        let is_river = |p: Pos| {
            matches!(
                surface(p),
                Some(SurfaceTile::Water | SurfaceTile::Bridge { .. })
            )
        };
        let mouth = (0..h)
            .rev()
            .find(|&y| (0..w).any(|x| is_river(Pos::new(x, y))));
        let blocked: Vec<bool> = (0..h)
            .flat_map(|y| (0..w).map(move |x| Pos::new(x, y)))
            .map(|p| barred(p) || mouth.is_some_and(|y| p.y > y && is_river(Pos::new(p.x, y))))
            .collect();
        let start = self.zones.threshold;
        if start.x >= w || start.y >= h || blocked[index(start)] {
            return CutOff::default();
        }
        let mut cells: Vec<bool> = (0..h)
            .flat_map(|y| (0..w).map(move |x| Pos::new(x, y)))
            .map(|p| !barred(p))
            .collect();
        cells[index(start)] = false;
        let mut open = vec![start];
        while let Some(at) = open.pop() {
            for y in at.y.saturating_sub(1)..=(at.y + 1).min(h - 1) {
                for x in at.x.saturating_sub(1)..=(at.x + 1).min(w - 1) {
                    let to = Pos::new(x, y);
                    // As in walking: not diagonally between two water tiles.
                    let squeezed = x != at.x
                        && y != at.y
                        && blocked[index(Pos::new(x, at.y))]
                        && blocked[index(Pos::new(at.x, y))];
                    if cells[index(to)] && !squeezed {
                        cells[index(to)] = false;
                        // She may wade in off the bank, but not across.
                        if !blocked[index(to)] {
                            open.push(to);
                        }
                    }
                }
            }
        }
        CutOff { width: w, cells }
    }

    /// Find the nearest harvestable [`SurfaceTile::Rock`] that can be walked to.
    pub fn find_nearest_rock(&self, near: Pos) -> Option<Pos> {
        let (eff_w, eff_h) = self.active_bounds();
        let cut_off = self.cut_off();
        let mut best: Option<(u16, Pos)> = None;
        for y in 1..eff_h {
            for x in 0..eff_w {
                let p = Pos::new(x, y);
                if self.is_harvestable_rock(p) && !cut_off.contains(p) {
                    let d = p.manhattan(near);
                    if best.is_none_or(|(bd, _)| d < bd) {
                        best = Some((d, p));
                    }
                }
            }
        }
        best.map(|(_, p)| p)
    }

    /// Find a clean 2-tile horizontal or vertical `SurfaceTile::Water` crossing
    /// connecting two walkable banks so Isako can lay a `wood_bridge` across the river.
    pub fn find_river_bridge_span(&self) -> Option<Vec<Pos>> {
        let (eff_w, eff_h) = self.active_bounds();
        let is_walkable_bank = |p: Pos| {
            self.is_open(p)
                && !self.zones.living.contains(p)
                && self.zones.hud.is_none_or(|bl| !bl.contains(p))
        };
        let is_open_water = |p: Pos| {
            matches!(self.cell(p).map(|c| c.surface), Some(SurfaceTile::Water))
                && !self.ghosts.contains_key(&p)
        };
        for y in (2..eff_h.saturating_sub(2)).rev() {
            for x in 1..eff_w.saturating_sub(3) {
                let left = Pos::new(x - 1, y);
                let w1 = Pos::new(x, y);
                let w2 = Pos::new(x + 1, y);
                let right = Pos::new(x + 2, y);
                if is_walkable_bank(left)
                    && is_open_water(w1)
                    && is_open_water(w2)
                    && is_walkable_bank(right)
                {
                    return Some(vec![w1, w2]);
                }
            }
        }
        for x in 1..eff_w.saturating_sub(2) {
            for y in 2..eff_h.saturating_sub(3) {
                let top = Pos::new(x, y - 1);
                let w1 = Pos::new(x, y);
                let w2 = Pos::new(x, y + 1);
                let bot = Pos::new(x, y + 2);
                if is_walkable_bank(top)
                    && is_open_water(w1)
                    && is_open_water(w2)
                    && is_walkable_bank(bot)
                {
                    return Some(vec![w1, w2]);
                }
            }
        }
        // Fallback: 3-tile horizontal crossing on wider bends, or 1-tile vertical crossing.
        for y in (2..eff_h.saturating_sub(2)).rev() {
            for x in 1..eff_w.saturating_sub(4) {
                let left = Pos::new(x - 1, y);
                let w1 = Pos::new(x, y);
                let w2 = Pos::new(x + 1, y);
                let w3 = Pos::new(x + 2, y);
                let right = Pos::new(x + 3, y);
                if is_walkable_bank(left)
                    && is_open_water(w1)
                    && is_open_water(w2)
                    && is_open_water(w3)
                    && is_walkable_bank(right)
                {
                    return Some(vec![w1, w2, w3]);
                }
            }
        }
        None
    }

    /// Find a `SurfaceTile::Water` tile orthogonally adjacent to a walkable bank or
    /// bridge so Isako can wade in for a refreshing leisure swim.
    pub fn find_swim_water_tile(&self) -> Option<Pos> {
        let (eff_w, eff_h) = self.active_bounds();
        for y in 1..eff_h.saturating_sub(1) {
            for x in 0..eff_w {
                let p = Pos::new(x, y);
                if !matches!(self.cell(p).map(|c| c.surface), Some(SurfaceTile::Water))
                    || self.zones.hud.is_some_and(|bl| bl.contains(p))
                {
                    continue;
                }
                let has_bank = Dir::ALL.into_iter().any(|d| {
                    p.step(d, eff_w, eff_h).is_some_and(|adj| {
                        matches!(
                            self.cell(adj).map(|c| c.surface),
                            Some(
                                SurfaceTile::Empty
                                    | SurfaceTile::Grass
                                    | SurfaceTile::Path
                                    | SurfaceTile::Bench { .. }
                                    | SurfaceTile::Bridge { .. }
                                    | SurfaceTile::Flower { .. }
                            )
                        ) && self.zones.hud.is_none_or(|bl| !bl.contains(adj))
                    })
                });
                if has_bank {
                    return Some(p);
                }
            }
        }
        None
    }

    /// True if any [`SurfaceTile::Bridge`] or `GhostOp::BuildBridge` exists on the floor.
    pub fn has_bridge_or_ghost(&self) -> bool {
        self.cells
            .iter()
            .any(|c| matches!(c.surface, SurfaceTile::Bridge { .. }))
            || self
                .ghosts
                .values()
                .any(|g| matches!(g, GhostOp::BuildBridge { .. }))
    }

    /// Whether `p` is bare ground.
    pub fn is_open(&self, p: Pos) -> bool {
        self.cell(p).is_some_and(|c| c.surface.is_open())
    }

    /// Where the finished bridge comes ashore: near side first, then the far one.
    /// The river cuts off the bottom left corner, so that is the far side.
    pub fn bridge_ends(&self) -> Option<(Pos, Pos)> {
        if self
            .ghosts
            .values()
            .any(|g| matches!(g, GhostOp::BuildBridge { .. }))
        {
            return None;
        }
        let planks = || {
            (0..self.height)
                .flat_map(|y| (0..self.width).map(move |x| Pos::new(x, y)))
                .filter(|&p| {
                    matches!(
                        self.cell(p).map(|c| c.surface),
                        Some(SurfaceTile::Bridge { .. })
                    )
                })
        };
        let (first, last) = (planks().next()?, planks().next_back()?);
        if first.y == last.y {
            Some((
                Pos::new(last.x + 1, last.y),
                Pos::new(first.x.checked_sub(1)?, first.y),
            ))
        } else {
            Some((
                Pos::new(first.x, first.y.checked_sub(1)?),
                Pos::new(last.x, last.y + 1),
            ))
        }
    }

    /// Wear a path into the grass on both sides of a finished bridge, once.
    pub fn wear_paths(&mut self) {
        if self
            .cells
            .iter()
            .any(|c| matches!(c.surface, SurfaceTile::Path))
        {
            return;
        }
        let Some((near, far)) = self.bridge_ends() else {
            return;
        };
        // Straight off the bridge, then bending away from the river.
        let (near_steps, far_steps) = if near.y == far.y {
            (
                [(0, 0), (1, 0), (2, 0), (3, -1), (4, -1)],
                [(0, 0), (-1, 0), (-2, 0), (-3, 1)],
            )
        } else {
            (
                [(0, 0), (0, -1), (1, -2), (1, -3), (2, -4)],
                [(0, 0), (0, 1), (-1, 2), (-1, 3)],
            )
        };
        for (end, steps) in [(near, &near_steps[..]), (far, &far_steps[..])] {
            for &(dx, dy) in steps {
                let to = |a: u16, d: i32| u16::try_from(i32::from(a) + d).ok();
                let Some(p) = to(end.x, dx)
                    .zip(to(end.y, dy))
                    .map(|(x, y)| Pos::new(x, y))
                else {
                    break;
                };
                if !self.may_landscape(p) {
                    break;
                }
                if let Some(c) = self.cell_mut(p) {
                    c.surface = SurfaceTile::Path;
                }
            }
        }
    }

    /// Bare ground outdoors, on screen, that nothing is planned for.
    fn may_landscape(&self, p: Pos) -> bool {
        let (w, h) = self.active_bounds();
        self.is_open(p)
            && self.cell(p).map(|c| c.ground) != Some(GroundTile::Flowerbed)
            && p.x < w
            && (1..h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H)).contains(&p.y)
            && !self.zones.living.contains(p)
            && self.zones.hud.is_none_or(|hud| !hud.contains(p))
            && !self.ghosts.contains_key(&p)
    }

    /// Whether a bench fits here, off the path.
    pub fn bench_fits(&self, left: Pos) -> bool {
        (left.x..left.x.saturating_add(BENCH_WIDTH)).all(|x| {
            let p = Pos::new(x, left.y);
            self.may_landscape(p)
                && !matches!(self.cell(p).map(|c| c.surface), Some(SurfaceTile::Path))
        })
    }

    /// Whether there is a bench, or one is chalked out.
    pub fn has_bench_or_ghost(&self) -> bool {
        self.cells
            .iter()
            .any(|c| matches!(c.surface, SurfaceTile::Bench { .. }))
            || self
                .ghosts
                .values()
                .any(|g| matches!(g, GhostOp::BuildBench { .. }))
    }

    /// Places for a bench on the far side of the bridge, nearest to it first.
    pub fn bench_spots(&self) -> Vec<Pos> {
        let Some((_, far)) = self.bridge_ends() else {
            return Vec::new();
        };
        let (w, h) = (self.width, self.height);
        let far_bank = self.out_of_reach(false);
        let mut spots: Vec<(u16, Pos)> = (far.y.saturating_sub(4)..(far.y + 5).min(h))
            .flat_map(|y| {
                (far.x.saturating_sub(8)..(far.x + 5).min(w)).map(move |x| Pos::new(x, y))
            })
            .filter(|p| {
                let far_side =
                    (p.x..p.x + BENCH_WIDTH).all(|x| far_bank.contains(Pos::new(x, p.y)));
                // Room for her head above it.
                far_side
                    && self.bench_fits(*p)
                    && Pos::new(p.x + 1, p.y - 1).manhattan(far) > 0
                    && self.walkable(Pos::new(p.x + 1, p.y - 1))
            })
            .map(|p| (Pos::new(p.x + 2, p.y).manhattan(far), p))
            .collect();
        spots.sort_unstable();
        spots.into_iter().map(|(_, p)| p).collect()
    }

    /// Outdoors, on screen, and neither water nor somebody's machine.
    fn walkable(&self, p: Pos) -> bool {
        let (w, h) = self.active_bounds();
        p.x + 1 < w
            && p.y >= 1
            && p.y + 1 < h
            && !self.zones.living.contains(p)
            && self.zones.hud.is_none_or(|hud| !hud.contains(p))
            && matches!(
                self.cell(p).map(|c| c.surface),
                Some(
                    SurfaceTile::Empty
                        | SurfaceTile::Grass
                        | SurfaceTile::Path
                        | SurfaceTile::Bush
                        | SurfaceTile::Bench { .. }
                        | SurfaceTile::Flower { .. }
                )
            )
    }

    /// Place a bench (the caller takes the item).
    pub fn place_bench(&mut self, left: Pos, backing_item: ItemId) -> bool {
        if !self.bench_fits(left) {
            return false;
        }
        for part in 0..BENCH_WIDTH as u8 {
            if let Some(c) = self.cell_mut(Pos::new(left.x + u16::from(part), left.y)) {
                c.surface = SurfaceTile::Bench { part, backing_item };
            }
        }
        true
    }

    /// What Isako would be sitting on or under at `p`, if it is somewhere to sit.
    pub fn seat_at(&self, p: Pos) -> Option<Seat> {
        if !self.walkable(p) {
            return None;
        }
        let surface =
            |x: Option<u16>, y: u16| x.and_then(|x| self.cell(Pos::new(x, y)).map(|c| c.surface));
        if matches!(
            surface(Some(p.x), p.y + 1),
            Some(SurfaceTile::Bench { part: 1, .. })
        ) {
            return Some(Seat::Bench);
        }
        [p.x.checked_sub(1), Some(p.x + 2)]
            .into_iter()
            .find(|&x| matches!(surface(x, p.y), Some(SurfaceTile::Tree { stage: 2, .. })))
            .flatten()
            .map(|x| Seat::Tree(Pos::new(x, p.y)))
    }

    /// Everywhere Isako could sit down outdoors.
    pub fn seats(&self) -> impl Iterator<Item = (Pos, Seat)> + '_ {
        (1..self.height)
            .flat_map(|y| (0..self.width).map(move |x| Pos::new(x, y)))
            .filter_map(|p| self.seat_at(p).map(|seat| (p, seat)))
    }

    /// How many books Isako's shelf holds.
    pub fn shelf_space(&self, catalog: &Catalog) -> u32 {
        self.living_props
            .values()
            .map(|&p| u32::from(catalog.prop(p).books))
            .sum()
    }

    /// True if any tilled flowerbed tiles exist on the map.
    pub fn has_flowerbed(&self) -> bool {
        self.cells.iter().any(|c| c.ground == GroundTile::Flowerbed)
    }

    /// Lay out Isako's tilled flowerbed on the southwest side of the river (once the
    /// bridge is finished), beside her bench without blocking the bench, its seat, or
    /// the bridge path. Idempotent across resizes and existing saves.
    pub fn ensure_flowerbed(&mut self) {
        if self.has_flowerbed() {
            return;
        }
        let Some((_, far)) = self.bridge_ends() else {
            return;
        };
        let far_bank = self.out_of_reach(false);
        let (eff_w, eff_h) = self.active_bounds();
        let bottom = eff_h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H);

        // Locate existing bench (or reserve the first candidate spot so we never block it).
        let existing_bench = (1..bottom.min(self.height)).find_map(|y| {
            (0..eff_w.min(self.width)).find_map(|x| {
                let p = Pos::new(x, y);
                matches!(
                    self.cell(p).map(|c| c.surface),
                    Some(SurfaceTile::Bench { part: 0, .. })
                )
                .then_some(p)
            })
        });
        let reserved_bench = existing_bench.or_else(|| self.bench_spots().first().copied());
        let anchor = reserved_bench
            .map(|b| Pos::new(b.x.saturating_add(BENCH_WIDTH / 2), b.y))
            .unwrap_or(far);

        let is_reserved_bench = |p: Pos| {
            reserved_bench.is_some_and(|b| {
                (b.x..b.x.saturating_add(BENCH_WIDTH)).contains(&p.x)
                    && (b.y.saturating_sub(1)..=b.y).contains(&p.y)
            })
        };
        let tile_ok = |p: Pos| -> bool {
            far_bank.contains(p)
                && p != far
                && self.may_landscape(p)
                && !is_reserved_bench(p)
                && !matches!(
                    self.cell(p).map(|c| c.surface),
                    Some(SurfaceTile::Path | SurfaceTile::Bench { .. })
                )
        };

        // Try tidy rectangular plots nearest the bench first: 4×3 (12), 5×2 (10), 4×2 (8), 3×2 (6).
        let mut chosen: Vec<Pos> = Vec::new();
        for (bw, bh) in [(4u16, 3u16), (5, 2), (4, 2), (3, 2)] {
            let mut best: Option<(u16, Pos)> = None;
            for y in 1..bottom.saturating_sub(bh).saturating_add(1) {
                for x in 0..eff_w.saturating_sub(bw).saturating_add(1) {
                    let all_ok =
                        (0..bh).all(|dy| (0..bw).all(|dx| tile_ok(Pos::new(x + dx, y + dy))));
                    if !all_ok {
                        continue;
                    }
                    let center = Pos::new(x + bw / 2, y + bh / 2);
                    let dist = center.manhattan(anchor);
                    let origin = Pos::new(x, y);
                    if best.is_none_or(|(bd, bp)| (dist, origin) < (bd, bp)) {
                        best = Some((dist, origin));
                    }
                }
            }
            if let Some((_, origin)) = best {
                for dy in 0..bh {
                    for dx in 0..bw {
                        chosen.push(Pos::new(origin.x + dx, origin.y + dy));
                    }
                }
                break;
            }
        }

        // Compact-terminal fallback: grow a contiguous 4..=8-tile patch on the far bank.
        if chosen.is_empty() {
            let start = (1..bottom.min(self.height))
                .flat_map(|y| (0..eff_w.min(self.width)).map(move |x| Pos::new(x, y)))
                .filter(|&p| tile_ok(p))
                .min_by_key(|&p| (p.manhattan(anchor), p));
            if let Some(seed) = start {
                let mut queue = VecDeque::from([seed]);
                let mut seen = BTreeSet::from([seed]);
                while let Some(cur) = queue.pop_front() {
                    chosen.push(cur);
                    if chosen.len() >= 8 {
                        break;
                    }
                    for dir in Dir::ALL {
                        if let Some(nxt) = cur.step(dir, self.width, self.height)
                            && !seen.contains(&nxt)
                            && tile_ok(nxt)
                        {
                            seen.insert(nxt);
                            queue.push_back(nxt);
                        }
                    }
                }
                if chosen.len() < 4 {
                    return;
                }
            }
        }

        for p in chosen {
            if let Some(c) = self.cell_mut(p) {
                c.ground = GroundTile::Flowerbed;
                c.surface = SurfaceTile::Empty;
            }
        }
    }

    /// Summarize the riverside flowerbed's coverage, species diversity, stray escapes,
    /// overcrowding, and overall environmental beauty (`0..=100`).
    pub fn flowerbed_summary(&self) -> FlowerbedSummary {
        let mut summary = FlowerbedSummary::default();
        let mut growth_sum: u32 = 0;
        for c in &self.cells {
            if c.ground == GroundTile::Flowerbed {
                summary.bed_tiles = summary.bed_tiles.saturating_add(1);
                if let SurfaceTile::Flower { species, stage, .. } = c.surface {
                    summary.planted = summary.planted.saturating_add(1);
                    if stage >= 2 {
                        summary.blooming = summary.blooming.saturating_add(1);
                    }
                    growth_sum += u32::from(stage) + 1;
                    summary.by_species[species.index()] =
                        summary.by_species[species.index()].saturating_add(1);
                }
            } else if matches!(c.surface, SurfaceTile::Flower { .. }) {
                summary.strays = summary.strays.saturating_add(1);
            }
        }
        if summary.bed_tiles == 0 {
            return summary;
        }
        summary.species_count = summary.by_species.iter().filter(|&&n| n > 0).count() as u8;
        let max_sp = summary.by_species.iter().copied().max().unwrap_or(0);
        summary.overcrowded = summary.bed_tiles >= 4
            && u32::from(max_sp) * 100 > u32::from(summary.bed_tiles) * 55
            && max_sp >= 3;

        let growth_pts = (growth_sum * 50) / (u32::from(summary.bed_tiles) * 3);
        let diversity_pts = u32::from(summary.species_count) * 10;
        let neat_pts = if summary.strays == 0 && !summary.overcrowded && summary.planted > 0 {
            10
        } else {
            0
        };
        let penalty =
            u32::from(summary.strays).saturating_mul(4) + if summary.overcrowded { 12 } else { 0 };
        summary.beauty = (growth_pts + diversity_pts + neat_pts)
            .saturating_sub(penalty)
            .min(100);
        summary
    }

    /// Environmental beauty score (`0..=100`) of the riverside flowerbed.
    pub fn flowerbed_beauty(&self) -> u32 {
        self.flowerbed_summary().beauty
    }

    /// Environmental beauty score (`0..=100`) of Isako's Living Space based on
    /// installed props, wooden flooring coverage, and tidy arrangement.
    ///
    /// A messy room (bare dirt floor, piled-up/overlapping or misplaced furniture)
    /// scores low (`< 20`) so stepping inside does not soothe her beauty drive before
    /// she actually organises it.
    pub fn living_beauty(&self, catalog: &Catalog) -> u32 {
        let comfort: u32 = self
            .living_props
            .values()
            .map(|&p| u32::from(catalog.prop(p).comfort_pts))
            .sum();
        let prop_pts = (comfort * 45 / 40).min(45);
        let planked = self.living_planks.len() as u32;
        let total_floor = planked + self.unplanked_living_count() as u32;
        let plank_pts = (planked * 35).checked_div(total_floor).unwrap_or(0);
        let plank_pct = (planked * 100).checked_div(total_floor).unwrap_or(0);

        let invalid_props = self.invalid_living_prop_count(catalog) as u32;
        let ideal = self.ideal_living_layout(catalog);
        let misplaced_props = ideal
            .iter()
            .filter(|&(&slot, &target)| {
                self.living_prop_pos.get(&slot).copied() != Some(target)
                    && self.living_prop_pos.get(&slot).is_some_and(|&p| {
                        self.score_prop_pos(catalog, slot, p, Some(slot)).is_some()
                    })
            })
            .count() as u32;
        let order_pts = if self.living_props.is_empty()
            || invalid_props > 0
            || misplaced_props > 0
            || self.find_prop_to_rearrange(catalog).is_some()
        {
            0
        } else {
            20
        };

        let dirt_penalty = if total_floor > 0 && plank_pct < 50 {
            20
        } else if total_floor > 0 && plank_pct < 90 {
            10
        } else {
            0
        };
        let penalty =
            invalid_props.saturating_mul(25) + misplaced_props.saturating_mul(10) + dirt_penalty;
        (prop_pts + plank_pts + order_pts)
            .saturating_sub(penalty)
            .min(100)
    }

    /// Whether the straight grid segment between `a` and `b` crosses any river water
    /// or bridge tile (so standing on the factory bank never counts as beside the
    /// southwest flowerbed).
    fn line_hits_water(&self, a: Pos, b: Pos) -> bool {
        let mut x0 = i32::from(a.x);
        let mut y0 = i32::from(a.y);
        let x1 = i32::from(b.x);
        let y1 = i32::from(b.y);
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            if let Some(c) = self.cell(Pos::new(x0 as u16, y0 as u16))
                && matches!(c.surface, SurfaceTile::Water | SurfaceTile::Bridge { .. })
            {
                return true;
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
        false
    }

    /// True if `pos` is in or right beside the riverside flowerbed on the same bank
    /// (covering the bed itself and the riverside bench next to it).
    pub fn is_near_flowerbed(&self, pos: Pos) -> bool {
        if self.cell(pos).map(|c| c.ground) == Some(GroundTile::Flowerbed) {
            return true;
        }
        let x_lo = pos.x.saturating_sub(7);
        let x_hi = pos.x.saturating_add(7).min(self.width.saturating_sub(1));
        let y_lo = pos.y.saturating_sub(7).max(1);
        let y_hi = pos.y.saturating_add(7).min(self.height.saturating_sub(1));
        for y in y_lo..=y_hi {
            for x in x_lo..=x_hi {
                let b = Pos::new(x, y);
                if b.manhattan(pos) <= 7
                    && self.cell(b).map(|c| c.ground) == Some(GroundTile::Flowerbed)
                    && !self.line_hits_water(pos, b)
                {
                    return true;
                }
            }
        }
        false
    }

    /// Environmental beauty (`0..=100`) experienced by standing or sitting at `pos`.
    pub fn beauty_at(&self, catalog: &Catalog, pos: Pos) -> u32 {
        if self.zones.living.contains(pos) {
            self.living_beauty(catalog)
        } else if self.is_near_flowerbed(pos) {
            self.flowerbed_beauty()
        } else {
            0
        }
    }

    /// Next maintenance task needed in the reachable flowerbed, or `None` when the bed
    /// is in order (no escaped strays, no bare soil, and balanced variety).
    pub fn flowerbed_work(&self) -> Option<FlowerbedAction> {
        let cut_off = self.cut_off();
        let (eff_w, eff_h) = self.active_bounds();
        let bottom = eff_h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H);

        let mut strays: Vec<Pos> = Vec::new();
        let mut bed_empty: Vec<Pos> = Vec::new();
        let mut bed_flowers: Vec<(Pos, FlowerSpecies)> = Vec::new();
        let mut by_species = [0u16; 4];

        for y in 1..bottom.min(self.height) {
            for x in 0..eff_w.min(self.width) {
                let p = Pos::new(x, y);
                if cut_off.contains(p) {
                    continue;
                }
                let Some(c) = self.cell(p) else {
                    continue;
                };
                if c.ground == GroundTile::Flowerbed {
                    match c.surface {
                        SurfaceTile::Empty => bed_empty.push(p),
                        SurfaceTile::Flower { species, .. } => {
                            bed_flowers.push((p, species));
                            by_species[species.index()] += 1;
                        }
                        _ => {}
                    }
                } else if matches!(c.surface, SurfaceTile::Flower { .. }) {
                    strays.push(p);
                }
            }
        }

        let bed_total = bed_empty.len() + bed_flowers.len();
        if bed_total == 0 {
            return None;
        }

        // 1. Pull stray escaped flowers off the surrounding grass first.
        if let Some(&pos) = strays.first() {
            return Some(FlowerbedAction::Weed(pos));
        }

        // 2. Sow bare soil inside the bed, preferring the rarest/missing variety.
        if let Some(&pos) = bed_empty.first() {
            let offset = usize::from(pos.x.wrapping_add(pos.y)) % FlowerSpecies::ALL.len();
            let chosen = FlowerSpecies::ALL
                .into_iter()
                .enumerate()
                .min_by_key(|&(idx, sp)| {
                    (
                        by_species[sp.index()],
                        (idx + FlowerSpecies::ALL.len() - offset) % FlowerSpecies::ALL.len(),
                    )
                })
                .map_or(FlowerSpecies::Cosmos, |(_, sp)| sp);
            return Some(FlowerbedAction::Plant(pos, chosen));
        }

        // 3. Thin an overcrowded or dominant species when a variety has been crowded out.
        if bed_total >= 4 {
            let min_count = by_species.iter().copied().min().unwrap_or(0);
            let (max_idx, max_count) = by_species
                .iter()
                .copied()
                .enumerate()
                .max_by_key(|&(_, n)| n)
                .unwrap_or((0, 0));
            let missing_variety = min_count == 0 && max_count >= 2;
            let overcrowded = usize::from(max_count) * 100 > bed_total * 55 && max_count >= 3;
            if missing_variety || overcrowded {
                let dom = FlowerSpecies::ALL[max_idx];
                // Prefer thinning a bloom surrounded by same-species neighbours.
                let target = bed_flowers
                    .iter()
                    .filter(|&&(_, sp)| sp == dom)
                    .max_by_key(|&&(p, _)| {
                        let same_adj = Dir::ALL
                            .into_iter()
                            .filter(|&d| {
                                p.step(d, self.width, self.height).is_some_and(|q| {
                                    matches!(
                                        self.cell(q).map(|c| c.surface),
                                        Some(SurfaceTile::Flower { species, .. }) if species == dom
                                    )
                                })
                            })
                            .count();
                        (same_adj, p)
                    })
                    .map(|&(p, _)| p);
                if let Some(pos) = target {
                    return Some(FlowerbedAction::Thin(pos));
                }
            }
        }

        None
    }

    /// Sow 1 `flower_seed` at `pos` as `species` (caller deducts 1 `flower_seed` from
    /// worker inventory; consumed into `ledger.consumed_provisions` for exact conservation).
    pub fn plant_flower(&mut self, catalog: &Catalog, pos: Pos, species: FlowerSpecies) -> bool {
        let Some(c) = self.cell_mut(pos) else {
            return false;
        };
        if c.ground != GroundTile::Flowerbed || !matches!(c.surface, SurfaceTile::Empty) {
            return false;
        }
        c.surface = SurfaceTile::Flower {
            species,
            stage: 0,
            grow_ticks: 0,
        };
        *self
            .ledger
            .consumed_provisions
            .entry(catalog.flower_seed_item)
            .or_insert(0) += 1;
        true
    }

    /// Weed or thin a [`SurfaceTile::Flower`] at `pos`.
    pub fn weed_flower(&mut self, pos: Pos) -> bool {
        let Some(c) = self.cell_mut(pos) else {
            return false;
        };
        if !matches!(c.surface, SurfaceTile::Flower { .. }) {
            return false;
        }
        c.surface = if c.ground == GroundTile::Flowerbed {
            SurfaceTile::Empty
        } else {
            SurfaceTile::Grass
        };
        true
    }

    /// Advance flower growth (`0 -> 1 -> 2`) and slow deterministic spreading /
    /// outcompeting when unmaintained.
    pub fn step_flowers(&mut self) {
        // 1. Grow sprouts and buds smoothly toward full bloom.
        for c in &mut self.cells {
            if let SurfaceTile::Flower {
                stage, grow_ticks, ..
            } = &mut c.surface
                && *stage < 2
            {
                *grow_ticks = grow_ticks.saturating_add(1);
                if *grow_ticks >= FLOWER_STAGE_TICKS {
                    *grow_ticks = 0;
                    *stage += 1;
                }
            }
        }

        // 2. Periodically let mature flowers slowly spread and outcompete weaker neighbours.
        if !self.tick.is_multiple_of(FLOWER_ECOLOGY_INTERVAL) {
            return;
        }
        let (eff_w, eff_h) = self.active_bounds();
        let bottom = eff_h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H);
        let mut bed_tiles: Vec<Pos> = Vec::new();
        let mut mature: Vec<(Pos, FlowerSpecies)> = Vec::new();
        for y in 1..bottom.min(self.height) {
            for x in 0..eff_w.min(self.width) {
                let p = Pos::new(x, y);
                let Some(c) = self.cell(p) else {
                    continue;
                };
                if c.ground == GroundTile::Flowerbed {
                    bed_tiles.push(p);
                }
                if let SurfaceTile::Flower {
                    species, stage: 2, ..
                } = c.surface
                {
                    mature.push((p, species));
                }
            }
        }
        if bed_tiles.is_empty() || mature.is_empty() {
            return;
        }

        let near_bed = |q: Pos| bed_tiles.iter().any(|&b| b.manhattan(q) <= 2);

        for (p, sp) in mature {
            let h = flower_ecology_hash(p, self.tick, sp.index() as u64);
            if !h.is_multiple_of(sp.spread_period()) {
                continue;
            }
            let dir = Dir::ALL[((h / 97) % 4) as usize];
            let Some(q) = p.step(dir, self.width, self.height) else {
                continue;
            };
            if q.y < 1
                || q.y >= bottom
                || q.x >= eff_w
                || self.zones.living.contains(q)
                || self.zones.hud.is_some_and(|hud| hud.contains(q))
                || self.ghosts.contains_key(&q)
                || self.seat_at(q).is_some()
            {
                continue;
            }
            let Some(cell) = self.cell(q).copied() else {
                continue;
            };
            if cell.ground == GroundTile::Flowerbed && matches!(cell.surface, SurfaceTile::Empty) {
                if let Some(dst) = self.cell_mut(q) {
                    dst.surface = SurfaceTile::Flower {
                        species: sp,
                        stage: 0,
                        grow_ticks: 0,
                    };
                }
            } else if cell.ground != GroundTile::Flowerbed
                && matches!(
                    cell.surface,
                    SurfaceTile::Empty | SurfaceTile::Grass | SurfaceTile::Bush
                )
                && near_bed(q)
                && !self.line_hits_water(p, q)
            {
                let spill_ok = match sp {
                    FlowerSpecies::Daisy | FlowerSpecies::Cosmos => true,
                    FlowerSpecies::Marigold => (h / 13).is_multiple_of(2),
                    FlowerSpecies::Bellflower => (h / 13).is_multiple_of(4),
                };
                if spill_ok && let Some(dst) = self.cell_mut(q) {
                    dst.surface = SurfaceTile::Flower {
                        species: sp,
                        stage: 0,
                        grow_ticks: 0,
                    };
                }
            } else if let SurfaceTile::Flower { species: other, .. } = cell.surface
                && sp.vigor() > other.vigor()
                && (h / 29).is_multiple_of(3)
                && let Some(dst) = self.cell_mut(q)
            {
                dst.surface = SurfaceTile::Flower {
                    species: sp,
                    stage: 0,
                    grow_ticks: 0,
                };
            }
        }
    }

    /// Index into dense `cells` array.
    pub fn idx(&self, pos: Pos) -> Option<usize> {
        if pos.x < self.width && pos.y < self.height {
            Some(usize::from(pos.y) * usize::from(self.width) + usize::from(pos.x))
        } else {
            None
        }
    }

    /// Borrow cell at `pos`.
    pub fn cell(&self, pos: Pos) -> Option<&Cell> {
        self.idx(pos).and_then(|i| self.cells.get(i))
    }

    /// Mutably borrow cell at `pos`.
    pub fn cell_mut(&mut self, pos: Pos) -> Option<&mut Cell> {
        self.idx(pos).and_then(|i| self.cells.get_mut(i))
    }

    /// Push an ephemeral VFX or bark event (capped at 32 entries).
    pub fn push_fx(&mut self, pos: Pos, kind: FxKind, ttl: u8) {
        if self.fx_ring.len() >= 32 {
            self.fx_ring.remove(0);
        }
        self.fx_ring.push(FxEvent { pos, kind, ttl });
    }

    /// Emit a data-driven micro-bark from `catalog.barks`.
    pub fn emit_bark(&mut self, catalog: &Catalog, pos: Pos, event: BarkEvent) {
        if let Some(text) = catalog.pick_bark(event, self.tick) {
            self.push_fx(
                pos,
                FxKind::Bark {
                    event,
                    text: text.to_string(),
                },
                28,
            );
        }
    }

    /// Count active [`SurfaceTile::Tree`] tiles on the workshop grid.
    pub fn tree_count(&self) -> usize {
        self.cells
            .iter()
            .filter(|c| matches!(c.surface, SurfaceTile::Tree { .. }))
            .count()
    }

    /// Find any mature (`stage == 2`) [`SurfaceTile::Tree`] tile on the grid, other
    /// than the one Isako is sitting under.
    pub fn find_mature_tree(&self) -> Option<Pos> {
        let cut_off = self.cut_off();
        for y in 1..self.height {
            for x in 0..self.width {
                let p = Pos::new(x, y);
                if self.shade != Some(p)
                    && !cut_off.contains(p)
                    && matches!(
                        self.cell(p).map(|c| c.surface),
                        Some(SurfaceTile::Tree { stage: 2, .. })
                    )
                {
                    return Some(p);
                }
            }
        }
        None
    }

    /// Find an open planting cell anywhere along the grassy riverbank or `zones.grove`
    /// (spaced `dx >= 3 || dy >= 2` in `GridScale::Spacious` for `3×2` mature trees, and
    /// `dx >= 2 || dy >= 1` in `GridScale::Compact`), while reserving 1 open bank tile
    /// for swimming/bridge crossings and only picking inner-bank grass once a bridge exists.
    pub fn find_grove_plant_pos(&self) -> Option<Pos> {
        let (eff_w, eff_h) = self.active_bounds();
        let bottom = eff_h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H);
        let g = self.zones.grove;

        let mut existing_trees: Vec<Pos> = Vec::new();
        let mut row_water_left: Vec<Option<u16>> = vec![None; usize::from(eff_h)];
        let mut has_bridge = false;
        for y in 1..eff_h {
            for x in 0..eff_w {
                let p = Pos::new(x, y);
                match self.cell(p).map(|c| c.surface) {
                    Some(SurfaceTile::Tree { .. }) => existing_trees.push(p),
                    Some(SurfaceTile::Water) => {
                        let slot = &mut row_water_left[usize::from(y)];
                        *slot = Some(slot.map_or(x, |cur| cur.min(x)));
                    }
                    Some(SurfaceTile::Bridge { .. }) => has_bridge = true,
                    _ => {}
                }
            }
        }

        // Reserve 1 bank tile beside the bridge span / swim spot so Isako always has
        // clear access to step onto a bridge or wade in for a swim!
        let reserved_bank: Option<Pos> = self.find_swim_water_tile().and_then(|wp| {
            Dir::ALL
                .into_iter()
                .filter_map(|d| wp.step(d, eff_w, eff_h))
                .find(|&adj| {
                    matches!(
                        self.cell(adj).map(|c| c.surface),
                        Some(SurfaceTile::Grass | SurfaceTile::Empty)
                    ) && row_water_left[usize::from(adj.y)].is_none_or(|lx| adj.x >= lx)
                })
        });

        let spacing_ok = |p: Pos| -> bool {
            if self.scale == GridScale::Spacious {
                !existing_trees
                    .iter()
                    .any(|t| p.x.abs_diff(t.x) < 3 && p.y.abs_diff(t.y) < 2)
            } else {
                !existing_trees
                    .iter()
                    .any(|t| p.x.abs_diff(t.x) < 2 && p.y.abs_diff(t.y) < 1)
            }
        };

        let min_y = if self.scale == GridScale::Spacious {
            2
        } else {
            1
        };
        let min_x = if self.scale == GridScale::Spacious {
            1
        } else {
            0
        };
        let max_x = if self.scale == GridScale::Spacious {
            eff_w.saturating_sub(1)
        } else {
            eff_w
        };

        let cut_off = self.cut_off();
        // Leave room for a bench, and for her head above it.
        let bench = if self.has_bench_or_ghost() {
            None
        } else {
            self.bench_spots().first().copied()
        };
        let for_bench = |p: Pos| {
            bench.is_some_and(|b| {
                (b.x..b.x + BENCH_WIDTH).contains(&p.x) && (b.y - 1..=b.y).contains(&p.y)
            })
        };
        let is_legal_base = |p: Pos| -> bool {
            !cut_off.contains(p)
                && !for_bench(p)
                && self.cell(p).map(|c| c.ground) != Some(GroundTile::Flowerbed)
                && !matches!(
                    self.cell(p).map(|c| c.surface),
                    Some(SurfaceTile::Flower { .. })
                )
                && p.y >= min_y
                && p.y < bottom
                && p.x >= min_x
                && p.x < max_x
                && Some(p) != reserved_bank
                && !self.zones.living.contains(p)
                && self.zones.hud.is_none_or(|bl| !bl.contains(p))
                && !self.ghosts.contains_key(&p)
                && spacing_ok(p)
        };

        // Pass 1: Reachable outer-bank `Grass` along the entire meandering river
        // (and both banks once a Wooden Bridge spans the river!).
        for y in min_y..bottom {
            for x in min_x..max_x {
                let p = Pos::new(x, y);
                if !is_legal_base(p) {
                    continue;
                }
                if !matches!(self.cell(p).map(|c| c.surface), Some(SurfaceTile::Grass)) {
                    continue;
                }
                let on_inner_bank = row_water_left[usize::from(y)].is_some_and(|lx| x < lx);
                if on_inner_bank && !has_bridge {
                    continue;
                }
                return Some(p);
            }
        }

        // Pass 2: Any open `Empty | Grass` cell inside `zones.grove` along the riverbank.
        let y_hi = g.bottom().min(bottom);
        let x_hi = g.right().min(max_x);
        for y in g.y.max(min_y)..y_hi {
            for x in g.x.max(min_x)..x_hi {
                let p = Pos::new(x, y);
                if !is_legal_base(p) {
                    continue;
                }
                if matches!(
                    self.cell(p).map(|c| c.surface),
                    Some(SurfaceTile::Empty | SurfaceTile::Grass)
                ) {
                    return Some(p);
                }
            }
        }
        None
    }

    /// Plant a stage-0 sprout at `pos` (caller deducts `1× tree_seed`).
    pub fn plant_tree(&mut self, pos: Pos) -> bool {
        if pos.y == 0
            || self.zones.living.contains(pos)
            || self.zones.hud.is_some_and(|bl| bl.contains(pos))
        {
            return false;
        }
        let Some(c) = self.cell_mut(pos) else {
            return false;
        };
        if matches!(
            c.surface,
            SurfaceTile::Empty | SurfaceTile::Grass | SurfaceTile::Bush
        ) {
            c.surface = SurfaceTile::Tree {
                stage: 0,
                grow_ticks: 0,
            };
            true
        } else {
            false
        }
    }

    /// Harvest a mature (`stage == 2`) tree at `pos`, yielding `4 wood_log + 2 tree_seed`
    /// with exact conservation-ledger accounting (`recipe_in: 1 tree_seed`,
    /// `recipe_out: 4 wood_log + 2 tree_seed`).
    pub fn chop_mature_tree(&mut self, catalog: &Catalog, pos: Pos) -> Option<Vec<(ItemId, u32)>> {
        let c = self.cell_mut(pos)?;
        if !matches!(c.surface, SurfaceTile::Tree { stage: 2, .. }) {
            return None;
        }
        c.surface = SurfaceTile::Empty;
        *self
            .ledger
            .recipe_in
            .entry(catalog.tree_seed_item)
            .or_insert(0) += 1;
        *self
            .ledger
            .recipe_out
            .entry(catalog.wood_log_item)
            .or_insert(0) += 4;
        *self
            .ledger
            .recipe_out
            .entry(catalog.tree_seed_item)
            .or_insert(0) += 2;
        Some(vec![
            (catalog.wood_log_item, 4),
            (catalog.tree_seed_item, 2),
        ])
    }

    /// Count active [`SurfaceTile::FloorPile`] tiles on the workshop grid.
    pub fn floor_pile_count(&self) -> usize {
        self.cells
            .iter()
            .filter(|c| matches!(c.surface, SurfaceTile::FloorPile { .. }))
            .count()
    }

    /// Deposit up to `qty` units of `item` into a [`SurfaceTile::FloorPile`] at `pos`
    /// (topping up an existing same-item pile up to `FLOOR_PILE_CAP`, or creating a
    /// new pile on an empty tile if `< MAX_FLOOR_PILES`). Returns actual deposited count.
    pub fn drop_floor_pile(&mut self, pos: Pos, item: ItemId, qty: u32) -> u32 {
        if qty == 0 || pos.y == 0 || self.zones.living.contains(pos) {
            return 0;
        }
        if self.zones.hud.is_some_and(|bl| bl.contains(pos)) {
            return 0;
        }
        let may_start_pile =
            self.floor_pile_count() < MAX_FLOOR_PILES || self.coal_heap == Some(pos);
        let Some(c) = self.cell_mut(pos) else {
            return 0;
        };
        match &mut c.surface {
            SurfaceTile::FloorPile {
                item: existing,
                count,
            } if *existing == item && *count < FLOOR_PILE_CAP => {
                let add = qty.min(FLOOR_PILE_CAP - *count);
                *count += add;
                add
            }
            SurfaceTile::Empty | SurfaceTile::Grass | SurfaceTile::Bush if may_start_pile => {
                let add = qty.min(FLOOR_PILE_CAP);
                c.surface = SurfaceTile::FloorPile { item, count: add };
                add
            }
            _ => 0,
        }
    }

    /// Withdraw up to `want` units of `item` from a [`SurfaceTile::FloorPile`] at `pos`.
    /// Converts the tile back to [`SurfaceTile::Empty`] when emptied.
    pub fn take_floor_pile(&mut self, pos: Pos, item: ItemId, want: u32) -> u32 {
        if want == 0 {
            return 0;
        }
        let Some(c) = self.cell_mut(pos) else {
            return 0;
        };
        if let SurfaceTile::FloorPile {
            item: existing,
            count,
        } = &mut c.surface
            && *existing == item
            && *count > 0
        {
            let take = (*count).min(want);
            *count -= take;
            if *count == 0 {
                c.surface = SurfaceTile::Empty;
            }
            return take;
        }
        0
    }

    /// Find any [`SurfaceTile::FloorPile`] holding `item`, returning `(pos, count)`.
    pub fn find_floor_pile_for_item(&self, item: ItemId) -> Option<(Pos, u32)> {
        self.floor_piles()
            .find(|&(_, it, _)| it == item)
            .map(|(p, _, count)| (p, count))
    }

    /// Every [`SurfaceTile::FloorPile`] as `(pos, item, count)`, top to bottom.
    pub fn floor_piles(&self) -> impl Iterator<Item = (Pos, ItemId, u32)> + '_ {
        let cut_off = self.cut_off();
        (1..self.height)
            .flat_map(move |y| (0..self.width).map(move |x| Pos::new(x, y)))
            .filter_map(move |p| match self.cell(p)?.surface {
                SurfaceTile::FloorPile { item, count } if count > 0 && !cut_off.contains(p) => {
                    Some((p, item, count))
                }
                _ => None,
            })
    }

    /// Floor piles that should be tidied away: all but the coal heap.
    pub fn litter(&self) -> impl Iterator<Item = (Pos, ItemId, u32)> + '_ {
        self.floor_piles()
            .filter(|&(p, _, _)| self.coal_heap != Some(p))
    }

    /// Where the coal heap is, or should go: on open floor by the chat, as near the
    /// rows Isako mines as possible. It only moves if something else takes its place.
    pub fn coal_heap_spot(&self, coal: ItemId) -> Option<Pos> {
        let usable = |p: Pos| match self.cell(p).map(|c| c.surface) {
            Some(SurfaceTile::Empty | SurfaceTile::Grass) => !self.ghosts.contains_key(&p),
            Some(SurfaceTile::FloorPile { item, .. }) => item == coal,
            _ => false,
        };
        let cut_off = self.cut_off();
        let usable = |p: Pos| usable(p) && !cut_off.contains(p);
        if let Some(p) = self.coal_heap.filter(|&p| usable(p)) {
            return Some(p);
        }
        let (w, h) = self.active_bounds();
        let seam = Pos::new(1, (h / 6).max(1));
        (1..h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H))
            .flat_map(|y| (0..(w / 6).max(3)).map(move |x| Pos::new(x, y)))
            .filter(|&p| {
                usable(p)
                    && !self.zones.living.contains(p)
                    && !self.zones.hud.is_some_and(|hud| hud.contains(p))
            })
            .min_by_key(|&p| (p.manhattan(seam), p))
    }

    /// Choose a tidy open floor tile (or existing same-item pile with headroom)
    /// near `near` for stashing excess ore when no StorageCrate has space.
    pub fn find_drop_pos_for_pile(&self, near: Pos, item: ItemId) -> Option<Pos> {
        let cut_off = self.cut_off();
        let mut best_existing: Option<(u16, Pos)> = None;
        let mut pile_count = 0usize;
        for y in 1..self.height {
            for x in 0..self.width {
                let p = Pos::new(x, y);
                if let Some(SurfaceTile::FloorPile { item: it, count }) =
                    self.cell(p).map(|c| c.surface)
                {
                    pile_count += 1;
                    if it == item && count < FLOOR_PILE_CAP && !cut_off.contains(p) {
                        let d = p.manhattan(near);
                        if best_existing.is_none_or(|(bd, _)| d < bd) {
                            best_existing = Some((d, p));
                        }
                    }
                }
            }
        }
        if let Some((_, p)) = best_existing {
            return Some(p);
        }
        if pile_count >= MAX_FLOOR_PILES {
            return None;
        }
        let (eff_w, eff_h) = self.active_bounds();
        let mut best: Option<(u16, Pos)> = None;
        let y_lo = self.zones.production.y.max(1);
        let y_hi = eff_h
            .saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H)
            .max(y_lo.saturating_add(1))
            .min(eff_h);
        for y in y_lo..y_hi {
            for x in 1..eff_w.saturating_sub(1) {
                let p = Pos::new(x, y);
                if cut_off.contains(p)
                    || self.zones.living.contains(p)
                    || self.zones.grove.contains(p)
                    || self.zones.hud.is_some_and(|bl| bl.contains(p))
                    || self.ghosts.contains_key(&p)
                {
                    continue;
                }
                if !matches!(
                    self.cell(p).map(|c| c.surface),
                    Some(SurfaceTile::Empty | SurfaceTile::Grass)
                ) {
                    continue;
                }
                let near_machine = Dir::ALL.iter().any(|&d| {
                    p.step(d, self.width, self.height)
                        .and_then(|np| self.cell(np))
                        .is_some_and(|c| matches!(c.surface, SurfaceTile::MachinePart { .. }))
                });
                if near_machine {
                    continue;
                }
                let d = p.manhattan(near);
                if best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, p));
                }
            }
        }
        best.map(|(_, p)| p)
    }

    /// Record a completed construction in `recent_builds` (capped at 8 entries).
    /// When `coalesce == true` (belts/shafts/tunnels/splitters), consecutive
    /// identical entries increment `count` instead of scrolling machines out.
    pub fn record_build(&mut self, name: impl Into<String>, coalesce: bool) {
        let name = name.into();
        if coalesce
            && let Some(last) = self.recent_builds.back_mut()
            && last.name == name
        {
            last.count = last.count.saturating_add(1);
            last.tick = self.tick;
            return;
        }
        if self.recent_builds.len() >= 8 {
            self.recent_builds.pop_front();
        }
        self.recent_builds.push_back(BuildLogEntry {
            name,
            count: 1,
            tick: self.tick,
        });
    }

    /// Safely switch `self.scale` when the workshop still only contains the
    /// starter `alcove_workbench` (re-stamping its footprint cleanly so
    /// `SurfaceTile::MachinePart` cells always match `effective_size(self.scale)`).
    pub fn try_switch_scale_if_empty(&mut self, catalog: &Catalog, new_scale: GridScale) {
        if self.scale == new_scale {
            return;
        }
        let wb_kind = catalog.starter_kit.workbench_machine;
        let only_workbench = self.machines.values().all(|m| m.kind == wb_kind)
            && self.ghosts.is_empty()
            && self.kinetic_ghosts.is_empty();
        if !only_workbench {
            return;
        }
        // Clear old workbench cells using the previous scale before switching.
        let old_sz = catalog.machine(wb_kind).effective_size(self.scale);
        if let Some((wb_uid, old_pos)) = self
            .machines
            .values()
            .find(|m| m.kind == wb_kind)
            .map(|m| (m.uid, m.pos))
        {
            for dy in 0..u16::from(old_sz.1) {
                for dx in 0..u16::from(old_sz.0) {
                    let p = Pos::new(old_pos.x + dx, old_pos.y + dy);
                    if let Some(c) = self.cell_mut(p)
                        && matches!(
                            c.surface,
                            SurfaceTile::MachinePart { machine_uid, .. } if machine_uid == wb_uid
                        )
                    {
                        c.surface = SurfaceTile::Empty;
                    }
                }
            }
            self.scale = new_scale;
            let new_sz = catalog.machine(wb_kind).effective_size(self.scale);
            let fw = u16::from(new_sz.0);
            let fh = u16::from(new_sz.1);
            let l = self.zones.living;
            let max_x = l.right().saturating_sub(fw + 1).max(l.x);
            let max_y = l.bottom().saturating_sub(fh + 1).max(l.y);
            let new_pos = Pos::new((l.x + 1).min(max_x), (l.y + 1).min(max_y));
            if new_pos.x + fw <= self.width && new_pos.y + fh <= self.height {
                for dy in 0..new_sz.1 {
                    for dx in 0..new_sz.0 {
                        let p = Pos::new(new_pos.x + u16::from(dx), new_pos.y + u16::from(dy));
                        if let Some(c) = self.cell_mut(p) {
                            c.surface = SurfaceTile::MachinePart {
                                machine_uid: wb_uid,
                                rel_x: dx,
                                rel_y: dy,
                            };
                        }
                    }
                }
                if let Some(wb) = self.machines.get_mut(&wb_uid) {
                    wb.pos = new_pos;
                }
            }
        } else {
            self.scale = new_scale;
        }
    }

    /// Effective active layout bounds clamped to the live viewport so zones,
    /// Living Space, `Recent` box, and new placements never oscillate between
    /// `world.width` and `world.viewport`.
    pub fn active_bounds(&self) -> (u16, u16) {
        let vw = if self.viewport.0 > 0 {
            self.viewport.0
        } else {
            self.width
        };
        let vh = if self.viewport.1 > 0 {
            self.viewport.1
        } else {
            self.height
        };
        (vw.min(self.width), vh.min(self.height))
    }

    /// Check if `pos` is a legal footprint placement for machine `kind` (surface free,
    /// below header row 0, and outside the bottom-right `Recent` box).
    pub fn can_place_machine(&self, catalog: &Catalog, kind: MachineId, pos: Pos) -> bool {
        let sz = catalog.machine(kind).effective_size(self.scale);
        let fw = u16::from(sz.0);
        let fh = u16::from(sz.1);
        if pos.y == 0
            || pos.x.saturating_add(fw) > self.width
            || pos.y.saturating_add(fh) > self.height
        {
            return false;
        }
        for dy in 0..fh {
            for dx in 0..fw {
                let p = Pos::new(pos.x + dx, pos.y + dy);
                if self.zones.hud.is_some_and(|bl| bl.contains(p)) {
                    return false;
                }
                if !self.is_open(p) {
                    return false;
                }
            }
        }
        true
    }

    /// Place a machine onto the grid (caller handles 1:1 inventory deduction).
    pub fn place_machine_raw(
        &mut self,
        catalog: &Catalog,
        kind: MachineId,
        pos: Pos,
        recipe: Option<RecipeId>,
        target_ore: Option<ItemId>,
    ) -> Option<u32> {
        if !self.can_place_machine(catalog, kind, pos) {
            return None;
        }
        let def = catalog.machine(kind);
        let sz = def.effective_size(self.scale);
        let uid = self.next_machine_uid;
        self.next_machine_uid = self.next_machine_uid.saturating_add(1);
        let is_kinetic =
            def.power_draw_su > 0 || matches!(def.behavior, MachineBehavior::Generator { .. });

        for dy in 0..sz.1 {
            for dx in 0..sz.0 {
                let p = Pos::new(pos.x + u16::from(dx), pos.y + u16::from(dy));
                if let Some(c) = self.cell_mut(p) {
                    c.surface = SurfaceTile::MachinePart {
                        machine_uid: uid,
                        rel_x: dx,
                        rel_y: dy,
                    };
                    if matches!(c.ground, GroundTile::Wildflower | GroundTile::Reed) {
                        c.ground = GroundTile::Dirt;
                    }
                    if is_kinetic && matches!(c.kinetic, KineticTile::None) {
                        c.kinetic = KineticTile::MachineDrive { machine_uid: uid };
                    }
                }
            }
        }
        self.machines.insert(
            uid,
            MachineInstance {
                uid,
                kind,
                pos,
                recipe,
                target_ore,
                inputs: BTreeMap::new(),
                outputs: BTreeMap::new(),
                fuel_item: None,
                fuel_qty: 0,
                fuel_ticks_left: 0,
                active_craft: None,
                disabled: false,
                network_id: 0,
                miner_cooldown: 0,
                starved_ticks: 0,
                blocked_ticks: 0,
            },
        );
        Some(uid)
    }

    /// Remove a placed machine (refusing starter `alcove_workbench`) and return
    /// all conserved items (`1× machine_item` + buffers + fuel + held craft inputs).
    pub fn remove_machine_raw(
        &mut self,
        catalog: &Catalog,
        uid: u32,
    ) -> Option<Vec<(ItemId, u32)>> {
        let m = self.machines.get(&uid)?;
        if m.kind == catalog.starter_kit.workbench_machine {
            return None;
        }
        let m = self.machines.remove(&uid)?;
        let def = catalog.machine(m.kind);
        let sz = def.effective_size(self.scale);
        for dy in 0..sz.1 {
            for dx in 0..sz.0 {
                let p = Pos::new(m.pos.x + u16::from(dx), m.pos.y + u16::from(dy));
                if let Some(c) = self.cell_mut(p) {
                    c.surface = SurfaceTile::Empty;
                    if matches!(c.kinetic, KineticTile::MachineDrive { machine_uid } if machine_uid == uid)
                    {
                        c.kinetic = KineticTile::None;
                    }
                }
            }
        }
        let mut refund = Vec::new();
        refund.push((def.item, 1));
        for (id, qty) in m.inputs {
            if qty > 0 {
                refund.push((id, qty));
            }
        }
        for (id, qty) in m.outputs {
            if qty > 0 {
                refund.push((id, qty));
            }
        }
        if let Some(fuel_id) = m.fuel_item
            && m.fuel_qty > 0
        {
            refund.push((fuel_id, m.fuel_qty));
        }
        if let Some(craft) = m.active_craft {
            for (id, qty) in craft.held_inputs {
                if qty > 0 {
                    refund.push((id, qty));
                }
            }
        }
        Some(refund)
    }

    /// Remove a surface logistics/pile/tree tile at `pos` and return its conserved items.
    pub fn remove_surface_tile_raw(&mut self, catalog: &Catalog, pos: Pos) -> Vec<(ItemId, u32)> {
        let Some(c) = self.cell_mut(pos) else {
            return Vec::new();
        };
        let mut refund = Vec::new();
        match c.surface {
            SurfaceTile::Belt {
                backing_item, item, ..
            }
            | SurfaceTile::Splitter {
                backing_item, item, ..
            }
            | SurfaceTile::Tunnel {
                backing_item, item, ..
            } => {
                refund.push((backing_item, 1));
                if let Some((it, _)) = item {
                    refund.push((it, 1));
                }
                c.surface = SurfaceTile::Empty;
            }
            SurfaceTile::FloorPile { item, count } => {
                if count > 0 {
                    refund.push((item, count));
                }
                c.surface = SurfaceTile::Empty;
            }
            SurfaceTile::Tree { .. } => {
                refund.push((catalog.tree_seed_item, 1));
                c.surface = SurfaceTile::Empty;
            }
            SurfaceTile::Rock { boulder } => {
                c.surface = SurfaceTile::Empty;
                let stone_qty = if boulder { 8 } else { 3 };
                refund.push((catalog.stone_item, stone_qty));
                *self.ledger.mined.entry(catalog.stone_item).or_insert(0) += u64::from(stone_qty);
                if boulder && let Some(iron) = catalog.item_id("iron_ore") {
                    refund.push((iron, 2));
                    *self.ledger.mined.entry(iron).or_insert(0) += 2;
                }
            }
            SurfaceTile::Bridge { backing_item } => {
                refund.push((backing_item, 1));
                c.surface = SurfaceTile::Water;
            }
            SurfaceTile::Bench { part, backing_item } => {
                refund.push((backing_item, 1));
                let left = pos.x.saturating_sub(u16::from(part));
                for x in left..left + BENCH_WIDTH {
                    if let Some(c) = self.cell_mut(Pos::new(x, pos.y))
                        && matches!(c.surface, SurfaceTile::Bench { .. })
                    {
                        c.surface = SurfaceTile::Grass;
                    }
                }
            }
            SurfaceTile::Grass
            | SurfaceTile::Path
            | SurfaceTile::Bush
            | SurfaceTile::Flower { .. } => {
                c.surface = SurfaceTile::Empty;
            }
            SurfaceTile::Empty
            | SurfaceTile::MachinePart { .. }
            | SurfaceTile::Water
            | SurfaceTile::Pond { .. } => {}
        }
        refund
    }

    /// Check whether a machine's port at `(port_cell, dir, io)` is connected to
    /// a live belt/tunnel/splitter/storage tile (automatic gofer-to-belt handoff!).
    pub fn port_is_belted(&self, port_cell: Pos, dir: Dir, io: PortIo) -> bool {
        let Some(adj) = port_cell.step(dir, self.width, self.height) else {
            return false;
        };
        let Some(cell) = self.cell(adj) else {
            return false;
        };
        match cell.surface {
            SurfaceTile::Belt { dir: bdir, .. }
            | SurfaceTile::Splitter { dir: bdir, .. }
            | SurfaceTile::Tunnel { dir: bdir, .. } => match io {
                PortIo::In => bdir == dir.opposite(),
                PortIo::Out => bdir != dir.opposite(),
                PortIo::Bidir => true,
            },
            SurfaceTile::MachinePart { .. } => true,
            SurfaceTile::Empty
            | SurfaceTile::FloorPile { .. }
            | SurfaceTile::Tree { .. }
            | SurfaceTile::Rock { .. }
            | SurfaceTile::Water
            | SurfaceTile::Pond { .. }
            | SurfaceTile::Bush
            | SurfaceTile::Grass
            | SurfaceTile::Path
            | SurfaceTile::Bench { .. }
            | SurfaceTile::Bridge { .. }
            | SurfaceTile::Flower { .. } => false,
        }
    }

    /// Recompute connected kinetic networks via union-find over `KineticTile`s.
    pub fn recompute_kinetics(&mut self, catalog: &Catalog) {
        let n = self.cells.len();
        let mut parent: Vec<usize> = (0..n).collect();

        fn find(parent: &mut [usize], mut x: usize) -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        }
        fn union(parent: &mut [usize], a: usize, b: usize) {
            let ra = find(parent, a);
            let rb = find(parent, b);
            if ra != rb {
                parent[ra] = rb;
            }
        }

        let w = self.width;
        let h = self.height;
        for y in 0..h {
            for x in 0..w {
                let p = Pos::new(x, y);
                let Some(idx) = self.idx(p) else { continue };
                if matches!(self.cells[idx].kinetic, KineticTile::None) {
                    continue;
                }
                for dir in [Dir::East, Dir::South] {
                    if let Some(np) = p.step(dir, w, h)
                        && let Some(nidx) = self.idx(np)
                        && !matches!(self.cells[nidx].kinetic, KineticTile::None)
                    {
                        union(&mut parent, idx, nidx);
                    }
                }
            }
        }

        // Map root -> compact network index.
        let mut root_to_net: FxHashMap<usize, u16> = FxHashMap::default();
        let mut nets: Vec<KineticNetworkInfo> = Vec::new();
        let mut machine_roots: Vec<(u32, usize)> = Vec::new();

        for (&uid, m) in &self.machines {
            let def = catalog.machine(m.kind);
            let is_kinetic =
                def.power_draw_su > 0 || matches!(def.behavior, MachineBehavior::Generator { .. });
            if !is_kinetic {
                continue;
            }
            if let Some(idx) = self.idx(m.pos) {
                let root = find(&mut parent, idx);
                let net_id = *root_to_net.entry(root).or_insert_with(|| {
                    let id = nets.len() as u16;
                    nets.push(KineticNetworkInfo::default());
                    id
                });
                machine_roots.push((uid, usize::from(net_id)));

                let net = &mut nets[usize::from(net_id)];
                if !m.disabled {
                    net.demand_su = net.demand_su.saturating_add(def.power_draw_su);
                    if let MachineBehavior::Generator {
                        supply_su,
                        rpm_tier,
                        fueled,
                    } = def.behavior
                    {
                        let running = !fueled || m.fuel_ticks_left > 0 || m.fuel_qty > 0;
                        if running {
                            net.supply_su = net.supply_su.saturating_add(supply_su);
                            net.rpm_tier = net.rpm_tier.max(rpm_tier);
                        }
                    }
                }
            }
        }

        for net in &mut nets {
            if net.demand_su > net.supply_su {
                net.overstressed = true;
                net.rpm_tier = 0;
            }
        }

        for (uid, net_id) in machine_roots {
            if let Some(m) = self.machines.get_mut(&uid) {
                m.network_id = net_id as u16;
            }
        }
        self.networks = nets;
    }

    /// Advance all machines (fuel burn, crafting, belt I/O) and backpressure belts.
    pub fn step_machines_and_belts(&mut self, catalog: &Catalog) {
        self.recompute_kinetics(catalog);

        // 0. Advance Timber Grove tree growth (`0 -> 1 -> 2` over 120 ticks = 30s).
        for c in &mut self.cells {
            if let SurfaceTile::Tree { stage, grow_ticks } = &mut c.surface
                && *stage < 2
            {
                *grow_ticks = grow_ticks.saturating_add(1);
                if *grow_ticks >= TREE_STAGE_TICKS {
                    *grow_ticks = 0;
                    *stage += 1;
                }
            }
        }

        // 0a. Advance flowerbed growth and slow spreading / outcompeting ecology.
        self.step_flowers();

        // 0b. Powered Mechanical Saws passively harvest & replant mature grove trees,
        //     feeding harvested logs straight into their own input hopper so they saw planks!
        if self.tick.is_multiple_of(20) {
            let saw_uids: Vec<u32> = self
                .machines
                .values()
                .filter(|m| {
                    !m.disabled
                        && matches!(
                            catalog.machine(m.kind).behavior,
                            MachineBehavior::Processor { craft_tag, .. } if craft_tag == catalog.saw_tag
                        )
                        && self
                            .networks
                            .get(usize::from(m.network_id))
                            .is_some_and(|n| !n.overstressed && n.rpm_tier > 0)
                })
                .map(|m| m.uid)
                .collect();
            for uid in saw_uids {
                // Pull any previously harvested logs sitting in `outputs` into `inputs`
                // so existing workshops never stay self-jammed on raw logs.
                if let Some(m) = self.machines.get_mut(&uid)
                    && m.accepts_input(catalog, catalog.wood_log_item)
                {
                    let log_id = catalog.wood_log_item;
                    let avail = m.outputs.get(&log_id).copied().unwrap_or(0);
                    let cur_in = m.inputs.get(&log_id).copied().unwrap_or(0);
                    let move_qty = avail.min(8u32.saturating_sub(cur_in));
                    if move_qty > 0 {
                        if let Some(slot) = m.outputs.get_mut(&log_id) {
                            *slot -= move_qty;
                            if *slot == 0 {
                                m.outputs.remove(&log_id);
                            }
                        }
                        *m.inputs.entry(log_id).or_insert(0) += move_qty;
                    }
                }
                let has_room = self.machines.get(&uid).is_some_and(|m| {
                    m.accepts_input(catalog, catalog.wood_log_item)
                        || m.outputs.values().copied().sum::<u32>() < 24
                });
                if !has_room {
                    continue;
                }
                if let Some(tree_pos) = self.find_mature_tree()
                    && let Some(yield_items) = self.chop_mature_tree(catalog, tree_pos)
                {
                    // Immediately replant in-place using 1 of the 2 yielded seeds!
                    let replanted = self.plant_tree(tree_pos);
                    if let Some(m) = self.machines.get_mut(&uid) {
                        for (id, qty) in yield_items {
                            let add = if replanted && id == catalog.tree_seed_item {
                                qty.saturating_sub(1)
                            } else {
                                qty
                            };
                            if add > 0 {
                                if id == catalog.wood_log_item && m.accepts_input(catalog, id) {
                                    let cur_in = m.inputs.get(&id).copied().unwrap_or(0);
                                    let to_in = add.min(8u32.saturating_sub(cur_in));
                                    if to_in > 0 {
                                        *m.inputs.entry(id).or_insert(0) += to_in;
                                    }
                                    let rem = add - to_in;
                                    if rem > 0 {
                                        *m.outputs.entry(id).or_insert(0) += rem;
                                    }
                                } else {
                                    *m.outputs.entry(id).or_insert(0) += add;
                                }
                            }
                        }
                    }
                    self.push_fx(tree_pos, FxKind::CompileFlash, 2);
                }
            }
        }

        // 1. Step machines (fuel burn & recipe progress).
        let uids: Vec<u32> = self.machines.keys().copied().collect();
        for uid in uids {
            let Some(kind) = self.machines.get(&uid).map(|m| m.kind) else {
                continue;
            };
            let def = catalog.machine(kind);
            let net = self
                .machines
                .get(&uid)
                .and_then(|m| self.networks.get(usize::from(m.network_id)).copied())
                .unwrap_or_default();

            match def.behavior {
                MachineBehavior::Generator { fueled: true, .. } => {
                    if let Some(m) = self.machines.get_mut(&uid)
                        && !m.disabled
                        && net.demand_su > 0
                    {
                        if m.fuel_ticks_left > 0 {
                            m.fuel_ticks_left -= 1;
                        } else if m.fuel_qty > 0
                            && let Some(fid) = m.fuel_item
                        {
                            m.fuel_qty -= 1;
                            m.fuel_ticks_left = catalog.item(fid).fuel_ticks.saturating_sub(1);
                            *self.ledger.recipe_in.entry(fid).or_insert(0) += 1;
                        }
                    }
                }
                MachineBehavior::Processor { speed_q8, .. } => {
                    let powered = def.power_draw_su == 0
                        || (!net.overstressed
                            && net.rpm_tier > 0
                            && net.supply_su >= def.power_draw_su);
                    if !powered {
                        continue;
                    }
                    let rpm_mult = if def.power_draw_su == 0 {
                        1u32
                    } else {
                        u32::from(net.rpm_tier.max(1))
                    };
                    let step_q8 = u32::from(speed_q8).saturating_mul(rpm_mult);

                    struct CompletedCraft {
                        ins: Vec<(ItemId, u32)>,
                        outs: Vec<(ItemId, u32)>,
                    }
                    let mut completed: Option<CompletedCraft> = None;
                    let mut burned_fuel: Option<ItemId> = None;

                    if let Some(m) = self.machines.get_mut(&uid) {
                        if m.disabled {
                            continue;
                        }
                        // Start a craft if idle and inputs + output headroom + fuel allow.
                        if m.active_craft.is_none()
                            && let Some(rid) = m.recipe
                        {
                            let r = catalog.recipe(rid);
                            let out_room = r.outputs.iter().all(|&(oid, oq)| {
                                m.outputs.get(&oid).copied().unwrap_or(0)
                                    <= oq.saturating_mul(4).max(8)
                            });
                            let has_in = r
                                .inputs
                                .iter()
                                .all(|&(iid, iq)| m.inputs.get(&iid).copied().unwrap_or(0) >= iq);
                            let has_fuel = !def.fuel_tag || m.fuel_ticks_left > 0 || m.fuel_qty > 0;
                            if !out_room {
                                m.blocked_ticks = m.blocked_ticks.saturating_add(1);
                            } else if !has_in || !has_fuel {
                                m.starved_ticks = m.starved_ticks.saturating_add(1);
                            } else {
                                m.blocked_ticks = 0;
                                m.starved_ticks = 0;
                                let mut held = Vec::with_capacity(r.inputs.len());
                                for &(iid, iq) in &r.inputs {
                                    if let Some(slot) = m.inputs.get_mut(&iid) {
                                        *slot = slot.saturating_sub(iq);
                                    }
                                    held.push((iid, iq));
                                }
                                m.active_craft = Some(ActiveCraft {
                                    recipe: rid,
                                    held_inputs: held,
                                    remaining_q8: u32::from(r.machine_ticks) << 8,
                                });
                            }
                        }

                        // Advance active craft.
                        if m.active_craft.is_some() {
                            let fuel_ok = if def.fuel_tag {
                                if m.fuel_ticks_left > 0 {
                                    m.fuel_ticks_left -= 1;
                                    true
                                } else if m.fuel_qty > 0
                                    && let Some(fid) = m.fuel_item
                                {
                                    m.fuel_qty -= 1;
                                    m.fuel_ticks_left =
                                        catalog.item(fid).fuel_ticks.saturating_sub(1);
                                    burned_fuel = Some(fid);
                                    true
                                } else {
                                    m.starved_ticks = m.starved_ticks.saturating_add(1);
                                    false
                                }
                            } else {
                                true
                            };
                            if fuel_ok && let Some(ac) = m.active_craft.as_mut() {
                                ac.remaining_q8 = ac.remaining_q8.saturating_sub(step_q8);
                                if ac.remaining_q8 == 0
                                    && let Some(done) = m.active_craft.take()
                                {
                                    let r = catalog.recipe(done.recipe);
                                    for &(oid, oq) in &r.outputs {
                                        *m.outputs.entry(oid).or_insert(0) += oq;
                                    }
                                    completed = Some(CompletedCraft {
                                        ins: done.held_inputs,
                                        outs: r.outputs.clone(),
                                    });
                                }
                            }
                        }
                    }

                    if let Some(fid) = burned_fuel {
                        *self.ledger.recipe_in.entry(fid).or_insert(0) += 1;
                    }
                    if let Some(done) = completed {
                        for (id, qty) in done.ins {
                            *self.ledger.recipe_in.entry(id).or_insert(0) += u64::from(qty);
                        }
                        for (id, qty) in done.outs {
                            *self.ledger.recipe_out.entry(id).or_insert(0) += u64::from(qty);
                        }
                    }
                }
                MachineBehavior::Generator { fueled: false, .. }
                | MachineBehavior::Storage { .. }
                | MachineBehavior::DepotPort { .. }
                | MachineBehavior::ChatMiner { .. }
                | MachineBehavior::Utility { .. } => {}
            }
        }

        // 2. Machine port I/O with adjacent belts/tunnels/splitters.
        self.step_machine_belt_io(catalog);

        // 3. Backpressure belt/splitter/tunnel advancement (visibly scaled by active RPM tier).
        let max_rpm = self
            .networks
            .iter()
            .filter(|n| !n.overstressed)
            .map(|n| n.rpm_tier)
            .max()
            .unwrap_or(1)
            .max(1);
        self.step_belts(max_rpm);
        if max_rpm >= 3 {
            self.step_belts(1);
        }
    }

    fn step_machine_belt_io(&mut self, catalog: &Catalog) {
        let uids: Vec<u32> = self.machines.keys().copied().collect();
        let w = self.width;
        let h = self.height;

        for uid in uids {
            let Some(ports) = self
                .machines
                .get(&uid)
                .map(|m| m.world_ports(catalog, self.scale, w, h))
            else {
                continue;
            };
            for (_cell, adj_opt, dir, io) in ports {
                let Some(adj) = adj_opt else { continue };
                let Some(adj_idx) = self.idx(adj) else {
                    continue;
                };

                // Pull from incoming belt into machine input/fuel buffer.
                if matches!(io, PortIo::In | PortIo::Bidir) {
                    let incoming_item = match self.cells[adj_idx].surface {
                        SurfaceTile::Belt {
                            dir: bdir,
                            item: Some((it, 0)),
                            ..
                        }
                        | SurfaceTile::Splitter {
                            dir: bdir,
                            item: Some((it, 0)),
                            ..
                        }
                        | SurfaceTile::Tunnel {
                            dir: bdir,
                            role: TunnelRole::Exit,
                            item: Some((it, 0)),
                            ..
                        } if bdir == dir.opposite() => Some(it),
                        _ => None,
                    };
                    if let Some(it) = incoming_item
                        && let Some(m) = self.machines.get_mut(&uid)
                    {
                        let accepted = if m.accepts_fuel(catalog, it) {
                            m.fuel_item = Some(it);
                            m.fuel_qty += 1;
                            true
                        } else if m.accepts_input(catalog, it) {
                            *m.inputs.entry(it).or_insert(0) += 1;
                            true
                        } else {
                            false
                        };
                        if accepted {
                            clear_tile_item(&mut self.cells[adj_idx].surface);
                        }
                    }
                }

                // Push from machine output buffer onto empty outgoing belt.
                if matches!(io, PortIo::Out | PortIo::Bidir) {
                    let can_receive = match self.cells[adj_idx].surface {
                        SurfaceTile::Belt {
                            dir: bdir,
                            item: None,
                            tier,
                            ..
                        } if bdir != dir.opposite() => Some(if tier >= 3 { 0u8 } else { 1u8 }),
                        SurfaceTile::Splitter {
                            dir: bdir,
                            item: None,
                            ..
                        }
                        | SurfaceTile::Tunnel {
                            dir: bdir,
                            role: TunnelRole::Entry,
                            item: None,
                            ..
                        } if bdir != dir.opposite() => Some(1u8),
                        _ => None,
                    };
                    if let Some(delay) = can_receive
                        && let Some(m) = self.machines.get_mut(&uid)
                    {
                        let pop_item = m.outputs.iter().find(|&(_, &q)| q > 0).map(|(&id, _)| id);
                        if let Some(it) = pop_item {
                            if let Some(q) = m.outputs.get_mut(&it) {
                                *q -= 1;
                            }
                            set_tile_item(&mut self.cells[adj_idx].surface, (it, delay));
                        }
                    }
                }
            }
        }
    }

    fn step_belts(&mut self, rpm_step: u8) {
        let n = self.cells.len();
        let w = self.width;
        let h = self.height;
        let mut moved = vec![false; n];

        // Decrement item transit timers scaled by active kinetic RPM tier (`1..=3`).
        for c in &mut self.cells {
            match &mut c.surface {
                SurfaceTile::Belt {
                    item: Some((_, t)), ..
                }
                | SurfaceTile::Splitter {
                    item: Some((_, t)), ..
                }
                | SurfaceTile::Tunnel {
                    item: Some((_, t)), ..
                } => {
                    *t = t.saturating_sub(rpm_step.max(1));
                }
                _ => {}
            }
        }

        // Two-pass reverse sweep (east-to-west, south-to-north) handles
        // backpressure cleanly without allocating.
        for y in (0..h).rev() {
            for x in (0..w).rev() {
                let pos = Pos::new(x, y);
                let Some(idx) = self.idx(pos) else { continue };
                if moved[idx] {
                    continue;
                }
                let surface = self.cells[idx].surface;
                match surface {
                    SurfaceTile::Belt {
                        dir,
                        item: Some((it, 0)),
                        ..
                    } => {
                        if let Some(np) = pos.step(dir, w, h)
                            && let Some(nidx) = self.idx(np)
                            && try_move_item(&mut self.cells, idx, nidx, it)
                        {
                            moved[nidx] = true;
                        }
                    }
                    SurfaceTile::Splitter {
                        dir,
                        filter,
                        toggle,
                        item: Some((it, 0)),
                        ..
                    } => {
                        let side_dir = rotate_cw(dir);
                        let try_dirs = if let Some(want) = filter {
                            if it == want {
                                [side_dir, dir]
                            } else {
                                [dir, side_dir]
                            }
                        } else if toggle {
                            [side_dir, dir]
                        } else {
                            [dir, side_dir]
                        };
                        for d in try_dirs {
                            if let Some(np) = pos.step(d, w, h)
                                && let Some(nidx) = self.idx(np)
                                && try_move_item(&mut self.cells, idx, nidx, it)
                            {
                                if let SurfaceTile::Splitter { toggle: t, .. } =
                                    &mut self.cells[idx].surface
                                {
                                    *t = !*t;
                                }
                                moved[nidx] = true;
                                break;
                            }
                        }
                    }
                    SurfaceTile::Tunnel {
                        dir,
                        role: TunnelRole::Entry,
                        span,
                        item: Some((it, 0)),
                        ..
                    } => {
                        // Hop to matching Exit within `1..=span`.
                        let mut cur = pos;
                        for _ in 0..span.max(1) {
                            let Some(np) = cur.step(dir, w, h) else { break };
                            cur = np;
                            let Some(nidx) = self.idx(cur) else { break };
                            if matches!(
                                self.cells[nidx].surface,
                                SurfaceTile::Tunnel {
                                    dir: ed,
                                    role: TunnelRole::Exit,
                                    item: None,
                                    ..
                                } if ed == dir
                            ) && try_move_item(&mut self.cells, idx, nidx, it)
                            {
                                moved[nidx] = true;
                                break;
                            }
                        }
                    }
                    SurfaceTile::Tunnel {
                        dir,
                        role: TunnelRole::Exit,
                        item: Some((it, 0)),
                        ..
                    } => {
                        if let Some(np) = pos.step(dir, w, h)
                            && let Some(nidx) = self.idx(np)
                            && try_move_item(&mut self.cells, idx, nidx, it)
                        {
                            moved[nidx] = true;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Strict per-tick conservation-of-mass verification across every `ItemId`.
    pub fn assert_conservation(
        &self,
        catalog: &Catalog,
        extra_counts: &BTreeMap<ItemId, u64>,
    ) -> Result<(), ConservationError> {
        let mut actual: BTreeMap<ItemId, u64> = extra_counts.clone();

        // 1. Placed machines + buffers + fuel + held craft inputs.
        for m in self.machines.values() {
            *actual.entry(catalog.machine(m.kind).item).or_insert(0) += 1;
            for (&id, &qty) in &m.inputs {
                *actual.entry(id).or_insert(0) += u64::from(qty);
            }
            for (&id, &qty) in &m.outputs {
                *actual.entry(id).or_insert(0) += u64::from(qty);
            }
            if let Some(fid) = m.fuel_item {
                *actual.entry(fid).or_insert(0) += u64::from(m.fuel_qty);
            }
            if let Some(ac) = &m.active_craft {
                for &(id, qty) in &ac.held_inputs {
                    *actual.entry(id).or_insert(0) += u64::from(qty);
                }
            }
        }

        // 2. Surface logistics items + carried items + underfloor shafts.
        for c in &self.cells {
            match c.surface {
                SurfaceTile::Belt {
                    backing_item, item, ..
                }
                | SurfaceTile::Splitter {
                    backing_item, item, ..
                }
                | SurfaceTile::Tunnel {
                    backing_item, item, ..
                } => {
                    *actual.entry(backing_item).or_insert(0) += 1;
                    if let Some((it, _)) = item {
                        *actual.entry(it).or_insert(0) += 1;
                    }
                }
                SurfaceTile::FloorPile { item, count } => {
                    *actual.entry(item).or_insert(0) += u64::from(count);
                }
                SurfaceTile::Tree { .. } => {
                    *actual.entry(catalog.tree_seed_item).or_insert(0) += 1;
                }
                SurfaceTile::Bridge { backing_item }
                | SurfaceTile::Bench {
                    part: 0,
                    backing_item,
                } => {
                    *actual.entry(backing_item).or_insert(0) += 1;
                }
                SurfaceTile::Empty
                | SurfaceTile::MachinePart { .. }
                | SurfaceTile::Rock { .. }
                | SurfaceTile::Water
                | SurfaceTile::Pond { .. }
                | SurfaceTile::Bush
                | SurfaceTile::Path
                | SurfaceTile::Bench { .. }
                | SurfaceTile::Grass
                | SurfaceTile::Flower { .. } => {}
            }
            if let KineticTile::Shaft { backing_item, .. } = c.kinetic {
                *actual.entry(backing_item).or_insert(0) += 1;
            }
        }

        // 3. Installed Living Space props, wooden floor planks, and shelved books.
        for &prop_id in self.living_props.values() {
            *actual.entry(catalog.prop(prop_id).item).or_insert(0) += 1;
        }
        for &plank_item in self.living_planks.values() {
            *actual.entry(plank_item).or_insert(0) += 1;
        }
        *actual.entry(catalog.book_item).or_insert(0) += u64::from(self.shelved_books);

        // 4. Multi-night ProjectEscrow delivered items.
        if let Some(escrow) = &self.macro_project {
            for (&id, &qty) in &escrow.delivered {
                *actual.entry(id).or_insert(0) += u64::from(qty);
            }
        }

        // Compare every item against exact ledger balance.
        for def in &catalog.items {
            let id = def.id;
            let got = actual.get(&id).copied().unwrap_or(0);
            let expected: i128 = i128::from(self.ledger.starter_kit.get(&id).copied().unwrap_or(0))
                + i128::from(self.ledger.mined.get(&id).copied().unwrap_or(0))
                + i128::from(self.ledger.recipe_out.get(&id).copied().unwrap_or(0))
                + i128::from(self.ledger.depot_imported.get(&id).copied().unwrap_or(0))
                - i128::from(self.ledger.recipe_in.get(&id).copied().unwrap_or(0))
                - i128::from(
                    self.ledger
                        .consumed_provisions
                        .get(&id)
                        .copied()
                        .unwrap_or(0),
                )
                - i128::from(self.ledger.depot_exported.get(&id).copied().unwrap_or(0))
                - i128::from(self.ledger.relay_sent.get(&id).copied().unwrap_or(0));

            if i128::from(got) != expected {
                return Err(ConservationError {
                    item_slug: def.slug.clone(),
                    actual: got,
                    expected,
                });
            }
        }
        Ok(())
    }

    /// Decay VFX TTLs and provision buffs by 1 tick.
    pub fn tick_timers(&mut self) {
        self.tick = self.tick.saturating_add(1);
        self.fx_ring.retain_mut(|fx| {
            fx.ttl = fx.ttl.saturating_sub(1);
            fx.ttl > 0
        });
        if self.focus_buff_ticks > 0 {
            self.focus_buff_ticks -= 1;
            if self.focus_buff_ticks == 0 {
                self.focus_q8 = 256;
                self.active_provision_name = None;
            }
        }
        if self.mojo_buff_ticks > 0 {
            self.mojo_buff_ticks -= 1;
        }
    }

    /// Total pending ghosts across both surface and underfloor kinetic planes.
    pub fn total_ghosts(&self) -> usize {
        self.ghosts.len() + self.kinetic_ghosts.len()
    }

    /// Record a newly emitted ghost position in upstream→downstream reveal order.
    pub fn record_ghost_pos(&mut self, pos: Pos) {
        if !self.ghost_order.contains(&pos) {
            self.ghost_order.push(pos);
        }
    }

    /// Drop stale entries from `ghost_order` and reset `chalk_revealed` cleanly
    /// when no ghosts remain on either plane.
    pub fn prune_ghost_order(&mut self) {
        self.ghost_order
            .retain(|p| self.ghosts.contains_key(p) || self.kinetic_ghosts.contains_key(p));
        let total = self.total_ghosts();
        if total == 0 {
            self.chalk_revealed = 0;
        } else if usize::from(self.chalk_revealed) > total {
            self.chalk_revealed = total as u16;
        }
    }

    /// Bookkeep progressive reveal cursor after removing one ghost at `pos`.
    pub fn on_ghost_removed(&mut self, pos: Pos) {
        self.chalk_revealed = self.chalk_revealed.saturating_sub(1);
        if !self.ghosts.contains_key(&pos) && !self.kinetic_ghosts.contains_key(&pos) {
            self.ghost_order.retain(|&p| p != pos);
        }
        if self.total_ghosts() == 0 {
            self.chalk_revealed = 0;
            self.ghost_order.clear();
        }
    }

    /// Relocate the starter `alcove_workbench` inside `zones.living` whenever the
    /// Living Space shifts (terminal grow or `RoomCarveOut`), conserving 100% of items.
    pub fn relocate_workbench_into_living(&mut self, catalog: &Catalog) {
        let wb_kind = catalog.starter_kit.workbench_machine;
        let Some((wb_uid, old_pos)) = self
            .machines
            .values()
            .find(|m| m.kind == wb_kind)
            .map(|m| (m.uid, m.pos))
        else {
            return;
        };
        let sz = catalog.machine(wb_kind).effective_size(self.scale);
        let fw = u16::from(sz.0);
        let fh = u16::from(sz.1);
        let l = self.zones.living;
        let max_x = l.right().saturating_sub(fw + 1).max(l.x);
        let max_y = l.bottom().saturating_sub(fh + 1).max(l.y);
        let new_pos = Pos::new((l.x + 1).min(max_x), (l.y + 1).min(max_y));
        if old_pos == new_pos || new_pos.x + fw > self.width || new_pos.y + fh > self.height {
            self.reconcile_living_planks(catalog);
            return;
        }

        // Clear old workbench footprint cells.
        for dy in 0..fh {
            for dx in 0..fw {
                let p = Pos::new(old_pos.x + dx, old_pos.y + dy);
                if let Some(c) = self.cell_mut(p)
                    && matches!(
                        c.surface,
                        SurfaceTile::MachinePart { machine_uid, .. } if machine_uid == wb_uid
                    )
                {
                    c.surface = SurfaceTile::Empty;
                }
            }
        }

        // Evacuate any surface entity overlapping the new alcove footprint with 100% refund,
        // and clear any stale ghosts/reservations at those cells.
        let mut refunds: Vec<(ItemId, u32)> = Vec::new();
        for dy in 0..fh {
            for dx in 0..fw {
                let p = Pos::new(new_pos.x + dx, new_pos.y + dy);
                if self.ghosts.remove(&p).is_some() {
                    self.reserved.remove(&p);
                    self.on_ghost_removed(p);
                }
                match self.cell(p).map(|c| c.surface) {
                    Some(SurfaceTile::MachinePart { machine_uid, .. }) if machine_uid != wb_uid => {
                        if let Some(evac_pos) = self.machines.get(&machine_uid).map(|m| m.pos)
                            && self.ghosts.remove(&evac_pos).is_some()
                        {
                            self.reserved.remove(&evac_pos);
                            self.on_ghost_removed(evac_pos);
                        }
                        if let Some(r) = self.remove_machine_raw(catalog, machine_uid) {
                            refunds.extend(r);
                        }
                    }
                    Some(
                        SurfaceTile::Belt { .. }
                        | SurfaceTile::Splitter { .. }
                        | SurfaceTile::Tunnel { .. }
                        | SurfaceTile::FloorPile { .. }
                        | SurfaceTile::Tree { .. }
                        | SurfaceTile::Rock { .. }
                        | SurfaceTile::Bridge { .. }
                        | SurfaceTile::Bench { .. }
                        | SurfaceTile::Path
                        | SurfaceTile::Bush
                        | SurfaceTile::Grass
                        | SurfaceTile::Flower { .. },
                    ) => {
                        refunds.extend(self.remove_surface_tile_raw(catalog, p));
                    }
                    _ => {}
                }
            }
        }

        // Re-stamp workbench at `new_pos` and stash any refunds in the alcove's storage.
        for dy in 0..sz.1 {
            for dx in 0..sz.0 {
                let p = Pos::new(new_pos.x + u16::from(dx), new_pos.y + u16::from(dy));
                if let Some(c) = self.cell_mut(p) {
                    c.surface = SurfaceTile::MachinePart {
                        machine_uid: wb_uid,
                        rel_x: dx,
                        rel_y: dy,
                    };
                }
            }
        }
        if let Some(wb) = self.machines.get_mut(&wb_uid) {
            wb.pos = new_pos;
            for (id, qty) in refunds {
                *wb.inputs.entry(id).or_insert(0) += qty;
            }
        }
        self.reconcile_living_planks(catalog);
    }

    /// Prune unbuilt non-deconstruct ghosts that now overlap `zones.living`,
    /// `zones.hud`, or fall outside `active_bounds()` (zero conservation impact).
    pub fn prune_invalid_ghosts(&mut self, catalog: &Catalog) {
        let (eff_w, eff_h) = self.active_bounds();
        let living = self.zones.living;
        let hud = self.zones.hud;

        let bad_surface: Vec<Pos> = self
            .ghosts
            .iter()
            .filter_map(|(&pos, g)| match g {
                GhostOp::DeconstructSurface => None,
                GhostOp::BuildMachine { kind, .. } => {
                    let sz = catalog.machine(*kind).effective_size(self.scale);
                    let fw = u16::from(sz.0);
                    let fh = u16::from(sz.1);
                    if pos.y == 0
                        || pos.x.saturating_add(fw) > eff_w
                        || pos.y.saturating_add(fh) > eff_h
                    {
                        return Some(pos);
                    }
                    for dy in 0..fh {
                        for dx in 0..fw {
                            let p = Pos::new(pos.x + dx, pos.y + dy);
                            if living.contains(p) || hud.is_some_and(|bl| bl.contains(p)) {
                                return Some(pos);
                            }
                        }
                    }
                    None
                }
                _ => {
                    if pos.y == 0
                        || pos.x >= eff_w
                        || pos.y >= eff_h
                        || living.contains(pos)
                        || hud.is_some_and(|bl| bl.contains(pos))
                    {
                        Some(pos)
                    } else {
                        None
                    }
                }
            })
            .collect();
        for p in bad_surface {
            self.ghosts.remove(&p);
            self.reserved.remove(&p);
            self.on_ghost_removed(p);
        }

        let bad_kinetic: Vec<Pos> = self
            .kinetic_ghosts
            .keys()
            .copied()
            .filter(|&p| {
                p.y == 0
                    || p.x >= eff_w
                    || p.y >= eff_h
                    || living.contains(p)
                    || hud.is_some_and(|bl| bl.contains(p))
            })
            .collect();
        for p in bad_kinetic {
            self.kinetic_ghosts.remove(&p);
            self.reserved.remove(&p);
            self.on_ghost_removed(p);
        }
    }

    /// Structural invariant verifier: asserts every `MachinePart` cell matches a live
    /// machine's exact current footprint, `alcove_workbench` sits strictly inside
    /// `zones.living`, and no two `BuildMachine` ghosts overlap.
    pub fn assert_footprint_integrity(&self, catalog: &Catalog) -> Result<(), String> {
        let wb_kind = catalog.starter_kit.workbench_machine;
        for m in self.machines.values() {
            let sz = catalog.machine(m.kind).effective_size(self.scale);
            let fw = u16::from(sz.0);
            let fh = u16::from(sz.1);
            if m.pos.x.saturating_add(fw) > self.width || m.pos.y.saturating_add(fh) > self.height {
                return Err(format!(
                    "machine uid={} at {:?} ({fw}×{fh}) out of bounds {}×{}",
                    m.uid, m.pos, self.width, self.height
                ));
            }
            for dy in 0..sz.1 {
                for dx in 0..sz.0 {
                    let p = Pos::new(m.pos.x + u16::from(dx), m.pos.y + u16::from(dy));
                    let expected = SurfaceTile::MachinePart {
                        machine_uid: m.uid,
                        rel_x: dx,
                        rel_y: dy,
                    };
                    let actual = self.cell(p).map(|c| c.surface);
                    if actual != Some(expected) {
                        return Err(format!(
                            "machine uid={} footprint mismatch at {p:?}: expected {expected:?}, got {actual:?}",
                            m.uid
                        ));
                    }
                    if m.kind == wb_kind && !self.zones.living.contains(p) {
                        return Err(format!(
                            "alcove_workbench cell {p:?} outside zones.living {:?}",
                            self.zones.living
                        ));
                    }
                }
            }
        }
        for y in 0..self.height {
            for x in 0..self.width {
                let p = Pos::new(x, y);
                if let Some(SurfaceTile::MachinePart {
                    machine_uid,
                    rel_x,
                    rel_y,
                }) = self.cell(p).map(|c| c.surface)
                {
                    let Some(m) = self.machines.get(&machine_uid) else {
                        return Err(format!("orphaned MachinePart uid={machine_uid} at {p:?}"));
                    };
                    let sz = catalog.machine(m.kind).effective_size(self.scale);
                    if rel_x >= sz.0
                        || rel_y >= sz.1
                        || m.pos.x + u16::from(rel_x) != x
                        || m.pos.y + u16::from(rel_y) != y
                    {
                        return Err(format!(
                            "stale MachinePart uid={machine_uid} at {p:?} (machine at {:?}, sz={sz:?})",
                            m.pos
                        ));
                    }
                }
            }
        }
        let machine_ghosts: Vec<(Pos, u16, u16)> = self
            .ghosts
            .iter()
            .filter_map(|(&p, g)| match g {
                GhostOp::BuildMachine { kind, .. } => {
                    let sz = catalog.machine(*kind).effective_size(self.scale);
                    Some((p, u16::from(sz.0), u16::from(sz.1)))
                }
                _ => None,
            })
            .collect();
        for i in 0..machine_ghosts.len() {
            for j in (i + 1)..machine_ghosts.len() {
                let (p1, w1, h1) = machine_ghosts[i];
                let (p2, w2, h2) = machine_ghosts[j];
                if p1.x < p2.x + w2 && p2.x < p1.x + w1 && p1.y < p2.y + h2 && p2.y < p1.y + h1 {
                    return Err(format!(
                        "overlapping BuildMachine ghosts at {p1:?} ({w1}×{h1}) and {p2:?} ({w2}×{h2})"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Compute the exact set of items producible given `world.unlocked_machines`
    /// and raw chat ores (fixed-point closure matching `Catalog::verify_reachability`).
    pub fn producible_items(&self, catalog: &Catalog) -> BTreeSet<ItemId> {
        let mut items: BTreeSet<ItemId> = catalog.ores.iter().map(|o| o.item).collect();
        let mut tags: BTreeSet<_> = BTreeSet::new();
        tags.insert(catalog.bench_tag);
        let mut depot_ok = false;

        for &mid in &self.unlocked_machines {
            match catalog.machine(mid).behavior {
                MachineBehavior::Processor { craft_tag, .. } => {
                    tags.insert(craft_tag);
                }
                MachineBehavior::DepotPort { .. } => {
                    depot_ok = true;
                    tags.insert(catalog.depot_order_tag);
                    tags.insert(catalog.trade_tag);
                }
                _ => {}
            }
        }
        if items.contains(&catalog.tree_seed_item) {
            items.insert(catalog.wood_log_item);
        }
        if depot_ok {
            items.insert(catalog.credit_item);
        }

        loop {
            let mut changed = false;
            for r in &catalog.recipes {
                let is_market =
                    r.craft_tag == catalog.trade_tag || r.craft_tag == catalog.depot_order_tag;
                let can = if is_market {
                    tags.contains(&r.craft_tag)
                } else {
                    r.hand_ticks.is_some() || tags.contains(&r.craft_tag)
                };
                if !can {
                    continue;
                }
                if r.inputs.iter().all(|(id, _)| items.contains(id)) {
                    for &(out_id, _) in &r.outputs {
                        if items.insert(out_id) {
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        items
    }

    /// The alcove's storage: the workbench's own input buffer. Unlike crates it has no
    /// limit, so there is always somewhere to put things down.
    pub fn alcove_storage(&self, catalog: &Catalog) -> Option<(u32, Pos)> {
        self.machines
            .values()
            .find(|m| m.kind == catalog.starter_kit.workbench_machine)
            .map(|m| (m.uid, m.pos))
    }

    /// Units of `item` stored in the alcove.
    pub fn alcove_stock(&self, catalog: &Catalog, item: ItemId) -> u32 {
        self.alcove_storage(catalog)
            .and_then(|(uid, _)| self.machines.get(&uid)?.inputs.get(&item).copied())
            .unwrap_or(0)
    }

    /// Put `qty` of `item` into the alcove's storage.
    pub fn store_in_alcove(&mut self, catalog: &Catalog, item: ItemId, qty: u32) {
        if qty > 0
            && let Some((uid, _)) = self.alcove_storage(catalog)
            && let Some(m) = self.machines.get_mut(&uid)
        {
            *m.inputs.entry(item).or_insert(0) += qty;
        }
    }

    /// Take up to `qty` of `item` out of the alcove's storage.
    pub fn take_from_alcove(&mut self, catalog: &Catalog, item: ItemId, qty: u32) -> u32 {
        let Some((uid, _)) = self.alcove_storage(catalog) else {
            return 0;
        };
        let Some(slot) = self
            .machines
            .get_mut(&uid)
            .and_then(|m| m.inputs.get_mut(&item))
        else {
            return 0;
        };
        let taken = qty.min(*slot);
        *slot -= taken;
        taken
    }

    /// Whether things can be put into `m` and taken out again: crates and the alcove.
    pub fn is_storage(&self, catalog: &Catalog, m: &MachineInstance) -> bool {
        m.kind == catalog.starter_kit.workbench_machine
            || matches!(
                catalog.machine(m.kind).behavior,
                MachineBehavior::Storage { .. }
            )
    }

    /// Nearest Storage crate to `near` with room for `item`.
    pub fn crate_for(&self, catalog: &Catalog, item: ItemId, near: Pos) -> Option<(u32, Pos)> {
        self.machines
            .values()
            .filter(|m| {
                matches!(
                    catalog.machine(m.kind).behavior,
                    MachineBehavior::Storage { .. }
                ) && m.accepts_input(catalog, item)
            })
            .min_by_key(|m| (m.pos.manhattan(near), m.uid))
            .map(|m| (m.uid, m.pos))
    }

    /// Nearest place to `near` to put `item` away: a crate with room for it, or else the alcove.
    pub fn storage_for(&self, catalog: &Catalog, item: ItemId, near: Pos) -> Option<(u32, Pos)> {
        self.crate_for(catalog, item, near)
            .or_else(|| self.alcove_storage(catalog))
    }

    /// Helper: find the starter workbench's grid coordinate.
    pub fn workbench_pos(&self, catalog: &Catalog) -> Pos {
        self.machines
            .values()
            .find(|m| m.kind == catalog.starter_kit.workbench_machine)
            .map(|m| m.pos)
            .unwrap_or(self.zones.threshold)
    }

    /// Count all placed machines of archetype `kind`.
    pub fn machine_count(&self, kind: MachineId) -> usize {
        self.machines.values().filter(|m| m.kind == kind).count()
    }

    /// Count total installed belt segments on the surface layer.
    pub fn belt_count(&self) -> usize {
        self.cells
            .iter()
            .filter(|c| matches!(c.surface, SurfaceTile::Belt { .. }))
            .count()
    }
}

/// Reserved bottom footer height (`> isako:` bark line + dim-grey `Action:` line)
/// above which the bottom-right `Recent` constructions HUD sits.
pub const DEFAULT_BUILD_LOG_FOOTER_H: u16 = 2;

/// Compute the bottom-right `Recent` constructions HUD rectangle for a live
/// `(w, h)` viewport and `footer_h` bottom status rows (`22×7` on `>= 56×20`,
/// `18×5` on `>= 36×16`, lifted above the bottom footer).
pub fn compute_build_log_rect(w: u16, h: u16, footer_h: u16) -> Option<Rect> {
    let (bw, bh) = if w >= 56 && h >= 20 {
        (22u16, 7u16)
    } else if w >= 36 && h >= 16 {
        (18u16, 5u16)
    } else {
        return None;
    };
    let avail_bottom = h.saturating_sub(footer_h);
    if avail_bottom <= bh.saturating_add(1) || bw > w {
        return None;
    }
    Some(Rect::new(
        w.saturating_sub(bw),
        avail_bottom.saturating_sub(bh),
        bw,
        bh,
    ))
}

/// Height of the `Inventory` box: a row for each kind Isako can carry, and borders.
pub const INVENTORY_H: u16 = crate::factory::brain::POCKET_KINDS as u16 + 2;
/// Rows reserved above it if possible, for when `[ Slipstream Comms ]` pushes the HUD up.
const HUD_LIFT: u16 = 3;
/// East dock rows left free above `Inventory`: a `5×3` machine and its clearance.
const MIN_EAST_DOCK_H: u16 = 5;

/// Row 0 is reserved for the workshop HUD header bar so Living Space borders,
/// 5×3 Spacious generators, and west-edge miners never get clipped at the top.
const HEADER_Y: u16 = 1;

/// Living Space `(width, height)` for a room tier on a `(w, h)` canvas.
fn living_size(rt: Option<&crate::factory::catalog::RoomTierDef>, w: u16, h: u16) -> (u16, u16) {
    let (lw, lh) = match rt {
        Some(r) if w >= 64 && h >= 28 => r.large_size,
        Some(r) => r.compact_size,
        None => (14, 5),
    };
    (
        lw.min(w / 2).max(8),
        lh.min(h.saturating_sub(HEADER_Y) / 2).max(5),
    )
}

/// The bottom-right HUD column: the `Recent` box, extended upwards by `Inventory`
/// if there is space. Room is left for the Living Space at its *largest*, so that
/// a room upgrade doesn't take the panel away again.
fn compute_hud_rect(catalog: &Catalog, w: u16, h: u16) -> Option<Rect> {
    let recent = compute_build_log_rect(w, h, DEFAULT_BUILD_LOG_FOOTER_H)?;
    let tallest = catalog
        .room_tiers
        .iter()
        .map(|r| living_size(Some(r), w, h).1)
        .max()
        .unwrap_or_else(|| living_size(None, w, h).1);
    // One row of clearance on either side of the dock.
    let top = HEADER_Y + tallest + 1 + MIN_EAST_DOCK_H + 1;
    let inv_h = recent.y.saturating_sub(top).min(INVENTORY_H + HUD_LIFT);
    let inv_h = if inv_h >= INVENTORY_H { inv_h } else { 0 };
    Some(Rect::new(
        recent.x,
        recent.y - inv_h,
        recent.w,
        recent.h + inv_h,
    ))
}

/// Compute proportional dynamic macro-zones for any `(width, height)` canvas
/// (`45×24` up to `100×50`+) and `room_tier ∈ 1..=3`.
pub fn compute_zones(catalog: &Catalog, w: u16, h: u16, room_tier: u8) -> ZoneRects {
    let rt = catalog
        .room_tiers
        .iter()
        .find(|r| r.tier == room_tier)
        .or_else(|| catalog.room_tiers.first());
    let (lw, lh) = living_size(rt, w, h);
    let living = Rect::new(w.saturating_sub(lw), HEADER_Y, lw, lh);
    let threshold = Pos::new(
        living.x.saturating_add(lw / 2),
        living.bottom().min(h.saturating_sub(1)),
    );

    let hud = compute_hud_rect(catalog, w, h);

    let west_w = 5u16.min(w / 6).max(3);
    let west_frontier = Rect::new(0, HEADER_Y, west_w, h.saturating_sub(HEADER_Y));
    let power_h = 3u16;
    // Place Power Spine along the top band below the header to the left of LivingZone
    // so shafts feeding the top production lanes stay short (2-5 tiles) at ANY terminal height!
    let power_spine = Rect::new(
        west_w,
        HEADER_Y,
        living.x.saturating_sub(west_w).max(4),
        power_h,
    );
    let east_w = 5u16.min(w / 6).max(4);
    let east_bottom = hud.map_or(h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H), |b| {
        b.y.saturating_sub(1)
    });
    let east_y = living
        .bottom()
        .saturating_add(1)
        .min(east_bottom.saturating_sub(1));
    let east_dock = Rect::new(
        w.saturating_sub(east_w),
        east_y,
        east_w,
        east_bottom.saturating_sub(east_y),
    );
    let prod_x = west_w.saturating_add(1);
    let prod_y = power_spine.bottom().saturating_add(1);
    let prod_w = east_dock.x.saturating_sub(prod_x);
    let prod_h = h
        .saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H)
        .saturating_sub(prod_y);
    let production = Rect::new(prod_x, prod_y, prod_w, prod_h);

    // Compact bottom-left Timber Grove patch reserved inside the workshop floor
    // (strictly right of the curved bottom-left river, left of the HUD, and above footer,
    // sized for 3-5 spacious `3×2` multi-tile trees on wide viewports!).
    let (grove_w, grove_h): (u16, u16) = if w >= 56 && h >= 22 { (11, 5) } else { (7, 4) };
    let grove_x = if w >= 44 {
        prod_x.max(9)
    } else {
        prod_x.max(7)
    };
    let grove_max_w = hud.map_or(east_dock.x.saturating_sub(grove_x), |b| {
        b.x.saturating_sub(grove_x)
    });
    let grove_y = h
        .saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H)
        .saturating_sub(grove_h)
        .max(prod_y);
    let grove = Rect::new(
        grove_x.min(w.saturating_sub(1)),
        grove_y,
        grove_w.min(grove_max_w),
        grove_h.min(
            h.saturating_sub(DEFAULT_BUILD_LOG_FOOTER_H)
                .saturating_sub(grove_y),
        ),
    );

    ZoneRects {
        living,
        threshold,
        west_frontier,
        power_spine,
        east_dock,
        production,
        grove,
        hud,
    }
}

/// Machines that need no unlocking.
pub fn default_t1_machines(catalog: &Catalog) -> BTreeSet<MachineId> {
    let mut set = BTreeSet::new();
    for slug in [
        "alcove_workbench",
        "trade_post",
        "burner_smelter",
        "storage_crate",
        "windmill",
        "mechanical_press",
        "deployer_assembler",
    ] {
        if let Some(id) = catalog.machine_id(slug) {
            set.insert(id);
        }
    }
    set
}

fn clear_tile_item(surface: &mut SurfaceTile) {
    match surface {
        SurfaceTile::Belt { item, .. }
        | SurfaceTile::Splitter { item, .. }
        | SurfaceTile::Tunnel { item, .. } => *item = None,
        SurfaceTile::Empty
        | SurfaceTile::MachinePart { .. }
        | SurfaceTile::FloorPile { .. }
        | SurfaceTile::Tree { .. }
        | SurfaceTile::Rock { .. }
        | SurfaceTile::Water
        | SurfaceTile::Pond { .. }
        | SurfaceTile::Bush
        | SurfaceTile::Grass
        | SurfaceTile::Path
        | SurfaceTile::Bench { .. }
        | SurfaceTile::Bridge { .. }
        | SurfaceTile::Flower { .. } => {}
    }
}

fn set_tile_item(surface: &mut SurfaceTile, val: (ItemId, u8)) {
    match surface {
        SurfaceTile::Belt { item, .. }
        | SurfaceTile::Splitter { item, .. }
        | SurfaceTile::Tunnel { item, .. } => *item = Some(val),
        SurfaceTile::Empty
        | SurfaceTile::MachinePart { .. }
        | SurfaceTile::FloorPile { .. }
        | SurfaceTile::Tree { .. }
        | SurfaceTile::Rock { .. }
        | SurfaceTile::Water
        | SurfaceTile::Pond { .. }
        | SurfaceTile::Bush
        | SurfaceTile::Grass
        | SurfaceTile::Path
        | SurfaceTile::Bench { .. }
        | SurfaceTile::Bridge { .. }
        | SurfaceTile::Flower { .. } => {}
    }
}

fn try_move_item(cells: &mut [Cell], from: usize, to: usize, item: ItemId) -> bool {
    let delay = match cells[to].surface {
        SurfaceTile::Belt {
            item: None, tier, ..
        } => {
            if tier >= 3 {
                0
            } else {
                1
            }
        }
        SurfaceTile::Splitter { item: None, .. } | SurfaceTile::Tunnel { item: None, .. } => 1,
        _ => return false,
    };
    clear_tile_item(&mut cells[from].surface);
    set_tile_item(&mut cells[to].surface, (item, delay));
    true
}

const fn rotate_cw(dir: Dir) -> Dir {
    match dir {
        Dir::North => Dir::East,
        Dir::East => Dir::South,
        Dir::South => Dir::West,
        Dir::West => Dir::North,
    }
}

/// Helper: check if `PlaceableKind` matches a living prop.
pub const fn is_living_prop(kind: PlaceableKind) -> bool {
    matches!(kind, PlaceableKind::LivingProp(_))
}

fn flower_ecology_hash(pos: Pos, tick: u64, salt: u64) -> u64 {
    let mut h = tick
        ^ (u64::from(pos.x).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        ^ (u64::from(pos.y).wrapping_mul(0xbf58_476d_1ce4_e5b9))
        ^ salt.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}
