//! Autonomous engineer AI: Dual-Track Pain-ROI `Director`, cycle-safe
//! backward-chaining BOM solver, 8-primitive reactive `TaskStack`, automatic
//! gofer-to-belt handoff, and Day-1 Dumb Mojos → Upgraded Bots inside a single
//! unified `WorkerPool`.

use std::collections::{BTreeMap, BTreeSet};

use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::factory::catalog::{
    BarkEvent, Catalog, ItemId, LivingSlot, MachineBehavior, MachineId, MilestoneKind, MojoTier,
    PlaceableKind, PortIo, PropId, RecipeId,
};
use crate::factory::chat_mine::{ChatQuarry, ChatScanRow};
use crate::factory::chores::{Chore, Whims, diminishing};
use crate::factory::layout::{
    PlannedNet, PlannedNode, plan_blueprint, repair_disconnected_kinetics,
};
use crate::factory::persist::DepotBridge;
use crate::factory::world::{
    ActiveCraft, FlowerSpecies, FlowerbedAction, FxKind, GhostOp, GroundTile, KineticTile, Pos,
    ProjectEscrow, Rect, Seat, SurfaceTile, WorkerId, World,
};

/// Current high-level strategic mode of the Dual-Track `Director`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectorMode {
    /// Resolving kinetic overstress, fuel drought, or resize evacuation.
    Emergency,
    /// Executing active machine-first blueprint ghosts or Pain-ROI automation.
    #[default]
    SpeedUpMacro,
    /// Shipping surplus pods to Slipstream Depot / friends.
    CoopPod,
    /// Crafting Living Space props, ordering snacks, or resting in the Sanctum.
    LifeAndUpkeep,
}

/// Role of one worker inside the unified `WorkerPool`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkerKind {
    /// Master Encoder Isako (`workers[0]`, full capabilities).
    Isako,
    /// Helper bot (`Mojo-1`, `Mojo-2`, optional `Mojo-3` — gated by `world.mojo_tier`).
    Mojo,
}

/// Exactly 8 atomic execution primitives (`RimWorld` `Toil`/`FailOn` style).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Task {
    /// Walk to target cell (steps over belts, navigates around machines).
    MoveTo(Pos),
    /// Strike upper-third chat / west seam until `ores_needed` of ore are extracted.
    MineChat {
        /// Preferred ore (`None` = any).
        target_ore: Option<ItemId>,
        /// Remaining ore units to collect in this trip (prevents 60-cell ping-pong!).
        ores_needed: u8,
        /// Hard safety tick cap on this mining burst.
        ticks_budget: u16,
        /// Ticks left on current strike.
        cooldown: u16,
    },
    /// Hand-craft `recipe` at the workbench (inputs held inside `active_craft`).
    HandCraft {
        /// Recipe to craft.
        recipe: RecipeId,
    },
    /// Consume `1× item` from inventory to materialize a single ghost at `pos`
    /// after spending `ticks_left` visible build ticks adjacent to `pos`.
    PlaceGhost {
        /// Target ghost coordinate.
        pos: Pos,
        /// Remaining build duration in 4 Hz ticks (`3` for shafts/belts, `5` for machines).
        ticks_left: u8,
    },
    /// Dismantle entity at `pos` (`1:1` refund into inventory) after `ticks_left` ticks.
    RemoveEntity {
        /// Target entity coordinate.
        pos: Pos,
        /// Remaining teardown duration in 4 Hz ticks.
        ticks_left: u8,
    },
    /// Deposit or withdraw items at a machine, crate, depot, or escrow site.
    Transfer {
        /// Target machine UID (`None` = macro `ProjectEscrow` site).
        machine_uid: Option<u32>,
        /// Item to move.
        item: ItemId,
        /// Signed delta (`> 0` deposit into target, `< 0` withdraw to worker).
        delta: i32,
        /// Whether depositing into the machine's fuel firebox.
        as_fuel: bool,
    },
    /// Configure a placed processor's active recipe.
    SetRecipe {
        /// Target machine UID.
        machine_uid: u32,
        /// Recipe to assign.
        recipe: RecipeId,
    },
    /// Plant a `tree_seed` (`plant == true`) or chop a mature tree (`plant == false`)
    /// inside the Timber Grove after `ticks_left` adjacent work ticks.
    TendTree {
        /// Target grove cell.
        pos: Pos,
        /// `true` to plant `1× tree_seed`, `false` to chop mature tree into `4 wood_log + 2 tree_seed`.
        plant: bool,
        /// Remaining adjacent work ticks (`2` plant, `4` chop).
        ticks_left: u8,
    },
    /// Execute a trade at a placed `Trade Post` / `Slipstream Depot` (sell surplus
    /// for `credit_scrip` or buy non-mineable `leather`/`sail_cloth`/provisions).
    Trade {
        /// Target `DepotPort` machine UID.
        post_uid: u32,
        /// Optional `(item, qty)` to sell for `qty * export_value` `credit_scrip`.
        sell_item: Option<(ItemId, u32)>,
        /// Optional market recipe (`trade` / `depot_order`) to buy with `credit_scrip`.
        buy_recipe: Option<RecipeId>,
    },
    /// Cozy rest / Mojo idle bounce / dumb Mojo comedy pause.
    Rest {
        /// Resting spot.
        pos: Pos,
        /// Optional bark tag on arrival.
        bark: Option<BarkEvent>,
        /// Remaining ticks.
        ticks_left: u16,
    },
    /// Sit on the bench or under a tree.
    Laze {
        /// Where she sits ([`World::seat_at`]).
        pos: Pos,
        /// What she does there.
        pastime: Pastime,
        /// Remaining ticks.
        ticks_left: u16,
    },
    /// Put the book she has read on the shelf, or take one down to read again.
    Bookshelf {
        /// Putting it back, rather than taking one.
        put: bool,
    },
    /// Cast her fishing rod from `bank` into adjacent pond cell `water` (catch & release).
    Fish {
        /// Walkable bank tile where Isako sits/stands.
        bank: Pos,
        /// Adjacent [`SurfaceTile::Pond`] cell her bobber floats on.
        water: Pos,
        /// Remaining leisure fishing ticks.
        ticks_left: u16,
    },
    /// Plant a flower seed or weed/thin an overgrown bloom in the riverside flowerbed.
    TendFlower {
        /// Target tile in or beside the flowerbed.
        pos: Pos,
        /// `Some(species)` to sow 1 `flower_seed`, or `None` to weed/thin an existing flower.
        plant: Option<FlowerSpecies>,
        /// Remaining work ticks.
        ticks_left: u8,
    },
    /// Lay `1× wood_plank` onto bare dirt tile `pos` inside her alcove.
    LayFloor {
        /// Interior alcove cell to plank.
        pos: Pos,
        /// Remaining work ticks.
        ticks_left: u8,
    },
    /// Pick up an installed Living Space prop at `from` and move it to `to`.
    MoveProp {
        /// Slot of the prop being moved.
        slot: LivingSlot,
        /// Current prop position (walk here first to pick up).
        from: Pos,
        /// Preferred destination position inside the alcove.
        to: Pos,
        /// True once Isako has picked up the prop at `from`.
        picked_up: bool,
        /// Remaining ticks setting the prop down at `to`.
        ticks_left: u8,
    },
}

/// What Isako does on her bench or under a tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pastime {
    /// Reads the book she brought.
    Read,
    /// Stares into space.
    SpaceOut,
    /// Has fallen asleep.
    Nap,
}

/// Cooldown between Isako's routine grumble barks (`40` ticks = `10s` at 4 Hz).
const GRUMBLE_COOLDOWN_TICKS: u16 = 40;

/// One autonomous agent in the unified `WorkerPool` (Isako or a Mojo).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Worker {
    /// Worker index (`0` = Isako, `1..` = Mojos).
    pub id: WorkerId,
    /// Isako vs Mojo capabilities.
    pub kind: WorkerKind,
    /// Current grid coordinate (`world.zones.living.contains(pos)` drives threshold switch!).
    pub pos: Pos,
    /// When actively mining a live upper-third chat cell, its `(col, row)` inside
    /// the chat inner area so `ui/factory_view` draws Isako directly inside chat!
    #[serde(default)]
    pub active_chat_pos: Option<(u16, u16)>,
    /// Personal inventory. Isako's is limited to [`POCKET_KINDS`] and [`POCKET_ITEMS`];
    /// the alcove's unlimited storage is what prevents slot-full softlocks.
    pub inventory: BTreeMap<ItemId, u32>,
    /// Equipped mining tool item (`Some(chalk_pickaxe)` / `Some(kinetic_hand_auger)` for Isako).
    pub equipped_tool: Option<ItemId>,
    /// In-progress hand craft holding consumed inputs (`Δ = 0` on cancel!).
    pub active_craft: Option<ActiveCraft>,
    /// LIFO reactive execution stack.
    pub stack: Vec<Task>,
    /// Ticks spent walking fractional step (Day-1 Mojos waddle at `0.5×` speed).
    pub move_accum: u8,
    /// Whether this worker was inside `world.zones.living` at the end of the previous tick.
    #[serde(default)]
    pub prev_in_living: bool,
    /// Remaining ticks (`0..=2`) to flag `WorkerView::threshold_crossing` after crossing
    /// between `zones.living` and the factory floor.
    #[serde(default)]
    pub threshold_ticks: u8,
}

/// How many kinds of item Isako can carry at once.
pub const POCKET_KINDS: usize = 4;
/// How many items Isako can carry at once, all kinds together.
pub const POCKET_ITEMS: u32 = 16;
/// She only drops things on the floor when real storage is further away than this.
const FAR_FROM_STORAGE: u16 = 20;

/// How long Isako leaves a cold furnace to the Mojos before she sees to it herself.
const PATIENCE_TICKS: u64 = 480;
/// The Mojos keep this much coal in every furnace.
const STOKED: u32 = 4;
/// Isako stops digging coal when there is this much lying about.
const PLENTY_OF_COAL: u64 = 24;

/// How long she reads at a time: a minute.
const READ_TICKS: u16 = 240;
/// How long she fishes at the pond per outing: 35 seconds.
const FISH_TICKS: u16 = 140;
/// How long she spaces out for.
const SPACE_OUT_TICKS: u16 = 96;
/// How long she sleeps if she drops off.
const NAP_TICKS: u16 = 160;
/// While swimming she drifts about this often.
const DRIFT_TICKS: u16 = 14;

/// Where something is needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Need {
    /// In Isako's own pockets, to be placed, sold or fed to a machine.
    InHand,
    /// At the workbench, which draws on her pockets and the alcove's storage alike.
    AtBench,
    /// A fresh batch produced for `ProjectEscrow` (never pulled out of existing storage).
    Produce,
}

impl Worker {
    /// What takes up pocket space, in catalog order. Scrip is money and doesn't.
    pub fn pockets(&self, catalog: &Catalog) -> impl Iterator<Item = (ItemId, u32)> {
        let credit = catalog.credit_item;
        self.inventory
            .iter()
            .map(|(&id, &qty)| (id, qty))
            .filter(move |&(id, qty)| id != credit && qty > 0)
    }

    /// Total carried units, scrip aside.
    pub fn carried_total(&self, catalog: &Catalog) -> u32 {
        self.pockets(catalog).map(|(_, qty)| qty).sum()
    }

    /// How many more of `item` fit in Isako's pockets.
    /// (Mojos have their own, smaller, per-trip limits.)
    pub fn room_for(&self, catalog: &Catalog, item: ItemId) -> u32 {
        if self.kind != WorkerKind::Isako || item == catalog.credit_item {
            return u32::MAX;
        }
        if self.count(item) == 0 && self.pockets(catalog).count() >= POCKET_KINDS {
            return 0;
        }
        POCKET_ITEMS.saturating_sub(self.carried_total(catalog))
    }

    /// Add `qty` of `item` without checking for room: see `Brain::give` for that.
    pub fn add_item(&mut self, item: ItemId, qty: u32) {
        if qty > 0 {
            *self.inventory.entry(item).or_insert(0) += qty;
        }
    }

    /// Remove up to `qty` of `item` from worker inventory, returning actual removed.
    pub fn take_item(&mut self, item: ItemId, qty: u32) -> u32 {
        let Some(slot) = self.inventory.get_mut(&item) else {
            return 0;
        };
        let take = (*slot).min(qty);
        *slot -= take;
        if *slot == 0 {
            self.inventory.remove(&item);
        }
        take
    }

    /// Count held units of `item`.
    pub fn count(&self, item: ItemId) -> u32 {
        self.inventory.get(&item).copied().unwrap_or(0)
    }
}

/// Rolling-window pain telemetry & unified `WorkerPool` state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Brain {
    /// Unified pool: `workers[0]` = Isako, `workers[1..]` = Mojos.
    pub workers: Vec<Worker>,
    /// Current `Director` strategic mode.
    pub mode: DirectorMode,
    /// Human-readable active micro-goal summary (for header / trace inspector).
    pub active_goal_label: String,
    /// Rolling-window hand-craft counts per recipe (decays periodically so old
    /// recipes never overflow or permanently dominate Pain-ROI).
    pub recent_hand_crafts: BTreeMap<RecipeId, u64>,
    /// Rolling-window manual gofer trips per machine UID.
    pub recent_gofer_trips: BTreeMap<u32, u64>,
    /// Rolling-window manual mining ticks.
    pub recent_mine_ticks: u64,
    /// Last gofered `(source_uid, dest_uid, item)` for Day-1 Mojo Copycat-Crumb.
    pub last_gofer_hint: Option<(Option<u32>, u32, ItemId)>,
    /// Cooldown ticks before emitting another complaint bark.
    pub bark_cooldown: u16,
    /// Tick of last `Director` strategic re-evaluation (hysteresis).
    pub last_director_tick: u64,
    /// Locked automation recipe target (incumbency anti-thrash lock).
    pub locked_automation: Option<MachineId>,
    /// True once Isako has celebrated her very first connected belt.
    pub celebrated_first_belt: bool,
    /// Accumulated ticks waiting for next Depot export batch.
    pub depot_export_accum: u16,
    /// Ephemeral dependency breadcrumb recorded during `push_resolve_need`
    /// (for concise `Action: Windmill › Wood Plank › Chop Tree` HUD readout).
    #[serde(skip)]
    pub active_dep_chain: Vec<ItemId>,
    /// What the job in progress is collecting, and how much of it the current
    /// recipes take: not to be left on the floor, nor swept into the project.
    #[serde(default)]
    pub wanted: BTreeMap<ItemId, u32>,
    /// What Isako is doing, and what she is tired of doing.
    #[serde(default)]
    pub whims: Whims,
    /// Furnaces that have gone out, and since when.
    #[serde(default)]
    pub cold_since: BTreeMap<u32, u64>,
}

impl Brain {
    /// Initialize Day-1 `WorkerPool`: Isako with `chalk_pickaxe` + 2 starter Mojos.
    pub fn new(catalog: &Catalog, world: &World) -> Self {
        let start = world.zones.threshold;
        let mut workers = Vec::with_capacity(1 + usize::from(catalog.starter_kit.starter_mojos));
        workers.push(Worker {
            id: 0,
            kind: WorkerKind::Isako,
            pos: start,
            active_chat_pos: None,
            inventory: BTreeMap::new(),
            equipped_tool: Some(catalog.starter_kit.tool_item),
            active_craft: None,
            stack: Vec::new(),
            move_accum: 0,
            prev_in_living: world.zones.living.contains(start),
            threshold_ticks: 0,
        });
        for i in 0..catalog.starter_kit.starter_mojos {
            let mojo_pos = Pos::new(
                start.x.saturating_sub(u16::from(i) + 1),
                start.y.min(world.height.saturating_sub(1)),
            );
            workers.push(Worker {
                id: 1 + i,
                kind: WorkerKind::Mojo,
                pos: mojo_pos,
                active_chat_pos: None,
                inventory: BTreeMap::new(),
                equipped_tool: None,
                active_craft: None,
                stack: Vec::new(),
                move_accum: 0,
                prev_in_living: world.zones.living.contains(mojo_pos),
                threshold_ticks: 0,
            });
        }
        Self {
            workers,
            mode: DirectorMode::SpeedUpMacro,
            active_goal_label: "Bootstrap Smelter".to_string(),
            recent_hand_crafts: BTreeMap::new(),
            recent_gofer_trips: BTreeMap::new(),
            recent_mine_ticks: 0,
            last_gofer_hint: None,
            bark_cooldown: 0,
            last_director_tick: 0,
            locked_automation: None,
            celebrated_first_belt: false,
            depot_export_accum: 0,
            active_dep_chain: Vec::new(),
            wanted: BTreeMap::new(),
            whims: Whims::default(),
            cold_since: BTreeMap::new(),
        }
    }

    /// What Isako can use at the workbench: her pockets and the alcove's storage.
    fn at_bench(&self, catalog: &Catalog, world: &World, item: ItemId) -> u32 {
        self.workers[0]
            .count(item)
            .saturating_add(world.alcove_stock(catalog, item))
    }

    /// Take `qty` of `item` at the workbench, out of her pockets first.
    fn take_at_bench(&mut self, catalog: &Catalog, world: &mut World, item: ItemId, qty: u32) {
        let from_pocket = self.workers[0].take_item(item, qty);
        world.take_from_alcove(catalog, item, qty - from_pocket);
    }

    /// Hand a worker something they can't turn down. What doesn't fit lands on the
    /// floor beside them, or in the alcove's storage if there's no floor for it.
    fn give(&mut self, wid: usize, catalog: &Catalog, world: &mut World, item: ItemId, qty: u32) {
        let fits = qty.min(self.workers[wid].room_for(catalog, item));
        self.workers[wid].add_item(item, fits);
        let mut left = qty - fits;
        let pos = self.workers[wid].pos;
        if left > 0 && !world.zones.living.contains(pos) {
            left -= world.drop_floor_pile(pos, item, left);
            if left > 0
                && let Some(near) = world.find_drop_pos_for_pile(pos, item)
                && near.manhattan(pos) <= 3
            {
                left -= world.drop_floor_pile(near, item, left);
            }
        }
        world.store_in_alcove(catalog, item, left);
    }

    /// Pocket freshly mined ore and return how much was kept. Ore she is after is
    /// taken as long as it fits; anything else only if that leaves room for the
    /// rest of what she came for. What she can't carry is left behind as rubble.
    fn collect_ore(
        &mut self,
        wid: usize,
        catalog: &Catalog,
        world: &mut World,
        hit: (ItemId, u32),
        target: Option<ItemId>,
        still_needed: u32,
    ) -> u32 {
        let (item, qty) = hit;
        let w = &mut self.workers[wid];
        let mut room = w.room_for(catalog, item);
        if let Some(target) = target
            && target != item
            && w.kind == WorkerKind::Isako
        {
            room = room.saturating_sub(still_needed);
            let new_kinds = usize::from(w.count(item) == 0) + usize::from(w.count(target) == 0);
            if w.pockets(catalog).count() + new_kinds > POCKET_KINDS && w.count(item) == 0 {
                room = 0;
            }
        }
        let kept = qty.min(room);
        w.add_item(item, kept);
        if kept > 0 {
            *world.ledger.mined.entry(item).or_insert(0) += u64::from(kept);
        }
        kept
    }

    /// Queue a walk to put `items` down in the alcove.
    fn push_store_in_alcove(&mut self, catalog: &Catalog, world: &World, items: &[(ItemId, u32)]) {
        let Some((uid, _)) = world.alcove_storage(catalog) else {
            return;
        };
        self.push_put_down(Some(uid), world.workbench_pos(catalog), items);
    }

    /// Queue a walk to `pos` to put `items` into `machine_uid`, or on the floor.
    fn push_put_down(&mut self, machine_uid: Option<u32>, pos: Pos, items: &[(ItemId, u32)]) {
        let w = &mut self.workers[0];
        for &(item, qty) in items {
            w.stack.push(Task::Transfer {
                machine_uid,
                item,
                delta: qty as i32,
                as_fuel: false,
            });
        }
        w.stack.push(Task::MoveTo(pos));
    }

    /// Queue whatever it takes to have `qty` of `item`, which must be at the bench
    /// already, in hand.
    fn push_fetch_from_alcove(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        item: ItemId,
        qty: u32,
    ) -> bool {
        let missing = qty
            .min(POCKET_ITEMS)
            .saturating_sub(self.workers[0].count(item));
        if missing == 0 || self.make_room(catalog, world, item, missing) {
            return true;
        }
        let Some((uid, pos)) = world.alcove_storage(catalog) else {
            return false;
        };
        let take = self.trip_size(catalog, world, item, missing);
        let w = &mut self.workers[0];
        w.stack.push(Task::Transfer {
            machine_uid: Some(uid),
            item,
            delta: -(take as i32),
            as_fuel: false,
        });
        w.stack.push(Task::MoveTo(pos));
        true
    }

    /// How many of `item` to pick up when `missing` are needed: enough for every
    /// blueprint tile waiting for one, if they fit.
    fn trip_size(&self, catalog: &Catalog, world: &World, item: ItemId, missing: u32) -> u32 {
        let waiting = world
            .ghosts
            .values()
            .chain(world.kinetic_ghosts.values())
            .filter(|g| g.required_item(catalog) == Some(item))
            .count() as u32;
        missing
            .max(waiting)
            .min(self.workers[0].room_for(catalog, item))
    }

    /// If Isako can't pocket `qty` more of `item`, queue putting other things down
    /// and return `true`. What the current job doesn't want goes first, to the
    /// nearest storage (or the floor, if that's a long walk); the rest only goes to
    /// the alcove, where the workbench can still reach it.
    ///
    /// Every trip empties at least one pocket, so this can't go on forever.
    fn make_room(&mut self, catalog: &Catalog, world: &mut World, item: ItemId, qty: u32) -> bool {
        let w = &self.workers[0];
        let qty = qty.min(POCKET_ITEMS.saturating_sub(w.count(item)));
        if w.room_for(catalog, item) >= qty {
            return false;
        }
        let others: Vec<(ItemId, u32)> = w.pockets(catalog).filter(|&(id, _)| id != item).collect();
        let (wanted, unwanted): (Vec<_>, Vec<_>) = others
            .iter()
            .copied()
            .partition(|(id, _)| self.wanted.contains_key(id));
        let units = |items: &[(ItemId, u32)]| items.iter().map(|&(_, q)| q).sum::<u32>();
        let enough = !unwanted.is_empty()
            && units(&wanted) + w.count(item) + qty <= POCKET_ITEMS
            && wanted.len() < POCKET_KINDS;
        if !enough {
            self.push_store_in_alcove(catalog, world, &others);
            return !self.workers[0].stack.is_empty();
        }

        let here = w.pos;
        let accepted_by = |m: &crate::factory::world::MachineInstance| -> Vec<(ItemId, u32)> {
            unwanted
                .iter()
                .copied()
                .filter(|&(id, _)| m.accepts_input(catalog, id))
                .collect()
        };
        let nearest = world
            .machines
            .values()
            .filter(|m| world.is_storage(catalog, m) && !accepted_by(m).is_empty())
            .min_by_key(|m| (m.pos.manhattan(here), m.uid));
        let far = nearest.map_or(0, |m| m.pos.manhattan(here));
        if far > FAR_FROM_STORAGE
            && let Some(&(id, qty)) = unwanted.iter().max_by_key(|&&(_, q)| q)
            && let Some(spot) = world.find_drop_pos_for_pile(here, id)
            && spot.manhattan(here) <= far / 2
        {
            self.push_put_down(None, spot, &[(id, qty)]);
            return true;
        }
        if let Some(m) = nearest {
            let (uid, pos, items) = (m.uid, m.pos, accepted_by(m));
            self.push_put_down(Some(uid), pos, &items);
            return true;
        }
        false
    }

    /// Tally all items currently held by workers (inventory + tools + in-progress hand-crafts)
    /// for [`World::assert_conservation`].
    pub fn conservation_counts(&self) -> BTreeMap<ItemId, u64> {
        let mut counts: BTreeMap<ItemId, u64> = BTreeMap::new();
        for w in &self.workers {
            for (&id, &qty) in &w.inventory {
                *counts.entry(id).or_insert(0) += u64::from(qty);
            }
            if let Some(tool) = w.equipped_tool {
                *counts.entry(tool).or_insert(0) += 1;
            }
            if let Some(ac) = &w.active_craft {
                for &(id, qty) in &ac.held_inputs {
                    *counts.entry(id).or_insert(0) += u64::from(qty);
                }
            }
        }
        counts
    }

    /// Step the Dual-Track Director, automated ChatMiners, ProjectEscrow sweeps,
    /// and every worker in `WorkerPool` by 1 tick (`4 Hz`).
    pub fn step(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        quarry: &mut ChatQuarry,
        chat_rows: &[ChatScanRow],
        depot: &mut dyn DepotBridge,
        rng: &mut impl Rng,
    ) {
        self.bark_cooldown = self.bark_cooldown.saturating_sub(1);

        // Advance chalk reveal sweep cursor strictly +1 tile per tick across both
        // ghost planes (and reset cleanly to 0 whenever no ghosts remain).
        let total_ghosts = world.total_ghosts();
        if total_ghosts == 0 {
            world.chalk_revealed = 0;
            world.ghost_order.clear();
        } else if usize::from(world.chalk_revealed) < total_ghosts {
            world.chalk_revealed = world
                .chalk_revealed
                .saturating_add(1)
                .min(total_ghosts as u16);
        }

        // Decay rolling-window telemetry every 240 ticks (60s) so early recipes
        // never overflow or dominate Pain-ROI permanently.
        if world.tick > 0 && world.tick.is_multiple_of(240) {
            for v in self.recent_hand_crafts.values_mut() {
                *v /= 2;
            }
            for v in self.recent_gofer_trips.values_mut() {
                *v /= 2;
            }
            self.recent_mine_ticks /= 2;
        }

        // Step autonomous West-Edge ChatMiner rigs (Gantry / Brass Gantry).
        self.step_chat_miners(catalog, world, quarry, chat_rows);

        // Step Slipstream Depot batch exports & continuous surplus sweep into ProjectEscrow.
        self.step_depot_and_escrow(catalog, world, depot);

        // Ensure macro_project is initialized once Night-1 T1 core is running.
        self.ensure_macro_project(catalog, world);

        // Re-evaluate Dual-Track Director on boundaries, active emergencies, or every 20 ticks (5s).
        let isako_idle = self.workers.first().is_some_and(|w| w.stack.is_empty());
        if isako_idle
            || self.mode == DirectorMode::Emergency
            || world.tick.saturating_sub(self.last_director_tick) >= 20
        {
            self.run_director(catalog, world, depot);
            self.last_director_tick = world.tick;
        }

        let env_beauty = self
            .workers
            .first()
            .map_or(0, |isako| world.beauty_at(catalog, isako.pos));
        self.whims.tick(world.tick, env_beauty);
        self.cold_since
            .retain(|uid, _| world.machines.get(uid).is_some_and(|m| is_cold(catalog, m)));
        for m in world.machines.values().filter(|m| is_cold(catalog, m)) {
            self.cold_since.entry(m.uid).or_insert(world.tick);
        }

        // Assign tasks to any idle worker in the unified pool (Isako first, then Mojos).
        let n_workers = self.workers.len();
        for wid in 0..n_workers {
            if self.workers[wid].stack.is_empty() {
                if self.workers[wid].kind == WorkerKind::Isako {
                    self.assign_isako_task(catalog, world);
                } else {
                    self.assign_mojo_task(wid, catalog, world, rng);
                }
            }
            self.step_worker(wid, catalog, world, quarry, chat_rows);
            if wid == 0 {
                world.shade = self.workers[0].stack.iter().find_map(|t| match t {
                    Task::Laze { pos, .. } => match world.seat_at(*pos) {
                        Some(Seat::Tree(tree)) => Some(tree),
                        _ => None,
                    },
                    _ => None,
                });
            }
            let now_in_living = world.zones.living.contains(self.workers[wid].pos);
            if now_in_living != self.workers[wid].prev_in_living {
                self.workers[wid].prev_in_living = now_in_living;
                self.workers[wid].threshold_ticks = 2;
            } else {
                self.workers[wid].threshold_ticks =
                    self.workers[wid].threshold_ticks.saturating_sub(1);
            }
        }

        // If an emergency just cleared during `step_worker` (e.g. final `DeconstructSurface`
        // dismantled on this tick), refresh Director immediately so zero stale emergency
        // label can ever leak into `snapshot_output` or `action_chain`!
        if self.mode == DirectorMode::Emergency
            && !world.networks.iter().any(|n| n.overstressed)
            && !world
                .ghosts
                .values()
                .any(|g| matches!(g, GhostOp::DeconstructSurface))
        {
            self.run_director(catalog, world, depot);
            self.last_director_tick = world.tick;
        }
    }

    fn step_chat_miners(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        quarry: &mut ChatQuarry,
        chat_rows: &[ChatScanRow],
    ) {
        let uids: Vec<u32> = world.machines.keys().copied().collect();
        for uid in uids {
            let Some((kind, pos, target_ore, net_id, disabled)) = world
                .machines
                .get(&uid)
                .map(|m| (m.kind, m.pos, m.target_ore, m.network_id, m.disabled))
            else {
                continue;
            };
            if disabled {
                continue;
            }
            let def = catalog.machine(kind);
            let MachineBehavior::ChatMiner {
                vein_mult,
                period_ticks,
                deep_bore_q8,
            } = def.behavior
            else {
                continue;
            };
            let net = world
                .networks
                .get(usize::from(net_id))
                .copied()
                .unwrap_or_default();
            if net.overstressed || net.rpm_tier == 0 {
                continue;
            }
            let Some(m) = world.machines.get_mut(&uid) else {
                continue;
            };
            let out_total: u32 = m.outputs.values().copied().sum();
            if out_total >= 32 {
                m.blocked_ticks = m.blocked_ticks.saturating_add(1);
                continue;
            }
            if m.miner_cooldown > 0 {
                m.miner_cooldown -= 1;
                continue;
            }
            m.miner_cooldown = period_ticks.saturating_sub(1);
            if let Some(hit) =
                quarry.mine_strike(catalog, chat_rows, target_ore, vein_mult, deep_bore_q8)
            {
                *m.outputs.entry(hit.item).or_insert(0) += hit.qty;
                *world.ledger.mined.entry(hit.item).or_insert(0) += u64::from(hit.qty);
                world.push_fx(
                    pos,
                    FxKind::Strike {
                        chat_cell: hit.chat_cell,
                    },
                    2,
                );
            }
        }
    }

    fn step_depot_and_escrow(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        depot: &mut dyn DepotBridge,
    ) {
        // 1. Sweep surplus above operational_reserve into active ProjectEscrow!
        if let Some(mut escrow) = world.macro_project.take() {
            let needed_items: Vec<(ItemId, u32)> = escrow
                .required
                .keys()
                .filter_map(|&id| {
                    let rem = escrow.remaining(id);
                    (rem > 0).then_some((id, rem))
                })
                .collect();

            for (item, mut rem) in needed_items {
                let staged = self.wanted.get(&item).copied().unwrap_or(0);
                // Keep one workshop-wide operational reserve (not duplicated per crate)
                // so surplus dropped into a floor Storage Crate sweeps cleanly into escrow.
                let mut keep = operational_reserve(catalog, item).max(staged);
                // Sweep surplus from the alcove and Storage crates (keeps belts moving!).
                for m in world.machines.values_mut() {
                    if rem == 0 {
                        break;
                    }
                    if !matches!(
                        catalog.machine(m.kind).behavior,
                        MachineBehavior::Storage { .. } | MachineBehavior::DepotPort { .. }
                    ) && m.kind != catalog.starter_kit.workbench_machine
                    {
                        continue;
                    }
                    let have = m.inputs.get(&item).copied().unwrap_or(0);
                    let held_back = have.min(keep);
                    keep -= held_back;
                    let take = (have - held_back).min(rem);
                    if take > 0 {
                        if let Some(slot) = m.inputs.get_mut(&item) {
                            *slot -= take;
                        }
                        *escrow.delivered.entry(item).or_insert(0) += take;
                        rem -= take;
                    }
                }
                // Pull from off-screen Vault if available.
                if rem > 0 && depot.available(catalog, item) > 0 {
                    let pulled = depot.import_item(catalog, item, rem.min(32));
                    if pulled > 0 {
                        *world.ledger.depot_imported.entry(item).or_insert(0) += u64::from(pulled);
                        *escrow.delivered.entry(item).or_insert(0) += pulled;
                    }
                }
            }

            if escrow.is_complete() {
                self.complete_milestone(catalog, world, depot, escrow);
            } else {
                world.macro_project = Some(escrow);
            }
        }

        // 2. Periodic DepotPort surplus export -> Vault + credit_scrip.
        self.depot_export_accum = self.depot_export_accum.saturating_add(1);
        if self.depot_export_accum >= 40 {
            self.depot_export_accum = 0;
            let mut exported_any: Vec<(ItemId, u32)> = Vec::new();
            for m in world.machines.values_mut() {
                let MachineBehavior::DepotPort { batch_size } = catalog.machine(m.kind).behavior
                else {
                    continue;
                };
                let candidates: Vec<(ItemId, u32)> = m
                    .inputs
                    .iter()
                    .filter(|&(&id, &q)| catalog.item(id).tradeable && q >= u32::from(batch_size))
                    .map(|(&id, &q)| (id, q))
                    .collect();
                for (id, _) in candidates {
                    let take = u32::from(batch_size);
                    if let Some(slot) = m.inputs.get_mut(&id)
                        && *slot >= take
                    {
                        *slot -= take;
                        exported_any.push((id, take));
                    }
                }
            }
            for (id, qty) in exported_any {
                let credits = depot.export_item(catalog, id, qty);
                *world.ledger.depot_exported.entry(id).or_insert(0) += u64::from(qty);
                if credits > 0
                    && let Some(isako) = self.workers.first_mut()
                {
                    isako.add_item(catalog.credit_item, credits);
                    *world
                        .ledger
                        .recipe_out
                        .entry(catalog.credit_item)
                        .or_insert(0) += u64::from(credits);
                }
            }
        }
    }

    fn complete_milestone(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        depot: &mut dyn DepotBridge,
        escrow: ProjectEscrow,
    ) {
        let ms = catalog.milestone(escrow.milestone);
        // Delivered escrow items are permanently consumed by the completed milestone/relay.
        for (&id, &qty) in &escrow.delivered {
            *world.ledger.relay_sent.entry(id).or_insert(0) += u64::from(qty);
            if ms.relay_scalable {
                depot.record_relay(catalog, id, qty);
            }
        }
        world.completed_milestones.insert(escrow.milestone);

        let grant_prop = |world: &mut World, slug: &str| {
            let Some(pid) = catalog.prop_id(slug) else {
                return;
            };
            let prop = catalog.prop(pid);
            if let Some(&cur_id) = world.living_props.get(&prop.slot)
                && catalog.prop(cur_id).tier >= prop.tier
            {
                return;
            }
            if let Some(old_item) = world.install_living_prop(catalog, pid, None) {
                world.store_in_alcove(catalog, old_item, 1);
            }
            *world.ledger.recipe_out.entry(prop.item).or_insert(0) += 1;
            world.record_build(catalog.item(prop.item).name.clone(), false);
        };

        match ms.kind {
            MilestoneKind::ToolUnlock(tool_item) => {
                if let Some(isako) = self.workers.first_mut() {
                    if let Some(old_tool) = isako.equipped_tool.replace(tool_item) {
                        world.store_in_alcove(catalog, old_tool, 1);
                    }
                    *world.ledger.recipe_out.entry(tool_item).or_insert(0) += 1;
                }
                world.record_build(catalog.item(tool_item).name.clone(), false);
            }
            MilestoneKind::MachineUnlock(mid) => {
                world.unlocked_machines.insert(mid);
                if ms.slug == "unlock_steam_boiler" {
                    grant_prop(world, "electric_strip_light");
                }
            }
            MilestoneKind::ItemUnlock(_) => {}
            MilestoneKind::MojoUpgrade(tier) => {
                world.mojo_tier = world.mojo_tier.max(tier);
                if tier == MojoTier::Builder && self.workers.len() < 4 {
                    let start = world.zones.threshold;
                    self.workers.push(Worker {
                        id: self.workers.len() as WorkerId,
                        kind: WorkerKind::Mojo,
                        pos: start,
                        active_chat_pos: None,
                        inventory: BTreeMap::new(),
                        equipped_tool: None,
                        active_craft: None,
                        stack: Vec::new(),
                        move_accum: 0,
                        prev_in_living: world.zones.living.contains(start),
                        threshold_ticks: 0,
                    });
                }
                if tier == MojoTier::Builder {
                    grant_prop(world, "mojo_cushion");
                }
                world.record_build(format!("Mojo {tier:?}"), false);
            }
            MilestoneKind::RoomCarveOut(rt) => {
                world.room_tier = world.room_tier.max(rt);
                world.zones = world.fitted_zones(catalog);
                world.relocate_workbench_into_living(catalog);
                world.prune_invalid_ghosts(catalog);
                world.record_build(format!("Room Tier {rt}"), false);
            }
            MilestoneKind::PropGrant(prop_id) => {
                let prop = catalog.prop(prop_id);
                grant_prop(world, &prop.slug);
                if ms.slug == "forge_studio_comforts" {
                    grant_prop(world, "brass_kettle_bar");
                } else if ms.slug == "forge_sanctum_rig" {
                    grant_prop(world, "mini_fridge");
                    grant_prop(world, "retro_crt_tv");
                }
            }
            MilestoneKind::RelayStage(stage) => {
                if stage == 4 {
                    grant_prop(world, "relay_globe");
                }
                world.record_build(format!("Relay Stage {stage}"), false);
            }
        }
        self.active_goal_label = format!("Completed {}", ms.name);
    }

    fn ensure_macro_project(&mut self, catalog: &Catalog, world: &mut World) {
        if world.macro_project.is_some() {
            return;
        }
        // Start multi-night milestones once basic Smelter + Press + Assembler exist.
        let has_basics = catalog
            .machine_id("burner_smelter")
            .is_some_and(|m| world.machine_count(m) > 0)
            && catalog
                .machine_id("mechanical_press")
                .is_some_and(|m| world.machine_count(m) > 0)
            && catalog
                .machine_id("deployer_assembler")
                .is_some_and(|m| world.machine_count(m) > 0);
        if !has_basics {
            return;
        }
        if let Some(next_ms) = catalog
            .milestones
            .iter()
            .find(|ms| !world.completed_milestones.contains(&ms.id))
        {
            let mut required = BTreeMap::new();
            for &(id, qty) in &next_ms.bom {
                required.insert(id, qty);
            }
            world.macro_project = Some(ProjectEscrow {
                milestone: next_ms.id,
                required,
                delivered: BTreeMap::new(),
                site_pos: world.workbench_pos(catalog),
            });
        }
    }

    /// Dual-Track Director: Emergency -> Pain-ROI SpeedUpMacro -> LifeAndUpkeep.
    fn run_director(&mut self, catalog: &Catalog, world: &mut World, _depot: &dyn DepotBridge) {
        // 1. Emergency: kinetic overstress (scoped strictly to actually overstressed networks!).
        if world.networks.iter().any(|n| n.overstressed) {
            self.mode = DirectorMode::Emergency;
            self.active_goal_label = "Recover Kinetic Overstress".to_string();
            // Temporarily disable highest-SU consumer ON an overstressed network.
            if let Some(uid) = world
                .machines
                .values()
                .filter(|m| {
                    !m.disabled
                        && catalog.machine(m.kind).power_draw_su > 0
                        && world
                            .networks
                            .get(usize::from(m.network_id))
                            .is_some_and(|n| n.overstressed)
                })
                .max_by_key(|m| catalog.machine(m.kind).power_draw_su)
                .map(|m| m.uid)
                && let Some(m) = world.machines.get_mut(&uid)
            {
                m.disabled = true;
            }
            // If any kinetic machine is isolated on a 0-SU network while generators exist,
            // self-heal by re-routing missing underfloor shafts!
            let has_gen = world.machines.values().any(|m| {
                matches!(
                    catalog.machine(m.kind).behavior,
                    MachineBehavior::Generator { .. }
                )
            });
            if has_gen && world.kinetic_ghosts.is_empty() {
                repair_disconnected_kinetics(catalog, world);
            }
            if self.bark_cooldown == 0 {
                let pos = self.workers.first().map(|w| w.pos).unwrap_or_default();
                world.emit_bark(catalog, pos, BarkEvent::Overstress);
                self.bark_cooldown = 120;
            }
            return;
        }
        // Re-enable disabled machines once SU headroom is restored, or repair disconnected shafts.
        let mut any_disconnected = false;
        for m in world.machines.values_mut() {
            let draw = catalog.machine(m.kind).power_draw_su;
            if draw == 0 {
                continue;
            }
            let net = world
                .networks
                .get(usize::from(m.network_id))
                .copied()
                .unwrap_or_default();
            if m.disabled && net.supply_su >= net.demand_su.saturating_add(draw) {
                m.disabled = false;
            } else if net.supply_su == 0 {
                any_disconnected = true;
            }
        }
        if any_disconnected
            && world.kinetic_ghosts.is_empty()
            && world.machines.values().any(|m| {
                matches!(
                    catalog.machine(m.kind).behavior,
                    MachineBehavior::Generator { .. }
                )
            })
        {
            repair_disconnected_kinetics(catalog, world);
        }

        if world
            .ghosts
            .values()
            .any(|g| matches!(g, GhostOp::DeconstructSurface))
        {
            self.mode = DirectorMode::Emergency;
            self.active_goal_label = "Evacuate Clipped Machines".to_string();
            return;
        }

        // 2. If active ghosts exist on either plane, finish building them (DepotPort -> Generator -> Shaft -> Machine -> Belt),
        //    always deriving `active_goal_label` from live ghosts so no emergency or prior label can ever stick!
        if !world.ghosts.is_empty() || !world.kinetic_ghosts.is_empty() {
            self.mode = DirectorMode::SpeedUpMacro;
            self.active_goal_label = derive_active_ghost_label(catalog, world);
            return;
        }

        // 3. In-place upgrade check (`upgrade_from` machines & express belts).
        if self.queue_in_place_upgrades(catalog, world) {
            self.mode = DirectorMode::SpeedUpMacro;
            self.active_goal_label = derive_active_ghost_label(catalog, world);
            return;
        }

        // 4. Pain-ROI Automation Scoring (emergently builds Smelter -> Trade Post -> Press ->
        //    Belts -> Assembler -> 2nd Windmill / Crusher + Dual Smelters / Sawmill).
        if let Some((_goal_name, nodes, nets)) =
            self.select_next_automation_blueprint(catalog, world)
        {
            let belt_item = if world
                .completed_milestones
                .iter()
                .any(|&id| catalog.milestone(id).slug == "unlock_express_bus")
            {
                catalog.express_belt_item
            } else {
                catalog.belt_t1_item
            };
            let report = plan_blueprint(catalog, world, nodes, &nets, belt_item);
            if report.ghosts_emitted > 0 {
                self.mode = DirectorMode::SpeedUpMacro;
                self.active_goal_label = derive_active_ghost_label(catalog, world);
                return;
            }
        }

        // 4. Life & Upkeep: cheap Night-1 furniture & snacks when core line is humming.
        self.mode = DirectorMode::LifeAndUpkeep;
        if let Some(escrow) = &world.macro_project {
            let ms = catalog.milestone(escrow.milestone);
            self.active_goal_label = format!("{} ({}%)", ms.name, escrow.progress_bps() / 100);
        } else {
            self.active_goal_label = "Tend Workshop".to_string();
        }
    }

    /// Algorithmic Pain-ROI candidate selector (zero hardcoded script — scores
    /// recipes from `catalog.ron` `hand_ticks` vs `machine_ticks` + rolling demand).
    fn select_next_automation_blueprint(
        &mut self,
        catalog: &Catalog,
        world: &World,
    ) -> Option<(String, Vec<PlannedNode>, Vec<PlannedNet>)> {
        let mut nodes: Vec<PlannedNode> = Vec::new();
        let mut nets: Vec<PlannedNet> = Vec::new();

        // Keep all currently placed non-workbench machines in the plan.
        let mut machine_to_node: BTreeMap<u32, usize> = BTreeMap::new();
        for (&uid, m) in &world.machines {
            if m.kind == catalog.starter_kit.workbench_machine {
                continue;
            }
            let layer = match catalog.machine(m.kind).behavior {
                MachineBehavior::ChatMiner { .. } | MachineBehavior::Generator { .. } => 0,
                MachineBehavior::Processor { .. } => 1,
                MachineBehavior::Storage { .. } | MachineBehavior::DepotPort { .. } => 2,
                MachineBehavior::Utility { .. } => 0,
            };
            let idx = nodes.len();
            nodes.push(PlannedNode {
                kind: m.kind,
                recipe: m.recipe,
                target_ore: m.target_ore,
                layer,
            });
            machine_to_node.insert(uid, idx);
        }

        // Score every unlocked Processor archetype by rolling Pain-ROI in u64,
        // strictly filtering to recipes whose inputs are producible with currently unlocked machines!
        let producible = world.producible_items(catalog);
        let mut best_candidate: Option<(u64, MachineId, RecipeId, u8)> = None;
        for m in &catalog.machines {
            if !world.unlocked_machines.contains(&m.id) {
                continue;
            }
            let MachineBehavior::Processor { craft_tag, .. } = m.behavior else {
                continue;
            };
            if world.machine_count(m.id) > 0 {
                continue;
            }
            // Pick highest-ROI continuous recipe served by this processor tag whose
            // inputs are producible (skip one-off buildings/tools/props so newly
            // built Assemblers start on a steady intermediate like cogwheels).
            for r in catalog.recipes.iter().filter(|r| {
                r.craft_tag == craft_tag
                    && r.inputs.iter().all(|(id, _)| producible.contains(id))
                    && r.outputs
                        .iter()
                        .any(|&(oid, _)| !is_one_off_item(catalog, oid))
            }) {
                // Only consider charcoal kiln (`2 wood_log -> 1 coal`) when coal's marginal
                // scarcity actually justifies burning wood (`mv(coal) > 2 * mv(wood_log)`).
                if r.slug == "smelt_charcoal"
                    && !should_burn_wood_for_charcoal(catalog, world, &self.workers)
                {
                    continue;
                }
                // Only treat `hand_ticks: None` as a 999-tick machine-only unlock when
                // the output item has NO non-market hand-craftable alternative (so T2
                // `craft_belt_synthetic` doesn't masquerade as a must-have unlock over
                // `press_iron_sheet` while T1 `craft_belt_segment` exists!).
                let hand = if let Some(ht) = r.hand_ticks {
                    u64::from(ht)
                } else {
                    let out_item = r.outputs[0].0;
                    catalog
                        .recipes_producing(out_item)
                        .filter(|alt| {
                            alt.craft_tag != catalog.trade_tag
                                && alt.craft_tag != catalog.depot_order_tag
                                && alt.slug != "hand_pan_iron"
                        })
                        .filter_map(|alt| alt.hand_ticks)
                        .min()
                        .map_or(999, u64::from)
                };
                let gain = hand.saturating_sub(u64::from(r.machine_ticks));
                let rolling = self.recent_hand_crafts.get(&r.id).copied().unwrap_or(0) + 1;
                let machine_cost = self.estimate_hand_ticks(catalog, m.item, 1).max(1);
                let mut roi = gain.saturating_mul(rolling).saturating_mul(100) / machine_cost;
                // Machine-only T1 recipes (smelting) get strong natural dominance without hardcoding.
                if hand == 999 && r.tier <= 1 {
                    roi = roi.saturating_mul(4);
                }
                // Favor T1 bootstrap before T2/T3 while floor is small.
                roi /= u64::from(r.tier.max(1));
                if self.locked_automation == Some(m.id) {
                    roi = roi.saturating_mul(2);
                }
                if best_candidate.is_none_or(|(b, _, _, _)| roi > b) {
                    best_candidate = Some((roi, m.id, r.id, r.tier.min(3)));
                }
            }
        }

        // Build cheap 0-SU Trade Post early (right after Smelter) so leather & sail_cloth
        // are available for Windmill and Belts!
        if let Some(tp_id) = catalog.machine_id("trade_post")
            && world.unlocked_machines.contains(&tp_id)
            && world.machine_count(tp_id) == 0
            && catalog
                .machine_id("burner_smelter")
                .is_some_and(|s| world.machine_count(s) > 0)
        {
            nodes.push(PlannedNode {
                kind: tp_id,
                recipe: None,
                target_ore: None,
                layer: 2,
            });
            return Some(("Build Trade Post".to_string(), nodes, nets));
        }

        // Route the initial `Smelter -> Press` conveyor belt once the core T1 trio
        // (`Smelter + Press + Assembler`) is up — before expanding to a 2nd Windmill —
        // so the Assembler immediately stamps out the belts!
        if world.belt_count() == 0
            && catalog
                .machine_id("deployer_assembler")
                .is_some_and(|a| world.machine_count(a) > 0)
        {
            let smelter_node = nodes
                .iter()
                .position(|n| catalog.machine(n.kind).slug == "burner_smelter");
            let press_node = nodes
                .iter()
                .position(|n| catalog.machine(n.kind).slug == "mechanical_press");
            if let (Some(sn), Some(pn)) = (smelter_node, press_node)
                && let Some(ingot) = catalog.item_id("iron_ingot")
            {
                nets.push(PlannedNet {
                    src: sn,
                    dst: pn,
                    item: ingot,
                });
                return Some(("Route Smelter -> Press Belt".to_string(), nodes, nets));
            }
        }

        // Multi-machine scaling: add a 2nd Windmill when kinetic SU headroom gets tight!
        let (total_supply, total_demand) = world.networks.iter().fold((0u32, 0u32), |(s, d), n| {
            (s.saturating_add(n.supply_su), d.saturating_add(n.demand_su))
        });
        if total_supply > 0
            && total_demand.saturating_add(16) > total_supply
            && let Some(wind_id) = catalog.machine_id("windmill")
            && world.machine_count(wind_id) < 2
            && catalog
                .machine_id("coal_flywheel")
                .is_none_or(|f| !world.unlocked_machines.contains(&f))
        {
            nodes.push(PlannedNode {
                kind: wind_id,
                recipe: None,
                target_ore: None,
                layer: 0,
            });
            return Some(("Expand Kinetic Windmill".to_string(), nodes, nets));
        }

        // Multi-machine scaling: once Millstone Crusher is up, add a 2nd Burner Smelter
        // (1 Crusher -> 2 Smelters ratio!) and route crushed iron across both!
        if let Some(crusher_id) = catalog.machine_id("millstone_crusher")
            && let Some(smelter_id) = catalog.machine_id("burner_smelter")
            && world.machine_count(crusher_id) > 0
            && world.machine_count(smelter_id) == 1
        {
            let crushed_recipe = catalog
                .recipes
                .iter()
                .find(|r| r.slug == "smelt_iron_crushed")
                .map(|r| r.id);
            let new_idx = nodes.len();
            nodes.push(PlannedNode {
                kind: smelter_id,
                recipe: crushed_recipe,
                target_ore: None,
                layer: 1,
            });
            if let Some(cn) = nodes.iter().position(|n| n.kind == crusher_id)
                && let Some(ci) = catalog.item_id("crushed_iron")
            {
                nets.push(PlannedNet {
                    src: cn,
                    dst: new_idx,
                    item: ci,
                });
            }
            return Some(("Add 2nd Smelter (Crusher 1:2)".to_string(), nodes, nets));
        }

        // Keep a workshop Storage Crate close to the Assembler/production floor so Isako
        // and Mojos don't ferry ingredients across the map (also handles existing saves
        // whose only crate sits far away in EastDock, or when the nearby crate fills up).
        if let Some(crate_id) = catalog.machine_id("storage_crate")
            && let Some(asm_pos) = catalog
                .machine_id("deployer_assembler")
                .and_then(|aid| world.machines.values().find(|m| m.kind == aid))
                .map(|m| m.pos)
        {
            let crate_slots = match catalog.machine(crate_id).behavior {
                MachineBehavior::Storage { slots, .. } => usize::from(slots),
                _ => 8,
            };
            let nearby_crates: Vec<_> = world
                .machines
                .values()
                .filter(|m| m.kind == crate_id && m.pos.manhattan(asm_pos) <= 30)
                .collect();
            let need_nearby_crate = nearby_crates.is_empty()
                || (nearby_crates.len() < 2
                    && nearby_crates
                        .iter()
                        .all(|m| m.inputs.values().filter(|&&q| q > 0).count() + 1 >= crate_slots));
            if need_nearby_crate && world.machine_count(crate_id) < 3 {
                nodes.push(PlannedNode {
                    kind: crate_id,
                    recipe: None,
                    target_ore: None,
                    layer: 1,
                });
                return Some(("Build Workshop Storage Crate".to_string(), nodes, nets));
            }
        }

        // Add autonomous ChatMiner / DepotPort as soon as unlocked.
        for slug in ["gantry_rig", "slipstream_depot"] {
            if let Some(mid) = catalog.machine_id(slug)
                && world.unlocked_machines.contains(&mid)
                && world.machine_count(mid) == 0
            {
                let target_ore = if slug == "gantry_rig" {
                    catalog.item_id("iron_ore")
                } else {
                    None
                };
                nodes.push(PlannedNode {
                    kind: mid,
                    recipe: None,
                    target_ore,
                    layer: if slug == "gantry_rig" { 0 } else { 2 },
                });
                return Some((format!("Build {}", catalog.machine(mid).slug), nodes, nets));
            }
        }

        if let Some((_, mid, rid, layer)) = best_candidate {
            self.locked_automation = Some(mid);
            let new_idx = nodes.len();
            nodes.push(PlannedNode {
                kind: mid,
                recipe: Some(rid),
                target_ore: None,
                layer,
            });
            // Connect any existing upstream producer matching an input of `rid` once
            // the Assembler is up (so Day-1 Mechanical Press can feed the Assembler
            // build before laying 12+ belt segments across the floor).
            if catalog
                .machine_id("deployer_assembler")
                .is_some_and(|a| world.machine_count(a) > 0)
            {
                let rdef = catalog.recipe(rid);
                for &(in_item, _) in &rdef.inputs {
                    if let Some(src_idx) = nodes.iter().position(|n| {
                        n.recipe.is_some_and(|sr| {
                            catalog
                                .recipe(sr)
                                .outputs
                                .iter()
                                .any(|&(o, _)| o == in_item)
                        })
                    }) {
                        nets.push(PlannedNet {
                            src: src_idx,
                            dst: new_idx,
                            item: in_item,
                        });
                    }
                }
            }
            let _ = machine_to_node;
            return Some((
                format!("Automate {}", catalog.recipe(rid).slug),
                nodes,
                nets,
            ));
        }

        None
    }

    fn estimate_hand_ticks(&self, catalog: &Catalog, item: ItemId, qty: u32) -> u64 {
        let Some(r) = catalog
            .recipes_producing(item)
            .find(|r| r.hand_ticks.is_some())
        else {
            return u64::from(qty) * 40;
        };
        let base = u64::from(r.hand_ticks.unwrap_or(24));
        let in_sum: u64 = r
            .inputs
            .iter()
            .map(|&(id, iq)| u64::from(iq) * if catalog.item(id).tier == 0 { 4 } else { 20 })
            .sum();
        base.saturating_add(in_sum).saturating_mul(u64::from(qty))
    }

    /// Decide what Isako does next, and queue the first steps of it.
    ///
    /// Two things aren't up for debate: emptying overfull pockets, and clearing
    /// machines out of a workshop that got smaller. Everything else is weighed.
    fn assign_isako_task(&mut self, catalog: &Catalog, world: &mut World) {
        self.active_dep_chain.clear();
        // Pockets fuller than they should be (from a save older than the limit): put it
        // all away first.
        let held: Vec<(ItemId, u32)> = self.workers[0].pockets(catalog).collect();
        if held.len() > POCKET_KINDS || self.workers[0].carried_total(catalog) > POCKET_ITEMS {
            self.push_store_in_alcove(catalog, world, &held);
            if !self.workers[0].stack.is_empty() {
                return;
            }
        }
        let evacuating = world
            .ghosts
            .values()
            .any(|g| matches!(g, GhostOp::DeconstructSurface));
        if evacuating && self.start_chore(Chore::Build, catalog, world) {
            self.whims.doing = Some(Chore::Build);
            return;
        }

        self.chalk_out_bridge(catalog, world);
        world.wear_paths();
        self.chalk_out_bench(catalog, world);
        world.ensure_flowerbed();
        let mut options: Vec<(u64, Chore)> = self
            .chores(catalog, world)
            .into_iter()
            .map(|(chore, worth)| (self.whims.appeal(chore, worth), chore))
            .collect();
        options.sort_by_key(|&(appeal, _)| std::cmp::Reverse(appeal));
        for (appeal, chore) in options {
            self.active_dep_chain.clear();
            self.whims.under_way = true;
            if self.start_chore(chore, catalog, world) && !self.workers[0].stack.is_empty() {
                if self.whims.doing != Some(chore) {
                    tracing::debug!(?chore, appeal, "isako: changed her mind");
                    self.whims.doing = Some(chore);
                }
                return;
            }
        }
        self.whims.under_way = false;
    }

    /// Everything Isako could do now, and what it is worth to the workshop.
    fn chores(&self, catalog: &Catalog, world: &World) -> Vec<(Chore, u64)> {
        let mut chores = Vec::new();
        let has = |slug: &str| {
            catalog
                .machine_id(slug)
                .is_some_and(|m| world.machine_count(m) > 0)
        };
        let ghosts = || world.ghosts.values().chain(world.kinetic_ghosts.values());
        if let Some(priority) = ghosts().map(|g| g.build_priority(catalog)).min() {
            let new = ghosts().any(|g| {
                matches!(g, GhostOp::BuildMachine { kind, .. } if world.machine_count(*kind) == 0)
            });
            let first_belt =
                world.belt_count() == 0 && ghosts().any(|g| matches!(g, GhostOp::BuildBelt { .. }));
            let worth = if priority <= 4 {
                1_000
            } else if first_belt {
                800
            } else {
                600
            };
            chores.push((Chore::Build, if new { worth * 3 / 2 } else { worth }));
        }
        let beauty = u64::from(self.whims.beauty_need);
        let living_beauty = u64::from(world.living_beauty(catalog));
        let bed_beauty = u64::from(world.flowerbed_beauty());
        let bed_work = world.flowerbed_work();
        let bed_in_order = world.has_flowerbed() && bed_work.is_none() && bed_beauty >= 30;
        let has_market = has("trade_post") || has("slipstream_depot");
        let mut has_beauty_work = false;

        if has("mechanical_press") && next_living_prop(catalog, world, &self.workers).is_some() {
            chores.push((Chore::Furnish, 700 + (beauty * 3) / 4));
            has_beauty_work = true;
        }
        if world.find_prop_to_rearrange(catalog).is_some() {
            let invalid_bonus = if world.invalid_living_prop_count(catalog) > 0 {
                300
            } else {
                0
            };
            chores.push((Chore::Rearrange, 620 + invalid_bonus + (beauty * 3) / 4));
            has_beauty_work = true;
        }
        let unplanked = world.unplanked_living_count();
        if has("mechanical_press") && unplanked > 0 {
            let planks =
                total_available_stock(catalog, world, &self.workers, catalog.wood_plank_item);
            let logs = total_available_stock(catalog, world, &self.workers, catalog.wood_log_item);
            let ready_normally = has("deployer_assembler")
                && (planks >= 4 || (has("sawmill") && logs >= 4) || logs >= 8);
            let ready_for_beauty =
                beauty >= 300 && (planks >= 1 || logs >= 2 || world.find_mature_tree().is_some());
            if ready_normally || ready_for_beauty {
                let laid = world.living_planks.len() as u64;
                chores.push((
                    Chore::Flooring,
                    diminishing(640, 32, laid).max(300) + (beauty * 3) / 4,
                ));
                has_beauty_work = true;
            }
        }
        if let Some(work) = bed_work {
            let can_do = match work {
                FlowerbedAction::Weed(_) | FlowerbedAction::Thin(_) => true,
                FlowerbedAction::Plant(_, _) => {
                    has_market || self.at_bench(catalog, world, catalog.flower_seed_item) > 0
                }
            };
            if can_do {
                let messiness = 100u64.saturating_sub(bed_beauty) * 2;
                chores.push((Chore::Garden, 220 + messiness + (beauty * 3) / 4));
                has_beauty_work = true;
            }
        }
        let trees = world.tree_count() as u64;
        let logs = total_available_stock(catalog, world, &self.workers, catalog.wood_log_item);
        let mut grove = 0;
        if trees < 8 && self.at_bench(catalog, world, catalog.tree_seed_item) > 0 {
            grove = diminishing(900, 4, trees);
        }
        if logs < 24 && world.find_mature_tree().is_some() {
            grove = grove.max(diminishing(700, 8, logs));
        }
        chores.push((Chore::Grove, grove));
        if world.focus_buff_ticks == 0 {
            chores.push((Chore::Snack, 350));
        }
        chores.push((Chore::Trade, 250));
        if let Some(project) = &world.macro_project {
            for &item in project.required.keys() {
                if project.remaining(item) > 0 {
                    chores.push((Chore::Project(item), 500));
                }
            }
        }
        let burners = world
            .machines
            .values()
            .any(|m| catalog.machine(m.kind).fuel_tag);
        let coal = self.coal_lying_about(catalog, world);
        if burners && coal < PLENTY_OF_COAL {
            chores.push((Chore::Coal, diminishing(900, 4, coal)));
        }
        // A furnace the Mojos leave cold gets on her nerves, more and more.
        let cold = self
            .cold_since
            .values()
            .map(|&since| world.tick.saturating_sub(since))
            .max()
            .unwrap_or(0);
        let nagging = cold.saturating_sub(PATIENCE_TICKS).min(8_000);
        chores.push((Chore::Tend, 250 + nagging));
        let tidy_bonus = if world.litter().next().is_some() {
            beauty / 2
        } else {
            0
        };
        chores.push((Chore::Tidy, 100 + tidy_bonus));
        if world.find_swim_water_tile().is_some() {
            chores.push((Chore::Swim, 320));
        }
        if world.find_pond_fishing_spot().is_some() {
            let has_rod = self.at_bench(catalog, world, catalog.fishing_rod_item) > 0;
            let planks =
                total_available_stock(catalog, world, &self.workers, catalog.wood_plank_item);
            let logs = total_available_stock(catalog, world, &self.workers, catalog.wood_log_item);
            if has_rod || (has("mechanical_press") && (planks >= 2 || logs >= 2)) {
                chores.push((Chore::Fish, 310));
            }
        }
        let space = world.shelf_space(catalog);
        let unread = self.at_bench(catalog, world, catalog.book_item) > 0;
        let full = space > 0 && world.shelved_books >= space;
        if space > 0 && !full && !unread {
            let shelved = u64::from(world.shelved_books);
            chores.push((Chore::BuyBook, diminishing(240, 2, shelved)));
        }
        let here = self.workers[0].pos;
        let best_seat_beauty = world
            .seats()
            .filter(|&(p, _)| can_walk(here, p, world))
            .map(|(p, _)| u64::from(world.beauty_at(catalog, p)))
            .max();
        if let Some(seat_beauty) = best_seat_beauty {
            if space > 0 && (unread || full) {
                // A new one is more fun than one she knows; reading beside a tidy
                // blooming flowerbed also fulfills her beauty drive once her living
                // space and flowerbed are already in order.
                let base = if unread { 420 } else { 280 };
                let beauty_bonus = if seat_beauty >= 30 {
                    if bed_in_order && !has_beauty_work {
                        (beauty * seat_beauty) / 90
                    } else {
                        (beauty * seat_beauty) / 250
                    }
                } else {
                    0
                };
                chores.push((Chore::Read, base + beauty_bonus));
            }
            let daydream_bonus = if seat_beauty >= 30 && bed_in_order && !has_beauty_work {
                (beauty * seat_beauty) / 220
            } else {
                0
            };
            chores.push((Chore::Daydream, 270 + daydream_bonus));
        }
        let loaf_bonus = if living_beauty >= 30 && !has_beauty_work {
            (beauty * living_beauty) / 200
        } else {
            0
        };
        chores.push((Chore::Loaf, 60 + loaf_bonus));
        chores.retain(|&(_, worth)| worth > 0);
        chores
    }

    /// Coal anyone could take to a furnace: not what Isako has in her pockets.
    fn coal_lying_about(&self, catalog: &Catalog, world: &World) -> u64 {
        total_available_stock(catalog, world, &self.workers, catalog.coal_item)
            .saturating_sub(u64::from(self.workers[0].count(catalog.coal_item)))
    }

    /// Whether Isako can leave lighting this furnace to the Mojos.
    fn mojos_will_stoke(&self, world: &World, uid: u32) -> bool {
        let waited = self
            .cold_since
            .get(&uid)
            .map_or(0, |&since| world.tick.saturating_sub(since));
        self.workers.len() > 1 && waited < PATIENCE_TICKS
    }

    /// Queue the first steps of `chore`. Returns `false` if there is nothing to do.
    fn start_chore(&mut self, chore: Chore, catalog: &Catalog, world: &mut World) -> bool {
        match chore {
            Chore::Build => self.start_building(catalog, world),
            Chore::Furnish => self.start_furnishing(catalog, world),
            Chore::Flooring => self.start_flooring(catalog, world),
            Chore::Rearrange => self.start_rearranging(catalog, world),
            Chore::Garden => self.start_gardening(catalog, world),
            Chore::Grove => self.start_grove_work(catalog, world),
            Chore::Snack => self.start_snack(catalog, world),
            Chore::Trade => self.start_selling(catalog, world),
            Chore::Project(item) => self.start_project_part(catalog, world, item),
            Chore::Coal => self.start_coal(catalog, world),
            Chore::Tend => self.push_gofer_hungry_machine(catalog, world),
            Chore::Tidy => self.start_tidying(catalog, world),
            Chore::Swim => self.start_swim(world),
            Chore::Fish => self.start_fishing(catalog, world),
            Chore::BuyBook => self.resolve(catalog, world, catalog.book_item, 1, Need::AtBench),
            Chore::Read => self.start_reading(catalog, world),
            Chore::Daydream => self.start_daydreaming(catalog, world),
            Chore::Loaf => self.start_loafing(catalog, world),
        }
    }

    /// Tend the riverside flowerbed: weed strays, thin overcrowded blooms, or sow cheap seeds.
    fn start_gardening(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let Some(work) = world.flowerbed_work() else {
            return false;
        };
        match work {
            FlowerbedAction::Weed(pos) | FlowerbedAction::Thin(pos) => {
                if !can_walk(self.workers[0].pos, pos, world) {
                    return false;
                }
                let w = &mut self.workers[0];
                w.stack.push(Task::TendFlower {
                    pos,
                    plant: None,
                    ticks_left: 4,
                });
                w.stack.push(Task::MoveTo(pos));
                true
            }
            FlowerbedAction::Plant(pos, species) => {
                if !can_walk(self.workers[0].pos, pos, world) {
                    return false;
                }
                let seed = catalog.flower_seed_item;
                if self.workers[0].count(seed) >= 1 {
                    let w = &mut self.workers[0];
                    w.stack.push(Task::TendFlower {
                        pos,
                        plant: Some(species),
                        ticks_left: 3,
                    });
                    w.stack.push(Task::MoveTo(pos));
                    return true;
                }
                let alcove = world.alcove_stock(catalog, seed);
                if alcove >= 1 {
                    return self.push_fetch_from_alcove(catalog, world, seed, alcove.min(4));
                }
                self.resolve(catalog, world, seed, 4, Need::InHand)
            }
        }
    }

    /// Plant seeds, or fell a grown tree when lumber is low.
    fn start_grove_work(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let seed = catalog.tree_seed_item;
        if world.tree_count() < 8
            && self.workers[0].count(seed) == 0
            && world.alcove_stock(catalog, seed) > 0
            && world.find_grove_plant_pos().is_some()
        {
            let seeds = world
                .alcove_stock(catalog, seed)
                .min(8 - world.tree_count() as u32);
            if self.push_fetch_from_alcove(catalog, world, seed, seeds) {
                return true;
            }
        }
        if world.tree_count() < 8
            && self.workers[0].count(seed) >= 1
            && let Some(plant_pos) = world.find_grove_plant_pos()
        {
            let w = &mut self.workers[0];
            w.stack.push(Task::TendTree {
                pos: plant_pos,
                plant: true,
                ticks_left: 2,
            });
            w.stack.push(Task::MoveTo(plant_pos));
            return true;
        }
        if total_available_stock(catalog, world, &self.workers, catalog.wood_log_item) < 24
            && let Some(mature_pos) = world.find_mature_tree()
        {
            if self.make_room(catalog, world, catalog.wood_log_item, 4) {
                return true;
            }
            let w = &mut self.workers[0];
            w.stack.push(Task::TendTree {
                pos: mature_pos,
                plant: false,
                ticks_left: 4,
            });
            w.stack.push(Task::MoveTo(mature_pos));
            return true;
        }
        false
    }

    /// Enjoy a provision in the Living Space, or order one if she can afford it.
    fn start_snack(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        if world.focus_buff_ticks == 0
            && let Some(prov_item) = catalog
                .items
                .iter()
                .filter(|d| d.provision.is_some())
                .map(|d| d.id)
                .find(|&id| self.at_bench(catalog, world, id) > 0)
        {
            let rest_pos =
                living_interior_pos(world, world.zones.living.w / 2, world.zones.living.h / 2);
            if world.zones.living.w > 0
                && world.zones.living.h > 0
                && !world.zones.living.contains(self.workers[0].pos)
            {
                self.workers[0].stack.push(Task::MoveTo(rest_pos));
                return true;
            }
            self.consume_provision(catalog, world, prov_item);
            self.workers[0].stack.push(Task::Rest {
                pos: rest_pos,
                bark: None,
                ticks_left: 4,
            });
            return true;
        }
        if world.focus_buff_ticks == 0
            && self.workers[0].count(catalog.credit_item) >= 35
            && let Some((post_uid, post_pos)) = find_trade_post(catalog, world)
            && let Some(order_r) = best_affordable_provision_recipe(
                catalog,
                world,
                self.workers[0].count(catalog.credit_item),
            )
        {
            let w = &mut self.workers[0];
            w.stack.push(Task::Trade {
                post_uid,
                sell_item: None,
                buy_recipe: Some(order_r),
            });
            w.stack.push(Task::MoveTo(post_pos));
            return true;
        }
        false
    }

    /// Sell what the workshop has too much of.
    fn start_selling(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let Some((post_uid, post_pos)) = find_trade_post(catalog, world) else {
            return false;
        };
        let Some((sell_id, sell_qty)) = pick_surplus_to_sell(catalog, world, &self.workers) else {
            return false;
        };
        if self.workers[0].count(sell_id) < sell_qty {
            return self.push_fetch_from_alcove(catalog, world, sell_id, sell_qty);
        }
        let w = &mut self.workers[0];
        w.stack.push(Task::Trade {
            post_uid,
            sell_item: Some((sell_id, sell_qty)),
            buy_recipe: None,
        });
        w.stack.push(Task::MoveTo(post_pos));
        true
    }

    /// Make and put up something homely in its preferred alcove spot.
    fn start_furnishing(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let Some(prop_id) = next_living_prop(catalog, world, &self.workers) else {
            return false;
        };
        let prop_item = catalog.prop(prop_id).item;
        if self.at_bench(catalog, world, prop_item) >= 1 {
            let slot = catalog.prop(prop_id).slot;
            let preferred = world
                .living_prop_pos
                .get(&slot)
                .copied()
                .filter(|&p| world.score_prop_pos(catalog, slot, p, Some(slot)).is_some())
                .or_else(|| {
                    world
                        .preferred_prop_pos(catalog, slot, Some(slot))
                        .map(|(p, _)| p)
                });
            let target = preferred.unwrap_or_else(|| {
                living_interior_pos(world, world.zones.living.w / 2, world.zones.living.h / 2)
            });
            self.take_at_bench(catalog, world, prop_item, 1);
            if let Some(old_item) = world.install_living_prop(catalog, prop_id, preferred) {
                world.store_in_alcove(catalog, old_item, 1);
            }
            world.record_build(catalog.item(prop_item).name.clone(), false);
            self.whims.satisfy_beauty(140);
            let w = &mut self.workers[0];
            w.stack.push(Task::Rest {
                pos: target,
                bark: Some(if catalog.prop(prop_id).slug == "pointless_bookshelf" {
                    BarkEvent::BookshelfVanity
                } else {
                    BarkEvent::SanctumNominal
                }),
                ticks_left: 4,
            });
            w.stack.push(Task::MoveTo(target));
            return true;
        }
        self.resolve(catalog, world, prop_item, 1, Need::AtBench)
    }

    /// Lay wooden floorboards tile-by-tile over bare dirt inside her alcove.
    fn start_flooring(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let Some(tile) = world.next_unplanked_living_tile() else {
            return false;
        };
        let plank = catalog.wood_plank_item;
        let held = self.workers[0].count(plank);
        if held >= 1 {
            let w = &mut self.workers[0];
            w.stack.push(Task::LayFloor {
                pos: tile,
                ticks_left: 2,
            });
            w.stack.push(Task::MoveTo(tile));
            return true;
        }
        let batch = (world.unplanked_living_count() as u32).min(6);
        let alcove = world.alcove_stock(catalog, plank);
        if alcove >= 1 {
            return self.push_fetch_from_alcove(catalog, world, plank, alcove.min(batch));
        }
        self.resolve(catalog, world, plank, batch.min(4), Need::InHand)
    }

    /// Walk over to a misplaced piece of alcove furniture and move it to its preferred spot.
    fn start_rearranging(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let Some((slot, from, to)) = world.find_prop_to_rearrange(catalog) else {
            return false;
        };
        let walk_from = if world.zones.living.contains(from) && !world.zones.is_living_wall(from) {
            from
        } else {
            world.workbench_pos(catalog)
        };
        if !can_walk(self.workers[0].pos, walk_from, world) || !can_walk(walk_from, to, world) {
            return false;
        }
        let w = &mut self.workers[0];
        w.stack.push(Task::MoveProp {
            slot,
            from: walk_from,
            to,
            picked_up: false,
            ticks_left: 3,
        });
        w.stack.push(Task::MoveTo(walk_from));
        true
    }

    /// Chalk out a bridge over the river once there are planks to spare, so the far
    /// bank is walkable.
    fn chalk_out_bridge(&self, catalog: &Catalog, world: &mut World) {
        let has_press = catalog
            .machine_id("mechanical_press")
            .is_some_and(|p| world.machine_count(p) > 0);
        let has_urgent_ghost = world
            .ghosts
            .values()
            .chain(world.kinetic_ghosts.values())
            .any(|g| g.build_priority(catalog) <= 4);
        if has_press
            && !has_urgent_ghost
            && !world.has_bridge_or_ghost()
            && (self.at_bench(catalog, world, catalog.bridge_item) >= 2
                || total_available_stock(catalog, world, &self.workers, catalog.wood_plank_item)
                    >= 8)
            && let Some(span) = world.find_river_bridge_span()
        {
            for p in span {
                world.ghosts.insert(
                    p,
                    GhostOp::BuildBridge {
                        backing_item: catalog.bridge_item,
                    },
                );
                world.record_ghost_pos(p);
            }
        }
    }

    /// Chalk out a bench by the bridge, on the far side, once there are planks to spare.
    fn chalk_out_bench(&self, catalog: &Catalog, world: &mut World) {
        let bench = catalog.bench_item;
        if world.has_bench_or_ghost()
            || (self.at_bench(catalog, world, bench) == 0
                && total_available_stock(catalog, world, &self.workers, catalog.wood_plank_item)
                    < 8)
        {
            return;
        }
        let home = world.zones.threshold;
        let spot = world
            .bench_spots()
            .into_iter()
            .find(|p| can_walk(home, Pos::new(p.x + 1, p.y - 1), world));
        if let Some(pos) = spot {
            let backing_item = bench;
            world
                .ghosts
                .insert(pos, GhostOp::BuildBench { backing_item });
            world.record_ghost_pos(pos);
        }
    }

    /// Execute the highest-priority unreserved ghost across both surface & kinetic planes
    /// (Deconstruct=0 -> DepotPort=1 -> Generator=2 -> Shaft=3 -> Machine=4 -> Belt=5),
    /// iterating in priority order so an unresolvable/deferred ghost NEVER freezes Isako!
    fn start_building(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let cut_off = world.cut_off();
        let isako_pos = self.workers[0].pos;
        let mut candidate_ghosts: Vec<(u8, u16, Pos, GhostOp)> = world
            .ghosts
            .iter()
            .chain(world.kinetic_ghosts.iter())
            .filter(|&(pos, _)| {
                // Out of reach until there's a bridge, if a growing river cut it off.
                !world.reserved.contains_key(pos) && !cut_off.contains(*pos)
            })
            .map(|(&p, g)| {
                (
                    g.build_priority(catalog),
                    p.manhattan(isako_pos),
                    p,
                    g.clone(),
                )
            })
            .collect();
        candidate_ghosts.sort_by_key(|(prio, dist, pos, _)| (*prio, *dist, *pos));

        for (_, _, gpos, ghost) in candidate_ghosts {
            let build_ticks = ghost_build_ticks(&ghost);
            match ghost {
                GhostOp::DeconstructSurface => {
                    world.reserved.insert(gpos, 0);
                    let w = &mut self.workers[0];
                    w.stack.push(Task::RemoveEntity {
                        pos: gpos,
                        ticks_left: build_ticks,
                    });
                    w.stack.push(Task::MoveTo(gpos));
                    return true;
                }
                _ => {
                    if let Some(req_item) = ghost.required_item(catalog) {
                        if self.workers[0].count(req_item) >= 1 {
                            world.reserved.insert(gpos, 0);
                            let w = &mut self.workers[0];
                            w.stack.push(Task::PlaceGhost {
                                pos: gpos,
                                ticks_left: build_ticks,
                            });
                            w.stack.push(Task::MoveTo(gpos));
                            return true;
                        }
                        self.active_dep_chain.clear();
                        if self.resolve(catalog, world, req_item, 1, Need::InHand)
                            && !self.workers[0].stack.is_empty()
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Make a batch of `item` for the project, and drop it in the nearest storage
    /// (a nearby floor crate if one has room, else the alcove); `ProjectEscrow` sweeps
    /// surplus from crates and alcove alike.
    fn start_project_part(&mut self, catalog: &Catalog, world: &mut World, item: ItemId) -> bool {
        let Some(remaining) = world.macro_project.as_ref().map(|p| p.remaining(item)) else {
            return false;
        };
        let is_raw_ore = catalog.ores.iter().any(|o| o.item == item);
        let batch = if is_raw_ore {
            remaining.min(12)
        } else {
            remaining.min(6)
        };
        let carried = self.workers[0].count(item);
        let here = self.workers[0].pos;
        if carried >= batch || (carried >= 4 && self.workers[0].room_for(catalog, item) == 0) {
            if let Some((uid, pos)) = world.storage_for(catalog, item, here) {
                self.push_put_down(Some(uid), pos, &[(item, carried)]);
            } else {
                self.push_store_in_alcove(catalog, world, &[(item, carried)]);
            }
            self.whims.under_way = false;
            return true;
        }
        if self.resolve(catalog, world, item, batch, Need::Produce) {
            return true;
        }
        if carried > 0 {
            if let Some((uid, pos)) = world.storage_for(catalog, item, here) {
                self.push_put_down(Some(uid), pos, &[(item, carried)]);
            } else {
                self.push_store_in_alcove(catalog, world, &[(item, carried)]);
            }
            self.whims.under_way = false;
            return true;
        }
        false
    }

    /// Mine coal and leave it on the heap by the chat.
    fn start_coal(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let coal = catalog.coal_item;
        let load = 8;
        if self.workers[0].count(coal) < 4 && self.make_room(catalog, world, coal, load) {
            return true;
        }
        let heap = world.coal_heap_spot(coal);
        if let Some(pos) = heap {
            world.coal_heap = Some(pos);
            self.push_put_down(None, pos, &[(coal, POCKET_ITEMS)]);
        } else {
            self.push_store_in_alcove(catalog, world, &[(coal, POCKET_ITEMS)]);
        }
        let w = &mut self.workers[0];
        let held = w.count(coal);
        if held < 4 {
            w.stack.push(Task::MineChat {
                target_ore: Some(coal),
                ores_needed: (load - held) as u8,
                ticks_budget: 160,
                cooldown: 0,
            });
            w.stack.push(Task::MoveTo(mining_pos(world)));
        }
        self.whims.under_way = false;
        !self.workers[0].stack.is_empty()
    }

    /// Put away the nearest thing lying about.
    fn start_tidying(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let here = self.workers[0].pos;
        let Some((pile_pos, item, qty)) = world
            .litter()
            .min_by_key(|&(p, _, _)| (p.manhattan(here), p))
        else {
            return false;
        };
        let Some((uid, pos)) = world.storage_for(catalog, item, pile_pos) else {
            return false;
        };
        let take = qty.min(POCKET_ITEMS);
        if self.make_room(catalog, world, item, take) {
            return true;
        }
        push_haul(
            &mut self.workers[0],
            (None, pile_pos),
            (uid, pos),
            item,
            take,
            false,
        );
        true
    }

    /// Go for a swim, if she can get to the water.
    fn start_swim(&mut self, world: &World) -> bool {
        let Some(water) = world.find_swim_water_tile() else {
            return false;
        };
        if !can_walk(self.workers[0].pos, water, world) {
            return false;
        }
        let w = &mut self.workers[0];
        w.stack.push(Task::Rest {
            pos: water,
            bark: Some(BarkEvent::RiverSwim),
            ticks_left: 60,
        });
        w.stack.push(Task::MoveTo(water));
        self.whims.under_way = false;
        true
    }

    /// Craft (once) or grab her fishing rod and cast a line at the pond (catch & release).
    fn start_fishing(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let Some((bank, water)) = world.find_pond_fishing_spot() else {
            return false;
        };
        if !can_walk(self.workers[0].pos, bank, world) {
            return false;
        }
        let rod = catalog.fishing_rod_item;
        if self.workers[0].count(rod) == 0 {
            if world.alcove_stock(catalog, rod) > 0 {
                return self.push_fetch_from_alcove(catalog, world, rod, 1);
            }
            return self.resolve(catalog, world, rod, 1, Need::InHand);
        }
        let w = &mut self.workers[0];
        w.stack.push(Task::Fish {
            bank,
            water,
            ticks_left: FISH_TICKS,
        });
        w.stack.push(Task::MoveTo(bank));
        self.whims.under_way = false;
        true
    }

    /// Pick somewhere outdoors to sit: when craving beauty, prefer the prettiest seat
    /// (the bench beside her blooming flowerbed); otherwise her bench as often as not,
    /// else the nearest tree.
    fn pick_seat(&self, catalog: &Catalog, world: &World) -> Option<Pos> {
        let here = self.workers[0].pos;
        let wants_beauty = self.whims.beauty_need >= 200;
        let fancies_bench = scatter(world.tick, here).is_multiple_of(2);
        let mut seats: Vec<(std::cmp::Reverse<u32>, bool, u16, Pos)> = world
            .seats()
            .map(|(p, seat)| {
                let bench = seat == Seat::Bench;
                let beauty_key = if wants_beauty {
                    world.beauty_at(catalog, p)
                } else {
                    0
                };
                (
                    std::cmp::Reverse(beauty_key),
                    bench != fancies_bench,
                    p.manhattan(here),
                    p,
                )
            })
            .collect();
        seats.sort_unstable();
        seats
            .into_iter()
            .map(|(_, _, _, p)| p)
            .find(|&p| can_walk(here, p, world))
    }

    /// Take a book outdoors: a new one if she has it, else one off a full shelf.
    fn start_reading(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        let book = catalog.book_item;
        let Some(seat) = self.pick_seat(catalog, world) else {
            return false;
        };
        let new = self.at_bench(catalog, world, book) > 0;
        if new && self.workers[0].count(book) == 0 {
            return self.push_fetch_from_alcove(catalog, world, book, 1);
        }
        if !new {
            let space = world.shelf_space(catalog);
            if space == 0 || world.shelved_books < space {
                return false;
            }
            if self.make_room(catalog, world, book, 1) {
                return true;
            }
        }
        let w = &mut self.workers[0];
        w.stack.push(Task::Laze {
            pos: seat,
            pastime: Pastime::Read,
            ticks_left: READ_TICKS,
        });
        w.stack.push(Task::MoveTo(seat));
        if !new {
            w.stack.push(Task::Bookshelf { put: false });
            w.stack.push(Task::MoveTo(world.workbench_pos(catalog)));
        }
        self.whims.under_way = false;
        true
    }

    /// Sit outdoors and do nothing at all.
    fn start_daydreaming(&mut self, catalog: &Catalog, world: &World) -> bool {
        let Some(seat) = self.pick_seat(catalog, world) else {
            return false;
        };
        let w = &mut self.workers[0];
        w.stack.push(Task::Laze {
            pos: seat,
            pastime: Pastime::SpaceOut,
            ticks_left: SPACE_OUT_TICKS,
        });
        w.stack.push(Task::MoveTo(seat));
        self.whims.under_way = false;
        true
    }

    /// Empty her pockets and laze about at home.
    fn start_loafing(&mut self, catalog: &Catalog, world: &World) -> bool {
        let rest_pos =
            living_interior_pos(world, world.zones.living.w / 2, world.zones.living.h / 2);
        let held: Vec<(ItemId, u32)> = self.workers[0].pockets(catalog).collect();
        let w = &mut self.workers[0];
        w.stack.push(Task::Rest {
            pos: rest_pos,
            bark: Some(BarkEvent::SanctumNominal),
            ticks_left: 24,
        });
        w.stack.push(Task::MoveTo(rest_pos));
        if !held.is_empty() {
            self.push_store_in_alcove(catalog, world, &held);
        }
        self.whims.under_way = false;
        true
    }

    /// Start a new job: get `qty` of `item` to where it is needed.
    /// See [`Self::push_resolve_need`].
    fn resolve(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        item: ItemId,
        qty: u32,
        need: Need,
    ) -> bool {
        self.wanted.clear();
        self.push_resolve_need(catalog, world, item, qty, need, &mut BTreeSet::new())
    }

    /// Cycle-safe backward-chaining BOM solver: pushes tasks onto `workers[0].stack`
    /// to obtain `qty` of `item` (using crates, machines, gofer bursts, hand-crafts, or chat mining).
    ///
    /// It gathers until pockets and alcove together hold enough, and only then takes
    /// anything out of the alcove, so partial loads are never shuttled in and out.
    fn push_resolve_need(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        item: ItemId,
        qty: u32,
        need: Need,
        visited: &mut BTreeSet<ItemId>,
    ) -> bool {
        self.wanted.entry(item).or_insert(0);
        let have = match need {
            Need::AtBench => self.at_bench(catalog, world, item),
            Need::InHand | Need::Produce => self.workers[0].count(item),
        };
        if have >= qty {
            return true;
        }
        if !visited.insert(item) {
            return false;
        }
        if self.active_dep_chain.len() < 5 && self.active_dep_chain.last() != Some(&item) {
            self.active_dep_chain.push(item);
        }
        let missing = qty - have;
        let here = self.workers[0].pos;

        // A. Pull from the NEAREST placed machine's output buffer, Storage crate (unless
        //    producing a fresh ProjectEscrow batch), or alcove storage (for `Need::InHand`).
        if let Some((uid, pos, avail)) = world
            .machines
            .values()
            .filter_map(|m| {
                let out = m.outputs.get(&item).copied().unwrap_or(0);
                if out > 0 {
                    return Some((m.uid, m.pos, out));
                }
                if need != Need::Produce
                    && matches!(
                        catalog.machine(m.kind).behavior,
                        MachineBehavior::Storage { .. }
                    )
                {
                    let stored = m.inputs.get(&item).copied().unwrap_or(0);
                    if stored > 0 {
                        return Some((m.uid, m.pos, stored));
                    }
                }
                if need == Need::InHand && m.kind == catalog.starter_kit.workbench_machine {
                    let stored = m.inputs.get(&item).copied().unwrap_or(0);
                    if stored > 0 {
                        return Some((m.uid, m.pos, stored));
                    }
                }
                None
            })
            .min_by_key(|&(uid, pos, _)| (pos.manhattan(here), uid))
        {
            if self.make_room(catalog, world, item, avail.min(missing)) {
                return true;
            }
            let take = avail.min(self.trip_size(catalog, world, item, missing)) as i32;
            let w = &mut self.workers[0];
            w.stack.push(Task::Transfer {
                machine_uid: Some(uid),
                item,
                delta: -take,
                as_fuel: false,
            });
            w.stack.push(Task::MoveTo(pos));
            return true;
        }

        // A2. Pull from any stashed FloorPile holding `item`!
        if let Some((pile_pos, avail)) = world.find_floor_pile_for_item(item) {
            if self.make_room(catalog, world, item, avail.min(missing)) {
                return true;
            }
            let take = avail.min(self.trip_size(catalog, world, item, missing)) as i32;
            let w = &mut self.workers[0];
            w.stack.push(Task::Transfer {
                machine_uid: None,
                item,
                delta: -take,
                as_fuel: false,
            });
            w.stack.push(Task::MoveTo(pile_pos));
            return true;
        }

        // B. Scoop `item` directly off ANY belt carrying it (preferring backed-up /
        //    stalled belts first, then nearest live belt tile — Factorio `F`-pickup!).
        if let Some(bpos) = find_belt_item_to_scoop(world, item, self.workers[0].pos) {
            if self.make_room(catalog, world, item, 1) {
                return true;
            }
            let w = &mut self.workers[0];
            w.stack.push(Task::Transfer {
                machine_uid: None,
                item,
                delta: -1,
                as_fuel: false,
            });
            w.stack.push(Task::MoveTo(bpos));
            return true;
        }

        // B2. Timber Grove resolution for `wood_log`: prefer harvesting mature trees or
        //     planting & growing `tree_seed`s over emergency credit purchases!
        if item == catalog.wood_log_item {
            if let Some(mature_pos) = world.find_mature_tree() {
                if self.make_room(catalog, world, item, 4) {
                    return true;
                }
                let w = &mut self.workers[0];
                w.stack.push(Task::TendTree {
                    pos: mature_pos,
                    plant: false,
                    ticks_left: 4,
                });
                w.stack.push(Task::MoveTo(mature_pos));
                return true;
            }
            if world.tree_count() < 8
                && self.workers[0].count(catalog.tree_seed_item) >= 1
                && let Some(plant_pos) = world.find_grove_plant_pos()
            {
                let w = &mut self.workers[0];
                w.stack.push(Task::TendTree {
                    pos: plant_pos,
                    plant: true,
                    ticks_left: 2,
                });
                w.stack.push(Task::MoveTo(plant_pos));
                return true;
            }
            if world.tree_count() > 0 {
                // Trees are actively growing in the grove — wait briefly near grove instead of
                // buying expensive emergency wood!
                let wait_pos = Pos::new(world.zones.grove.x, world.zones.grove.y.max(1));
                let w = &mut self.workers[0];
                w.stack.push(Task::Rest {
                    pos: wait_pos,
                    bark: None,
                    ticks_left: 8,
                });
                return true;
            }
            // If grove & wood are completely empty AND emergency wood purchase is strictly
            // justified by marginal scarcity AND we have a Trade Post + credits, buy wood!
            if should_buy_emergency_wood(catalog, world, &self.workers)
                && let Some((post_uid, post_pos)) = find_trade_post(catalog, world)
                && let Some(buy_r) = catalog
                    .recipes_producing(catalog.wood_log_item)
                    .find(|r| r.craft_tag == catalog.trade_tag)
            {
                let need_c = buy_r
                    .inputs
                    .iter()
                    .find(|&&(id, _)| id == catalog.credit_item)
                    .map_or(12, |&(_, q)| q);
                if self.workers[0].count(catalog.credit_item) >= need_c {
                    let w = &mut self.workers[0];
                    w.stack.push(Task::Trade {
                        post_uid,
                        sell_item: None,
                        buy_recipe: Some(buy_r.id),
                    });
                    w.stack.push(Task::MoveTo(post_pos));
                    return true;
                }
            }
            // Otherwise mine `.` periods / west-seam for `tree_seed` to plant our grove!
            return self.push_resolve_need(
                catalog,
                world,
                catalog.tree_seed_item,
                1,
                Need::InHand,
                visited,
            );
        }

        // B3. Credit Scrip resolution: ensure Trade Post exists, then sell the lowest
        //     `marginal_value / export_value` surplus item at the Trade Post!
        if item == catalog.credit_item {
            let Some((post_uid, post_pos)) = find_trade_post(catalog, world) else {
                return self.ensure_trade_post_queued_or_place(catalog, world, visited);
            };
            if let Some((sell_id, sell_qty)) =
                pick_item_to_sell_for_credits(catalog, world, &self.workers, &self.wanted, missing)
            {
                if self.workers[0].count(sell_id) < sell_qty {
                    return self.push_fetch_from_alcove(catalog, world, sell_id, sell_qty);
                }
                let w = &mut self.workers[0];
                w.stack.push(Task::Trade {
                    post_uid,
                    sell_item: Some((sell_id, sell_qty)),
                    buy_recipe: None,
                });
                w.stack.push(Task::MoveTo(post_pos));
                return true;
            }
            // No tradeable surplus yet -> gather affordable coal/iron_ore to sell!
            let sell_ore = catalog.item_id("iron_ore").unwrap_or(catalog.coal_item);
            let need_ore = missing.clamp(4, 12);
            return self.push_resolve_need(
                catalog,
                world,
                sell_ore,
                need_ore,
                Need::InHand,
                visited,
            );
        }

        // B4. Market-traded non-mineable items (`leather`, `sail_cloth`, provisions):
        //     resolve `credit_scrip` and buy at Trade Post / DepotPort!
        if let Some(trade_r) = catalog
            .recipes_producing(item)
            .find(|r| r.craft_tag == catalog.trade_tag || r.craft_tag == catalog.depot_order_tag)
            && trade_r.slug != "buy_wood_emergency"
        {
            let Some((post_uid, post_pos)) = find_trade_post(catalog, world) else {
                return self.ensure_trade_post_queued_or_place(catalog, world, visited);
            };
            for &(in_id, in_qty) in &trade_r.inputs {
                if self.workers[0].count(in_id) < in_qty {
                    return self.push_resolve_need(
                        catalog,
                        world,
                        in_id,
                        in_qty,
                        Need::InHand,
                        visited,
                    );
                }
            }
            let bought: u32 = trade_r.outputs.iter().map(|&(_, q)| q).sum();
            if self.make_room(catalog, world, item, bought) {
                return true;
            }
            let w = &mut self.workers[0];
            w.stack.push(Task::Trade {
                post_uid,
                sell_item: None,
                buy_recipe: Some(trade_r.id),
            });
            w.stack.push(Task::MoveTo(post_pos));
            return true;
        }

        // C. If a placed, powered Processor produces `item` (or can be retargeted to), gofer-feed it!
        if let Some(pneed) = find_processor_for_item(catalog, world, item, missing, need, here) {
            let needs_retarget =
                world.machines.get(&pneed.uid).and_then(|m| m.recipe) != Some(pneed.recipe);
            // Coal must be there to be had, but carrying it is the Mojos' job.
            let leave_it = pneed.needs_fuel && self.mojos_will_stoke(world, pneed.uid);
            if leave_it && self.coal_lying_about(catalog, world) == 0 {
                return self.start_coal(catalog, world);
            }
            if pneed.needs_fuel && !leave_it {
                let burst = 4u32;
                if self.workers[0].count(pneed.fuel_item) >= 1 {
                    let dep = self.workers[0].count(pneed.fuel_item).min(burst) as i32;
                    let w = &mut self.workers[0];
                    w.stack.push(Task::Transfer {
                        machine_uid: Some(pneed.uid),
                        item: pneed.fuel_item,
                        delta: dep,
                        as_fuel: true,
                    });
                    w.stack.push(Task::MoveTo(pneed.pos));
                    return true;
                }
                return self.push_resolve_need(
                    catalog,
                    world,
                    pneed.fuel_item,
                    burst,
                    Need::InHand,
                    visited,
                );
            }
            // Only retarget a processor once we actually hold an input to drop in
            // (atomic `[Transfer, SetRecipe, MoveTo]`), structurally preventing
            // recipe ping-pong when one shared Assembler makes both a sub-ingredient
            // and the final ingredient!
            if let Some((in_item, burst_qty)) = pneed.missing_input {
                if self.workers[0].count(in_item) >= 1 {
                    let dep = self.workers[0].count(in_item).min(burst_qty) as i32;
                    let w = &mut self.workers[0];
                    w.stack.push(Task::Transfer {
                        machine_uid: Some(pneed.uid),
                        item: in_item,
                        delta: dep,
                        as_fuel: false,
                    });
                    if needs_retarget {
                        w.stack.push(Task::SetRecipe {
                            machine_uid: pneed.uid,
                            recipe: pneed.recipe,
                        });
                    }
                    w.stack.push(Task::MoveTo(pneed.pos));
                    return true;
                }
                return self.push_resolve_need(
                    catalog,
                    world,
                    in_item,
                    burst_qty,
                    Need::InHand,
                    visited,
                );
            }
            if needs_retarget {
                let w = &mut self.workers[0];
                w.stack.push(Task::SetRecipe {
                    machine_uid: pneed.uid,
                    recipe: pneed.recipe,
                });
                w.stack.push(Task::MoveTo(pneed.pos));
                return true;
            }
            if pneed.cold {
                // She'll find something better to do than wait for a Mojo.
                return false;
            }
            // For ProjectEscrow batches, once the processor is fed and running (and Mojos
            // will haul finished goods to the nearby crate), release the chore so Isako
            // can wander off to swim or laze at the river instead of hovering!
            if need == Need::Produce && self.workers.len() > 1 {
                self.whims.under_way = false;
                return false;
            }
            // Machine is already fed & actively crafting: brief wait nearby.
            self.workers[0].stack.push(Task::Rest {
                pos: pneed.pos,
                bark: None,
                ticks_left: 4,
            });
            return true;
        }
        // If a compatible powered processor exists for a non-one-off ingredient and is
        // actively busy running another recipe, don't trek across the map to hand-craft!
        if need != Need::AtBench
            && !is_one_off_item(catalog, item)
            && let Some(busy_pos) = busy_processor_for_item(catalog, world, item)
        {
            if need == Need::Produce && self.workers.len() > 1 {
                self.whims.under_way = false;
                return false;
            }
            self.workers[0].stack.push(Task::Rest {
                pos: busy_pos,
                bark: None,
                ticks_left: 4,
            });
            return true;
        }

        // D. Hand-craftable recipe? Prefer lowest-tier hand-craftable non-market recipe
        //    (avoiding emergency 6-stone panning when raw iron_ore is directly mineable!).
        let is_raw_ore = catalog.ores.iter().any(|o| o.item == item);
        if !is_raw_ore
            && let Some(r) = catalog
                .recipes_producing(item)
                .filter(|r| {
                    r.hand_ticks.is_some()
                        && r.craft_tag != catalog.trade_tag
                        && r.craft_tag != catalog.depot_order_tag
                })
                .min_by_key(|r| r.tier)
        {
            let out_per_craft = r
                .outputs
                .iter()
                .find(|&&(oid, _)| oid == item)
                .map_or(1, |&(_, q)| q.max(1));
            let crafts = if is_one_off_item(catalog, item) {
                1
            } else {
                missing.div_ceil(out_per_craft).clamp(1, 4)
            };
            for &(in_id, in_qty) in &r.inputs {
                let want_in = in_qty.saturating_mul(crafts).min(POCKET_ITEMS);
                let staged = self.wanted.entry(in_id).or_insert(0);
                *staged = (*staged).max(want_in);
            }
            for &(in_id, in_qty) in &r.inputs {
                let want_in = in_qty.saturating_mul(crafts).min(POCKET_ITEMS);
                if self.at_bench(catalog, world, in_id) < want_in {
                    return self.push_resolve_need(
                        catalog,
                        world,
                        in_id,
                        want_in,
                        Need::AtBench,
                        visited,
                    );
                }
            }
            let wb = world.workbench_pos(catalog);
            let w = &mut self.workers[0];
            w.stack.push(Task::HandCraft { recipe: r.id });
            w.stack.push(Task::MoveTo(wb));
            return true;
        }

        // E. Raw chat ore -> mine floor rock outcrop for quick stone once the initial
        //    Smelter is up (so Day-1 visibly mines chat letters first!), else upper-third chat!
        if is_raw_ore {
            let has_smelter = catalog
                .machine_id("burner_smelter")
                .is_some_and(|s| world.machine_count(s) > 0);
            if item == catalog.stone_item
                && has_smelter
                && let Some(rock_pos) = world.find_nearest_rock(self.workers[0].pos)
            {
                if self.make_room(catalog, world, item, missing.min(8)) {
                    return true;
                }
                let w = &mut self.workers[0];
                w.stack.push(Task::RemoveEntity {
                    pos: rock_pos,
                    ticks_left: 4,
                });
                w.stack.push(Task::MoveTo(rock_pos));
                return true;
            }
            let ores_needed = missing.clamp(4, 12);
            if self.make_room(catalog, world, item, ores_needed) {
                return true;
            }
            let ores_needed = ores_needed as u8;
            let w = &mut self.workers[0];
            w.stack.push(Task::MineChat {
                target_ore: Some(item),
                ores_needed,
                ticks_budget: 160,
                cooldown: 0,
            });
            w.stack.push(Task::MoveTo(mining_pos(world)));
            return true;
        }

        // F. Machine-only item whose Processor doesn't exist yet -> request blueprint for it!
        if let Some(r) = catalog.recipes_producing(item).min_by_key(|r| r.tier)
            && let Some(proc_def) = catalog.processor_for_tag(r.craft_tag)
            && world.unlocked_machines.contains(&proc_def.id)
            && world.machine_count(proc_def.id) == 0
        {
            let mut nodes = vec![PlannedNode {
                kind: proc_def.id,
                recipe: Some(r.id),
                target_ore: None,
                layer: r.tier.min(3),
            }];
            for m in world.machines.values() {
                if m.kind != catalog.starter_kit.workbench_machine {
                    nodes.push(PlannedNode {
                        kind: m.kind,
                        recipe: m.recipe,
                        target_ore: m.target_ore,
                        layer: 0,
                    });
                }
            }
            plan_blueprint(catalog, world, nodes, &[], catalog.belt_t1_item);
            return self.push_resolve_need(catalog, world, proc_def.item, 1, Need::InHand, visited);
        }

        false
    }

    fn push_gofer_hungry_machine(&mut self, catalog: &Catalog, world: &mut World) -> bool {
        // Order downstream-first (higher recipe tier first, then higher UID) so
        // downstream consumers like the Metal Press are always relieved/tended
        // before upstream producers like the Smelter.
        let mut uids: Vec<u32> = world.machines.keys().copied().collect();
        uids.sort_by_key(|&uid| {
            let tier = world
                .machines
                .get(&uid)
                .and_then(|m| m.recipe)
                .map_or(0, |rid| catalog.recipe(rid).tier);
            (std::cmp::Reverse(tier), std::cmp::Reverse(uid))
        });

        // Pass 1: Relieve output-blocked downstream machines FIRST (draining full
        // outputs into a StorageCrate/DepotPort if available, or else into the alcove, so
        // backed-up upstream belts immediately start moving again!).
        for &uid in &uids {
            let Some((pos, out_item, out_qty)) = world.machines.get(&uid).and_then(|m| {
                let is_producer = matches!(
                    catalog.machine(m.kind).behavior,
                    MachineBehavior::Processor { .. } | MachineBehavior::ChatMiner { .. }
                );
                if !is_producer {
                    return None;
                }
                let total_out: u32 = m.outputs.values().copied().sum();
                if m.blocked_ticks == 0 && total_out < 8 {
                    return None;
                }
                let (&item, &qty) = m.outputs.iter().max_by_key(|&(_, &q)| q)?;
                (qty > 0).then_some((m.pos, item, qty))
            }) else {
                continue;
            };
            let take = out_qty.min(POCKET_ITEMS);
            let port = world.machines.values().find(|m| {
                matches!(
                    catalog.machine(m.kind).behavior,
                    MachineBehavior::DepotPort { .. }
                ) && m.accepts_input(catalog, out_item)
            });
            let Some((store_uid, store_pos)) = world
                .crate_for(catalog, out_item, pos)
                .or_else(|| port.map(|m| (m.uid, m.pos)))
                .or_else(|| world.alcove_storage(catalog))
            else {
                continue;
            };
            if self.make_room(catalog, world, out_item, take) {
                return true;
            }
            let take = take as i32;
            let w = &mut self.workers[0];
            w.stack.push(Task::Transfer {
                machine_uid: Some(store_uid),
                item: out_item,
                delta: take,
                as_fuel: false,
            });
            w.stack.push(Task::MoveTo(store_pos));
            w.stack.push(Task::Transfer {
                machine_uid: Some(uid),
                item: out_item,
                delta: -take,
                as_fuel: false,
            });
            w.stack.push(Task::MoveTo(pos));
            return true;
        }

        // Pass 2: Gofer fuel or unbelted inputs ONLY into machines that are NOT
        // backed up (output buffer / outgoing belt clear!).
        for uid in uids {
            if machine_is_backed_up(catalog, world, uid) {
                continue;
            }
            let Some((kind, pos, recipe, fuel_qty, fuel_left)) = world
                .machines
                .get(&uid)
                .map(|m| (m.kind, m.pos, m.recipe, m.fuel_qty, m.fuel_ticks_left))
            else {
                continue;
            };
            let def = catalog.machine(kind);
            if def.fuel_tag && fuel_qty < 2 && fuel_left < 16 && !self.mojos_will_stoke(world, uid)
            {
                let coal = catalog.coal_item;
                if self.workers[0].count(coal) >= 1 {
                    let dep = self.workers[0].count(coal).min(6) as i32;
                    let w = &mut self.workers[0];
                    w.stack.push(Task::Transfer {
                        machine_uid: Some(uid),
                        item: coal,
                        delta: dep,
                        as_fuel: true,
                    });
                    w.stack.push(Task::MoveTo(pos));
                    return true;
                }
                return self.resolve(catalog, world, coal, 4, Need::InHand);
            }
            if let Some(rid) = recipe {
                // Only gofer ports that have NO live connected belt!
                let unbelted = world
                    .machines
                    .get(&uid)
                    .map(|m| {
                        m.world_ports(catalog, world.scale, world.width, world.height)
                            .iter()
                            .any(|&(cell, _, dir, io)| {
                                io == PortIo::In && !world.port_is_belted(cell, dir, io)
                            })
                    })
                    .unwrap_or(false);
                if !unbelted {
                    continue;
                }
                let r = catalog.recipe(rid);
                // Never speculatively mass-produce one-off buildings, furniture props,
                // hand tools, or provisions during idle `Chore::Tend` — those are only
                // crafted on demand via `push_resolve_need`.
                if r.outputs
                    .iter()
                    .all(|&(oid, _)| is_one_off_item(catalog, oid))
                {
                    continue;
                }
                for &(in_id, iq) in &r.inputs {
                    let have_in = world
                        .machines
                        .get(&uid)
                        .and_then(|m| m.inputs.get(&in_id).copied())
                        .unwrap_or(0);
                    if have_in < iq.max(2) {
                        let burst = iq.saturating_mul(2).clamp(4, 6);
                        if self.workers[0].count(in_id) >= 1 {
                            let dep = self.workers[0].count(in_id).min(burst) as i32;
                            let w = &mut self.workers[0];
                            w.stack.push(Task::Transfer {
                                machine_uid: Some(uid),
                                item: in_id,
                                delta: dep,
                                as_fuel: false,
                            });
                            w.stack.push(Task::MoveTo(pos));
                            return true;
                        }
                        return self.resolve(catalog, world, in_id, burst, Need::InHand);
                    }
                }
            }
        }
        false
    }

    /// Unified `WorkerPool` task assignment for Mojos (`MojoTier::Dumb` → `Hauler` → `Builder`).
    /// Zero second AI; structurally unable to grief Isako's inventory or operational reserve!
    fn assign_mojo_task(
        &mut self,
        wid: usize,
        catalog: &Catalog,
        world: &mut World,
        rng: &mut impl Rng,
    ) {
        let tier = world.mojo_tier;
        let carry_cap: u32 = match tier {
            MojoTier::Dumb => 1,
            MojoTier::Hauler => 4,
            MojoTier::Builder => 8,
        };
        let isako_pos = self.workers[0].pos;
        let mojo_pos = self.workers[wid].pos;

        // First: if Mojo is already holding an item (e.g. after a cancelled transfer or mistake),
        // return it cleanly to a hungry consumer, a Storage crate, or the alcove (100% mass-conserved!).
        if let Some((&held_item, &held_qty)) = self.workers[wid].inventory.iter().next() {
            // Try feeding a burner if holding coal.
            if held_item == catalog.coal_item
                && let Some((uid, pos)) = self.coldest_furnace(wid, catalog, world)
            {
                self.workers[wid].stack.push(Task::Transfer {
                    machine_uid: Some(uid),
                    item: held_item,
                    delta: held_qty as i32,
                    as_fuel: true,
                });
                self.workers[wid].stack.push(Task::MoveTo(pos));
                return;
            }
            // Otherwise put it in the nearest Storage crate or the alcove.
            if let Some((uid, pos)) = world.storage_for(catalog, held_item, mojo_pos) {
                self.workers[wid].stack.push(Task::Transfer {
                    machine_uid: Some(uid),
                    item: held_item,
                    delta: held_qty as i32,
                    as_fuel: false,
                });
                self.workers[wid].stack.push(Task::MoveTo(pos));
            }
            return;
        }

        // Day-1 Dumb Mojo controlled comedy (~8% seeded chance, 100% conserved, 0% griefing!).
        if tier == MojoTier::Dumb && rng.random_range(0u8..100) < 8 {
            // WrongItemBonk: bounce to a burner carrying a harmless rock-mistake FX.
            if let Some(smelter_pos) = world
                .machines
                .values()
                .find(|m| catalog.machine(m.kind).fuel_tag && m.pos.manhattan(isako_pos) <= 12)
                .map(|m| m.pos)
            {
                world.push_fx(smelter_pos, FxKind::MojoBonk, 4);
                if self.bark_cooldown == 0 {
                    world.emit_bark(catalog, isako_pos, BarkEvent::MojoWrongItem);
                    self.bark_cooldown = 120;
                }
                self.workers[wid].stack.push(Task::Rest {
                    pos: smelter_pos,
                    bark: None,
                    ticks_left: 6,
                });
                self.workers[wid].stack.push(Task::MoveTo(smelter_pos));
                return;
            }
            // Otherwise distracted bounce / warm nap.
            self.workers[wid].stack.push(Task::Rest {
                pos: mojo_pos,
                bark: None,
                ticks_left: 8,
            });
            return;
        }

        // Builder tier: build unreserved belt/shaft ghosts tile-by-tile from Mall crate stock!
        if tier == MojoTier::Builder
            && let Some((gpos, req_item, build_ticks)) = world
                .kinetic_ghosts
                .iter()
                .chain(world.ghosts.iter())
                .filter_map(|(&p, g)| {
                    if world.reserved.contains_key(&p) {
                        return None;
                    }
                    if !matches!(
                        g,
                        GhostOp::BuildBelt { .. }
                            | GhostOp::BuildShaft { .. }
                            | GhostOp::BuildTunnel { .. }
                    ) {
                        return None;
                    }
                    let item = g.required_item(catalog)?;
                    let reserve = operational_reserve(catalog, item);
                    let has_crate_stock = world.machines.values().any(|m| {
                        matches!(
                            catalog.machine(m.kind).behavior,
                            MachineBehavior::Storage { .. }
                        ) && m.inputs.get(&item).copied().unwrap_or(0) > reserve
                    });
                    has_crate_stock.then_some((p, item, ghost_build_ticks(g)))
                })
                .min_by_key(|&(p, _, _)| (p.manhattan(mojo_pos), p))
            && let Some((crate_uid, crate_pos)) = world
                .machines
                .values()
                .find(|m| {
                    matches!(
                        catalog.machine(m.kind).behavior,
                        MachineBehavior::Storage { .. }
                    ) && m.inputs.get(&req_item).copied().unwrap_or(0)
                        > operational_reserve(catalog, req_item)
                })
                .map(|m| (m.uid, m.pos))
        {
            world.reserved.insert(gpos, self.workers[wid].id);
            let w = &mut self.workers[wid];
            w.stack.push(Task::PlaceGhost {
                pos: gpos,
                ticks_left: build_ticks,
            });
            w.stack.push(Task::MoveTo(gpos));
            w.stack.push(Task::Transfer {
                machine_uid: Some(crate_uid),
                item: req_item,
                delta: -1,
                as_fuel: false,
            });
            w.stack.push(Task::MoveTo(crate_pos));
            return;
        }

        if let Some((from, to, item, qty, as_fuel)) = self.pick_haul(wid, catalog, world, carry_cap)
        {
            push_haul(&mut self.workers[wid], from, to, item, qty, as_fuel);
            return;
        }

        // Idle wander: occasionally waddle into the Living Space for a nap or treat
        // bounce, otherwise hover near the threshold / Isako.
        let rest = if world.zones.living.w > 0
            && world.zones.living.h > 0
            && (world.mojo_buff_ticks > 0 || (world.tick + u64::from(wid as u16)).is_multiple_of(3))
        {
            living_interior_pos(
                world,
                2u16.saturating_add(wid as u16),
                world.zones.living.h.saturating_sub(2),
            )
        } else if mojo_pos.manhattan(isako_pos) > 8 {
            isako_pos
        } else {
            world.zones.threshold
        };
        self.workers[wid].stack.push(Task::Rest {
            pos: rest,
            bark: None,
            ticks_left: 10,
        });
        if mojo_pos != rest {
            self.workers[wid].stack.push(Task::MoveTo(rest));
        }
    }

    /// The furnace lowest on coal, counting what others are already bringing.
    fn coldest_furnace(&self, wid: usize, catalog: &Catalog, world: &World) -> Option<(u32, Pos)> {
        world
            .machines
            .values()
            .filter(|m| {
                catalog.machine(m.kind).fuel_tag && !machine_is_backed_up(catalog, world, m.uid)
            })
            .map(|m| {
                let coming: u32 = self
                    .tasks_of_others(wid)
                    .filter_map(|t| match t {
                        Task::Transfer {
                            machine_uid: Some(uid),
                            delta,
                            as_fuel: true,
                            ..
                        } if *uid == m.uid && *delta > 0 => Some(delta.unsigned_abs()),
                        _ => None,
                    })
                    .sum();
                (m.fuel_qty + coming, m.uid, m.pos)
            })
            .filter(|&(fuel, _, _)| fuel < STOKED)
            .min()
            .map(|(_, uid, pos)| (uid, pos))
    }

    /// Everything queued by the workers other than `wid`. Reading claims off their
    /// tasks means one can never outlive the job it was for.
    fn tasks_of_others(&self, wid: usize) -> impl Iterator<Item = &Task> {
        self.workers
            .iter()
            .enumerate()
            .filter(move |&(i, _)| i != wid)
            .flat_map(|(_, w)| &w.stack)
    }

    /// The most useful thing for a Mojo to carry, that nobody else is on already:
    /// `(from, to, item, qty, as_fuel)`.
    ///
    /// Coal for the furnaces first, then parts for what Isako is making, then
    /// finished goods, then whatever is lying about. It all goes to a furnace or to
    /// storage, never straight into Isako's pockets.
    fn pick_haul(
        &self,
        wid: usize,
        catalog: &Catalog,
        world: &World,
        carry_cap: u32,
    ) -> Option<Haul> {
        let here = self.workers[wid].pos;
        let taken_from = |uid: u32, item: ItemId| -> u32 {
            self.tasks_of_others(wid)
                .filter_map(|t| match t {
                    Task::Transfer {
                        machine_uid: Some(u),
                        item: i,
                        delta,
                        ..
                    } if *u == uid && *i == item && *delta < 0 => Some(delta.unsigned_abs()),
                    _ => None,
                })
                .sum()
        };
        // Piles are claimed by whoever is walking there.
        let left_in_pile = |pos: Pos, qty: u32| -> u32 {
            let claims = self
                .tasks_of_others(wid)
                .filter(|t| matches!(t, Task::MoveTo(p) if *p == pos))
                .count() as u32;
            qty.saturating_sub(claims * carry_cap)
        };
        let piles: Vec<(Pos, ItemId, u32)> = world
            .floor_piles()
            .map(|(p, item, qty)| (p, item, left_in_pile(p, qty)))
            .filter(|&(_, _, qty)| qty > 0)
            .collect();
        // What `m` could hand over: finished goods, or anything if it is storage.
        let on_offer = |m: &crate::factory::world::MachineInstance, item: ItemId| -> u32 {
            let mut qty = m.outputs.get(&item).copied().unwrap_or(0);
            if world.is_storage(catalog, m) {
                qty += m.inputs.get(&item).copied().unwrap_or(0);
            }
            qty.saturating_sub(taken_from(m.uid, item))
        };

        let coal = catalog.coal_item;
        if let Some((uid, pos)) = self.coldest_furnace(wid, catalog, world) {
            let from_piles = piles
                .iter()
                .filter(|&&(_, item, _)| item == coal)
                .map(|&(p, _, qty)| (None, p, qty));
            let from_machines = world
                .machines
                .values()
                .map(|m| (Some(m.uid), m.pos, on_offer(m, coal)))
                .filter(|&(_, _, qty)| qty > 0);
            if let Some((source, at, qty)) = from_piles
                .chain(from_machines)
                .min_by_key(|&(uid, p, _)| (here.manhattan(p) + p.manhattan(pos), uid, p))
            {
                let qty = qty.min(carry_cap);
                return Some(((source, at), (uid, pos), coal, qty, true));
            }
        }

        let alcove = world.alcove_storage(catalog);
        if let Some((alcove_uid, alcove_pos)) = alcove {
            for (&item, &wanted) in &self.wanted {
                if self.at_bench(catalog, world, item) >= wanted {
                    continue;
                }
                if let Some((m, qty)) = world
                    .machines
                    .values()
                    .filter(|m| m.uid != alcove_uid)
                    .map(|m| (m, on_offer(m, item)))
                    .filter(|&(_, qty)| qty > 0)
                    .min_by_key(|(m, _)| (here.manhattan(m.pos), m.uid))
                {
                    let qty = qty.min(carry_cap);
                    let from = (Some(m.uid), m.pos);
                    return Some((from, (alcove_uid, alcove_pos), item, qty, false));
                }
            }
        }

        // Goods nobody is short of stay in the machine. It then stops using up
        // ingots that Isako needs for something else.
        let useful = |item: ItemId| {
            self.whims.doing == Some(Chore::Project(item))
                || world
                    .macro_project
                    .as_ref()
                    .is_some_and(|p| p.remaining(item) > 0)
                || world
                    .machines
                    .values()
                    .filter(|m| world.is_storage(catalog, m))
                    .map(|m| m.inputs.get(&item).copied().unwrap_or(0))
                    .sum::<u32>()
                    < operational_reserve(catalog, item)
        };
        let finished = world
            .machines
            .values()
            .filter(|m| {
                matches!(
                    catalog.machine(m.kind).behavior,
                    MachineBehavior::Processor { .. } | MachineBehavior::ChatMiner { .. }
                ) && !m
                    .world_ports(catalog, world.scale, world.width, world.height)
                    .iter()
                    .any(|&(cell, _, dir, io)| {
                        io == PortIo::Out && world.port_is_belted(cell, dir, io)
                    })
            })
            .flat_map(|m| {
                m.outputs
                    .keys()
                    .map(move |&item| (m, item, on_offer(m, item)))
            })
            .filter(|&(_, item, qty)| qty > 0 && useful(item))
            .min_by_key(|&(m, item, _)| (here.manhattan(m.pos), m.uid, item));
        if let Some((m, item, qty)) = finished
            && let Some(to) = world.storage_for(catalog, item, m.pos)
        {
            return Some(((Some(m.uid), m.pos), to, item, qty.min(carry_cap), false));
        }

        piles
            .into_iter()
            .filter(|&(p, _, _)| world.coal_heap != Some(p))
            .min_by_key(|&(p, _, _)| (here.manhattan(p), p))
            .and_then(|(p, item, qty)| {
                let to = world.storage_for(catalog, item, p)?;
                Some(((None, p), to, item, qty.min(carry_cap), false))
            })
    }

    /// Walk a worker who is inside the chat back to its east margin. Returns `true`
    /// while still on the way; afterwards the worker is out in the workshop.
    fn walk_out_of_chat(
        &mut self,
        wid: usize,
        world: &World,
        quarry: &ChatQuarry,
        chat_rows: &[ChatScanRow],
    ) -> bool {
        let worker = &mut self.workers[wid];
        if let Some(cur) = worker.active_chat_pos
            && let Some(exit) = quarry.seam_entry(chat_rows, cur.1)
            && cur.0 < exit.0
        {
            let next = quarry.step_chat_walk(chat_rows, cur, exit, 2);
            worker.active_chat_pos = Some(next);
            worker.pos.y = next.1.clamp(1, world.height.saturating_sub(1));
            return true;
        }
        worker.active_chat_pos = None;
        false
    }

    /// Advance the top task on `workers[wid].stack` by 1 tick with cheap `still_valid` guards.
    fn step_worker(
        &mut self,
        wid: usize,
        catalog: &Catalog,
        world: &mut World,
        quarry: &mut ChatQuarry,
        chat_rows: &[ChatScanRow],
    ) {
        let Some(top) = self.workers[wid].stack.last().cloned() else {
            self.workers[wid].active_chat_pos = None;
            return;
        };
        if !matches!(top, Task::MineChat { .. }) {
            self.workers[wid].active_chat_pos = None;
        }

        match top {
            Task::MoveTo(target) => {
                // Day-1 Dumb Mojos waddle at 0.5x speed unless kirabug-boosted.
                if self.workers[wid].kind == WorkerKind::Mojo
                    && world.mojo_tier == MojoTier::Dumb
                    && world.mojo_buff_ticks == 0
                {
                    self.workers[wid].move_accum = self.workers[wid].move_accum.wrapping_add(1);
                    if self.workers[wid].move_accum % 2 == 1 {
                        return;
                    }
                }
                let cur = self.workers[wid].pos;
                match step_avoiding_obstacles(cur, target, world) {
                    Some(next) => {
                        self.workers[wid].pos = next;
                    }
                    None => {
                        self.workers[wid].stack.pop();
                    }
                }
            }

            Task::MineChat {
                target_ore,
                ores_needed,
                ticks_budget,
                cooldown,
            } => {
                self.recent_mine_ticks = self.recent_mine_ticks.saturating_add(1);
                let tool = self.workers[wid]
                    .equipped_tool
                    .and_then(|it| catalog.tool_by_item(it));
                let mine_ticks = tool.map_or(3, |t| t.mine_ticks);
                let vein_mult = tool.map_or(1, |t| t.vein_mult);
                let deep_bore_q8 = tool.map_or(128, |t| t.deep_bore_q8.saturating_mul(4).max(128));

                // Smoothly walk back to the east chat border when done or out of budget!
                let pockets_full =
                    target_ore.is_some_and(|t| self.workers[wid].room_for(catalog, t) == 0);
                if ores_needed == 0 || ticks_budget <= 1 || pockets_full {
                    if self.walk_out_of_chat(wid, world, quarry, chat_rows) {
                        return;
                    }
                    self.workers[wid].stack.pop();
                    return;
                }
                if let Some(Task::MineChat {
                    ticks_budget: b, ..
                }) = self.workers[wid].stack.last_mut()
                {
                    *b -= 1;
                }

                // Target a letter in upper-third chat that she can walk up to, entering
                // through the east margin level with where she stands in the workshop.
                // If the desired ore exists nowhere in upper-third chat and Isako already
                // probed chat (~16 ticks), fall through cleanly to west-seam deep-bore so a
                // period-free or vowel-free chat can never stall progression!
                let cur_cp = self.workers[wid]
                    .active_chat_pos
                    .or_else(|| quarry.seam_entry(chat_rows, self.workers[wid].pos.y));
                let chat_has_target =
                    target_ore.is_none_or(|want| quarry.has_unmined_ore(catalog, chat_rows, want));
                let target_in_west_seam = target_ore.is_some_and(|want| {
                    catalog
                        .ores
                        .iter()
                        .any(|o| o.item == want && o.west_seam_weight > 0)
                });
                let prefer_west_seam = !chat_has_target
                    && target_in_west_seam
                    && ticks_budget > 24
                    && ticks_budget <= 144;
                if !prefer_west_seam
                    && let Some(cur) = cur_cp
                    && let Some(target) =
                        quarry.select_frontier_target(catalog, chat_rows, target_ore, cur_cp)
                {
                    let goal = (u16::from(target.stand_col), u16::from(target.stand_row));
                    let dist = cur.0.abs_diff(goal.0) + cur.1.abs_diff(goal.1);
                    // Physically walk through empty/cleared chat cells (<= 2 tiles/tick) before mining!
                    if dist > 1 {
                        let next = quarry.step_chat_walk(chat_rows, cur, goal, 2);
                        self.workers[wid].active_chat_pos = Some(next);
                        self.workers[wid].pos.y = next.1.clamp(1, world.height.saturating_sub(1));
                        return;
                    }
                    self.workers[wid].active_chat_pos = Some(goal);
                    self.workers[wid].pos.y = goal.1.clamp(1, world.height.saturating_sub(1));

                    if cooldown > 0 {
                        if let Some(Task::MineChat { cooldown: c, .. }) =
                            self.workers[wid].stack.last_mut()
                        {
                            *c -= 1;
                        }
                        return;
                    }

                    let mut got_target = 0u8;
                    if let Some(hit) = quarry.mine_exposed_cell(
                        catalog,
                        chat_rows,
                        target.cell_row,
                        target.cell_col,
                        vein_mult,
                    ) {
                        let kept = self.collect_ore(
                            wid,
                            catalog,
                            world,
                            (hit.item, hit.qty),
                            target_ore,
                            u32::from(ores_needed),
                        );
                        let pos = self.workers[wid].pos;
                        world.push_fx(
                            pos,
                            FxKind::Strike {
                                chat_cell: hit.chat_cell,
                            },
                            2,
                        );
                        if wid == 0 && self.bark_cooldown == 0 {
                            let wrong_ore =
                                !chat_has_target && target_ore.is_some_and(|want| want != hit.item);
                            let ev = if wrong_ore {
                                BarkEvent::MissingOre
                            } else {
                                BarkEvent::ManualMining
                            };
                            world.emit_bark(catalog, pos, ev);
                            self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                        }
                        if target_ore.is_none() || target_ore == Some(hit.item) {
                            got_target = kept.min(u32::from(u8::MAX)) as u8;
                        }
                    }
                    if let Some(Task::MineChat {
                        ores_needed: rem,
                        cooldown: c,
                        ..
                    }) = self.workers[wid].stack.last_mut()
                    {
                        *rem = rem.saturating_sub(got_target);
                        *c = mine_ticks.saturating_sub(1);
                    }
                    return;
                }

                // Quiet-chat west-seam sub-strata deep-bore fallback (at the workshop border).
                if self.walk_out_of_chat(wid, world, quarry, chat_rows) {
                    return;
                }
                if cooldown > 0 {
                    if let Some(Task::MineChat { cooldown: c, .. }) =
                        self.workers[wid].stack.last_mut()
                    {
                        *c -= 1;
                    }
                    return;
                }
                let mut got_target = 0u8;
                // Pass `&[]` so this west-seam deep-bore fallback always bores sub-strata
                // instead of re-entering the dry chat frontier!
                if let Some(hit) =
                    quarry.mine_strike(catalog, &[], target_ore, vein_mult, deep_bore_q8)
                {
                    let kept = self.collect_ore(
                        wid,
                        catalog,
                        world,
                        (hit.item, hit.qty),
                        target_ore,
                        u32::from(ores_needed),
                    );
                    let pos = self.workers[wid].pos;
                    world.push_fx(
                        pos,
                        FxKind::Strike {
                            chat_cell: hit.chat_cell,
                        },
                        2,
                    );
                    if wid == 0 && self.bark_cooldown == 0 {
                        world.emit_bark(catalog, pos, BarkEvent::ManualMining);
                        self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                    }
                    if target_ore.is_none() || target_ore == Some(hit.item) {
                        got_target = kept.min(u32::from(u8::MAX)) as u8;
                    }
                }
                if ores_needed <= got_target {
                    self.workers[wid].stack.pop();
                } else if let Some(Task::MineChat {
                    ores_needed: rem,
                    cooldown: c,
                    ..
                }) = self.workers[wid].stack.last_mut()
                {
                    *rem = rem.saturating_sub(got_target);
                    *c = mine_ticks.saturating_sub(1);
                }
            }

            Task::HandCraft { recipe } => {
                let r = catalog.recipe(recipe);
                let Some(hand_ticks) = r.hand_ticks else {
                    self.workers[wid].stack.pop();
                    return;
                };
                if self.workers[wid].active_craft.is_none() {
                    // Verify inputs and lock them inside ActiveCraft (100% conserved!).
                    let has_all = r
                        .inputs
                        .iter()
                        .all(|&(id, q)| self.at_bench(catalog, world, id) >= q);
                    if !has_all {
                        self.workers[wid].stack.pop();
                        return;
                    }
                    let mut held = Vec::with_capacity(r.inputs.len());
                    for &(id, q) in &r.inputs {
                        self.take_at_bench(catalog, world, id, q);
                        held.push((id, q));
                    }
                    self.workers[wid].active_craft = Some(ActiveCraft {
                        recipe,
                        held_inputs: held,
                        remaining_q8: u32::from(hand_ticks) << 8,
                    });
                    *self.recent_hand_crafts.entry(recipe).or_insert(0) += 1;
                    if hand_ticks >= 24 && self.bark_cooldown == 0 {
                        let pos = self.workers[wid].pos;
                        world.emit_bark(catalog, pos, BarkEvent::SlowHandCraft);
                        self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                    }
                }
                if let Some(ac) = self.workers[wid].active_craft.as_mut() {
                    ac.remaining_q8 = ac.remaining_q8.saturating_sub(u32::from(world.focus_q8));
                    if ac.remaining_q8 == 0
                        && let Some(done) = self.workers[wid].active_craft.take()
                    {
                        for (id, q) in done.held_inputs {
                            *world.ledger.recipe_in.entry(id).or_insert(0) += u64::from(q);
                        }
                        for &(oid, oq) in &r.outputs {
                            self.give(wid, catalog, world, oid, oq);
                            *world.ledger.recipe_out.entry(oid).or_insert(0) += u64::from(oq);
                        }
                        self.workers[wid].stack.pop();
                    }
                }
            }

            Task::PlaceGhost {
                pos: gpos,
                ticks_left,
            } => {
                // Structural proximity guard: never teleport-build from afar!
                if self.workers[wid].pos.manhattan(gpos) > 1 {
                    self.approach(wid, world, gpos);
                    return;
                }
                // Check ghost still exists & worker still holds the required item
                // while spending visible build ticks at this single tile.
                let use_kinetic = match (world.ghosts.get(&gpos), world.kinetic_ghosts.get(&gpos)) {
                    (Some(sg), Some(kg)) => kg.build_priority(catalog) < sg.build_priority(catalog),
                    (None, Some(_)) => true,
                    _ => false,
                };
                let peek_item = if use_kinetic {
                    world
                        .kinetic_ghosts
                        .get(&gpos)
                        .and_then(|g| g.required_item(catalog))
                } else {
                    world
                        .ghosts
                        .get(&gpos)
                        .and_then(|g| g.required_item(catalog))
                };
                let Some(req_item) = peek_item else {
                    world.reserved.remove(&gpos);
                    self.workers[wid].stack.pop();
                    return;
                };
                if self.workers[wid].count(req_item) < 1 {
                    world.reserved.remove(&gpos);
                    self.workers[wid].stack.pop();
                    return;
                }
                if ticks_left > 1 {
                    if let Some(Task::PlaceGhost { ticks_left: t, .. }) =
                        self.workers[wid].stack.last_mut()
                    {
                        *t -= 1;
                    }
                    return;
                }

                world.reserved.remove(&gpos);
                let ghost_opt = if use_kinetic {
                    world.kinetic_ghosts.remove(&gpos)
                } else {
                    world.ghosts.remove(&gpos)
                };
                world.on_ghost_removed(gpos);
                let Some(ghost) = ghost_opt else {
                    self.workers[wid].stack.pop();
                    return;
                };
                let mut replaced: Option<ItemId> = None;
                let placed = match ghost.clone() {
                    GhostOp::BuildMachine {
                        kind,
                        recipe,
                        target_ore,
                    } => world
                        .place_machine_raw(catalog, kind, gpos, recipe, target_ore)
                        .is_some(),
                    GhostOp::BuildBelt {
                        dir,
                        tier,
                        backing_item,
                    } => {
                        if let Some(c) = world.cell_mut(gpos)
                            && c.surface.is_open()
                        {
                            c.surface = SurfaceTile::Belt {
                                dir,
                                tier,
                                backing_item,
                                item: None,
                            };
                            if matches!(c.ground, GroundTile::Wildflower | GroundTile::Reed) {
                                c.ground = GroundTile::Dirt;
                            }
                            true
                        } else {
                            false
                        }
                    }
                    GhostOp::BuildShaft { horiz, vert } => {
                        match world.cell_mut(gpos).map(|c| &mut c.kinetic) {
                            Some(slot @ KineticTile::None) => {
                                *slot = KineticTile::Shaft {
                                    horiz,
                                    vert,
                                    backing_item: catalog.shaft_item,
                                };
                                true
                            }
                            Some(KineticTile::Shaft {
                                horiz: eh,
                                vert: ev,
                                ..
                            }) => {
                                // Merge axis flags cleanly without consuming an extra shaft item!
                                *eh |= horiz;
                                *ev |= vert;
                                false
                            }
                            _ => false,
                        }
                    }
                    GhostOp::BuildTunnel { dir, role, span } => {
                        if let Some(c) = world.cell_mut(gpos)
                            && c.surface.is_open()
                        {
                            c.surface = SurfaceTile::Tunnel {
                                dir,
                                role,
                                span,
                                backing_item: catalog.tunnel_item,
                                item: None,
                            };
                            if matches!(c.ground, GroundTile::Wildflower | GroundTile::Reed) {
                                c.ground = GroundTile::Dirt;
                            }
                            true
                        } else {
                            false
                        }
                    }
                    GhostOp::BuildSplitter { dir, filter } => {
                        if let Some(c) = world.cell_mut(gpos)
                            && c.surface.is_open()
                        {
                            c.surface = SurfaceTile::Splitter {
                                dir,
                                filter,
                                toggle: false,
                                backing_item: catalog.splitter_item,
                                item: None,
                            };
                            if matches!(c.ground, GroundTile::Wildflower | GroundTile::Reed) {
                                c.ground = GroundTile::Dirt;
                            }
                            true
                        } else {
                            false
                        }
                    }
                    GhostOp::BuildBridge { backing_item } => {
                        if let Some(c) = world.cell_mut(gpos)
                            && matches!(c.surface, SurfaceTile::Water)
                        {
                            c.surface = SurfaceTile::Bridge { backing_item };
                            true
                        } else {
                            false
                        }
                    }
                    GhostOp::BuildBench { backing_item } => world.place_bench(gpos, backing_item),
                    GhostOp::UpgradeMachine { kind } => {
                        if let Some(SurfaceTile::MachinePart { machine_uid, .. }) =
                            world.cell(gpos).map(|c| c.surface)
                            && let Some(m) = world.machines.get_mut(&machine_uid)
                        {
                            let old_item = catalog.machine(m.kind).item;
                            m.kind = kind;
                            replaced = Some(old_item);
                            true
                        } else {
                            false
                        }
                    }
                    GhostOp::UpgradeBelt { tier, backing_item } => {
                        if let Some(c) = world.cell_mut(gpos)
                            && let SurfaceTile::Belt {
                                tier: cur_t,
                                backing_item: cur_b,
                                ..
                            } = &mut c.surface
                            && *cur_t < tier
                        {
                            let old_item = *cur_b;
                            *cur_t = tier;
                            *cur_b = backing_item;
                            replaced = Some(old_item);
                            true
                        } else {
                            false
                        }
                    }
                    GhostOp::DeconstructSurface => false,
                };
                if placed {
                    self.workers[wid].take_item(req_item, 1);
                    if let Some(old_item) = replaced {
                        self.give(wid, catalog, world, old_item, 1);
                    }
                    world.push_fx(gpos, FxKind::CompileFlash, 2);
                    match &ghost {
                        GhostOp::BuildMachine { kind, .. } | GhostOp::UpgradeMachine { kind } => {
                            let label = catalog.item(catalog.machine(*kind).item).name.clone();
                            world.record_build(label, false);
                        }
                        GhostOp::BuildShaft { .. } => world.record_build("Shaft", true),
                        GhostOp::BuildBelt { tier, .. } | GhostOp::UpgradeBelt { tier, .. } => {
                            world.record_build(
                                if *tier >= 3 { "Express Belt" } else { "Belt" },
                                true,
                            );
                        }
                        GhostOp::BuildTunnel { .. } => world.record_build("Tunnel", true),
                        GhostOp::BuildSplitter { .. } => world.record_build("Splitter", true),
                        GhostOp::BuildBridge { .. } => world.record_build("Wooden Bridge", true),
                        GhostOp::BuildBench { .. } => world.record_build("Bench", false),
                        GhostOp::DeconstructSurface => {}
                    }
                    if !self.celebrated_first_belt
                        && matches!(ghost, GhostOp::BuildBelt { .. })
                        && world.belt_count() >= 4
                    {
                        self.celebrated_first_belt = true;
                        world.emit_bark(catalog, gpos, BarkEvent::FirstBeltConnected);
                    }
                }
                self.workers[wid].stack.pop();
            }

            Task::RemoveEntity { pos, ticks_left } => {
                // Guard: valid iff a `DeconstructSurface` ghost OR a harvestable natural `Rock` exists here.
                let is_deconstruct =
                    matches!(world.ghosts.get(&pos), Some(GhostOp::DeconstructSurface));
                let is_rock = world.is_harvestable_rock(pos);
                if !is_deconstruct && !is_rock {
                    world.reserved.remove(&pos);
                    self.workers[wid].stack.pop();
                    return;
                }
                if self.workers[wid].pos.manhattan(pos) > 1 {
                    self.approach(wid, world, pos);
                    return;
                }
                if ticks_left > 1 {
                    if let Some(Task::RemoveEntity { ticks_left: t, .. }) =
                        self.workers[wid].stack.last_mut()
                    {
                        *t -= 1;
                    }
                    return;
                }
                world.reserved.remove(&pos);
                world.ghosts.remove(&pos);
                world.on_ghost_removed(pos);
                let mut refund = Vec::new();
                if let Some(SurfaceTile::MachinePart { machine_uid, .. }) =
                    world.cell(pos).map(|c| c.surface)
                {
                    if let Some(items) = world.remove_machine_raw(catalog, machine_uid) {
                        refund = items;
                    }
                } else {
                    refund = world.remove_surface_tile_raw(catalog, pos);
                }
                for (id, qty) in refund {
                    self.give(wid, catalog, world, id, qty);
                }
                self.workers[wid].stack.pop();
            }

            Task::Transfer {
                machine_uid,
                item,
                delta,
                as_fuel,
            } => {
                if let Some(uid) = machine_uid {
                    if delta > 0 {
                        let want = delta as u32;
                        let have = self.workers[wid].count(item).min(want);
                        if have > 0
                            && let Some(m) = world.machines.get_mut(&uid)
                        {
                            if as_fuel && m.accepts_fuel(catalog, item) {
                                self.workers[wid].take_item(item, have);
                                m.fuel_item = Some(item);
                                m.fuel_qty += have;
                            } else if !as_fuel && m.accepts_input(catalog, item) {
                                self.workers[wid].take_item(item, have);
                                *m.inputs.entry(item).or_insert(0) += have;
                            }
                            let gofering = !matches!(
                                catalog.machine(m.kind).behavior,
                                MachineBehavior::Storage { .. } | MachineBehavior::Utility { .. }
                            );
                            if wid == 0 && gofering {
                                let trips = self.recent_gofer_trips.entry(uid).or_insert(0);
                                *trips += 1;
                                self.last_gofer_hint = Some((None, uid, item));
                                if *trips >= 2 && self.bark_cooldown == 0 {
                                    let pos = self.workers[0].pos;
                                    world.emit_bark(catalog, pos, BarkEvent::HumanGofer);
                                    self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                                }
                            }
                        }
                    } else if delta < 0 {
                        let want = delta
                            .unsigned_abs()
                            .min(self.workers[wid].room_for(catalog, item));
                        let from_storage = world
                            .machines
                            .get(&uid)
                            .is_some_and(|m| world.is_storage(catalog, m));
                        if let Some(m) = world.machines.get_mut(&uid) {
                            let mut taken = 0u32;
                            if let Some(out) = m.outputs.get_mut(&item)
                                && *out > 0
                            {
                                let t = (*out).min(want);
                                *out -= t;
                                taken += t;
                            }
                            if taken < want
                                && from_storage
                                && let Some(slot) = m.inputs.get_mut(&item)
                            {
                                let t = (*slot).min(want - taken);
                                *slot -= t;
                                taken += t;
                            }
                            self.workers[wid].add_item(item, taken);
                        }
                    }
                } else if delta > 0 {
                    // Drop excess items onto an open FloorPile at worker's current pos (100% conserved!).
                    let pos = self.workers[wid].pos;
                    let want = delta as u32;
                    let have = self.workers[wid].count(item).min(want);
                    if have > 0 {
                        let placed = world.drop_floor_pile(pos, item, have);
                        if placed > 0 {
                            self.workers[wid].take_item(item, placed);
                            world.push_fx(pos, FxKind::CompileFlash, 2);
                            let bark = if world.coal_heap == Some(pos) {
                                BarkEvent::CoalHeap
                            } else {
                                BarkEvent::FloorStash
                            };
                            if wid == 0 && self.bark_cooldown == 0 {
                                world.emit_bark(catalog, pos, bark);
                                self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                            }
                        }
                    }
                } else if delta < 0 {
                    // Pull from FloorPile first, otherwise scoop `item` directly off a belt
                    // at `pos` (or 1-tile neighbor if the belt slid forward while walking!).
                    let pos = self.workers[wid].pos;
                    let want = delta
                        .unsigned_abs()
                        .min(self.workers[wid].room_for(catalog, item));
                    let from_pile = world.take_floor_pile(pos, item, want);
                    if from_pile > 0 {
                        self.workers[wid].add_item(item, from_pile);
                    } else if want > 0 && scoop_belt_item_near(world, pos, item) {
                        self.workers[wid].add_item(item, 1);
                    }
                }
                self.workers[wid].stack.pop();
            }

            Task::SetRecipe {
                machine_uid,
                recipe,
            } => {
                let mut ejected: Vec<(ItemId, u32)> = Vec::new();
                if let Some(m) = world.machines.get_mut(&machine_uid)
                    && m.active_craft.is_none()
                {
                    let r = catalog.recipe(recipe);
                    ejected = m
                        .inputs
                        .iter()
                        .filter(|&(id, &q)| q > 0 && !r.inputs.iter().any(|&(req, _)| req == *id))
                        .map(|(&id, &q)| (id, q))
                        .collect();
                    for &(id, _) in &ejected {
                        m.inputs.remove(&id);
                    }
                    m.recipe = Some(recipe);
                    m.starved_ticks = 0;
                }
                for (id, qty) in ejected {
                    self.give(wid, catalog, world, id, qty);
                }
                self.workers[wid].stack.pop();
            }

            Task::TendTree {
                pos,
                plant,
                ticks_left,
            } => {
                if self.workers[wid].pos.manhattan(pos) > 1 {
                    self.approach(wid, world, pos);
                    return;
                }
                if ticks_left > 1 {
                    if let Some(Task::TendTree { ticks_left: t, .. }) =
                        self.workers[wid].stack.last_mut()
                    {
                        *t -= 1;
                    }
                    return;
                }
                if plant {
                    if self.workers[wid].count(catalog.tree_seed_item) >= 1 && world.plant_tree(pos)
                    {
                        self.workers[wid].take_item(catalog.tree_seed_item, 1);
                        world.push_fx(pos, FxKind::CompileFlash, 2);
                        world.record_build("Tree Sapling", true);
                        if wid == 0 && self.bark_cooldown == 0 {
                            world.emit_bark(catalog, pos, BarkEvent::TreeFarm);
                            self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                        }
                    }
                } else if let Some(yields) = world.chop_mature_tree(catalog, pos) {
                    for (id, qty) in yields {
                        self.give(wid, catalog, world, id, qty);
                    }
                    world.push_fx(pos, FxKind::CompileFlash, 2);
                    if wid == 0 && self.bark_cooldown == 0 {
                        world.emit_bark(catalog, pos, BarkEvent::TreeFarm);
                        self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                    }
                }
                self.workers[wid].stack.pop();
            }

            Task::Trade {
                post_uid,
                sell_item,
                buy_recipe,
            } => {
                let post_pos = world
                    .machines
                    .get(&post_uid)
                    .map(|m| m.pos)
                    .unwrap_or(self.workers[wid].pos);
                if let Some((item, qty)) = sell_item {
                    let have = self.workers[wid].count(item).min(qty);
                    let unit_val = u32::from(catalog.item(item).export_value);
                    if have > 0 && unit_val > 0 {
                        let credits = have.saturating_mul(unit_val);
                        self.workers[wid].take_item(item, have);
                        *world.ledger.depot_exported.entry(item).or_insert(0) += u64::from(have);
                        self.workers[wid].add_item(catalog.credit_item, credits);
                        *world
                            .ledger
                            .recipe_out
                            .entry(catalog.credit_item)
                            .or_insert(0) += u64::from(credits);
                        world.push_fx(
                            post_pos,
                            FxKind::TradeParcel {
                                incoming: false,
                                text: format!("» +{credits}c"),
                            },
                            8,
                        );
                        if wid == 0 && self.bark_cooldown == 0 {
                            world.emit_bark(catalog, post_pos, BarkEvent::TradeMarket);
                            self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                        }
                    }
                }
                if let Some(rid) = buy_recipe {
                    let r = catalog.recipe(rid);
                    let can_pay = r
                        .inputs
                        .iter()
                        .all(|&(id, q)| self.workers[wid].count(id) >= q);
                    if can_pay {
                        for &(id, q) in &r.inputs {
                            self.workers[wid].take_item(id, q);
                            *world.ledger.recipe_in.entry(id).or_insert(0) += u64::from(q);
                        }
                        let mut label = String::new();
                        for &(oid, oq) in &r.outputs {
                            self.give(wid, catalog, world, oid, oq);
                            *world.ledger.recipe_out.entry(oid).or_insert(0) += u64::from(oq);
                            if label.is_empty() {
                                label = format!("« +{oq} {}", catalog.item(oid).name);
                            }
                        }
                        world.push_fx(
                            post_pos,
                            FxKind::TradeParcel {
                                incoming: true,
                                text: label,
                            },
                            8,
                        );
                        if wid == 0 && self.bark_cooldown == 0 {
                            world.emit_bark(catalog, post_pos, BarkEvent::TradeMarket);
                            self.bark_cooldown = GRUMBLE_COOLDOWN_TICKS;
                        }
                    }
                }
                self.workers[wid].stack.pop();
            }

            Task::Rest {
                pos,
                bark,
                ticks_left,
            } => {
                if let Some(ev) = bark
                    && self.bark_cooldown == 0
                {
                    world.emit_bark(catalog, pos, ev);
                    self.bark_cooldown = 160;
                }
                let here = self.workers[wid].pos;
                if ticks_left.is_multiple_of(DRIFT_TICKS)
                    && here == pos
                    && let Some(next) = drift(here, world)
                {
                    self.workers[wid].pos = next;
                    if let Some(Task::Rest { pos, .. }) = self.workers[wid].stack.last_mut() {
                        *pos = next;
                    }
                }
                if ticks_left <= 1 {
                    self.workers[wid].stack.pop();
                } else if let Some(Task::Rest {
                    ticks_left: t,
                    bark: b,
                    ..
                }) = self.workers[wid].stack.last_mut()
                {
                    *t -= 1;
                    *b = None;
                }
            }

            Task::Laze {
                pos,
                pastime,
                ticks_left,
            } => self.step_lazing(wid, catalog, world, pos, pastime, ticks_left),

            Task::Bookshelf { put } => {
                let book = catalog.book_item;
                if !put {
                    if world.shelved_books > 0 {
                        world.shelved_books -= 1;
                        self.workers[wid].add_item(book, 1);
                    }
                } else if world.shelved_books < world.shelf_space(catalog) {
                    world.shelved_books += self.workers[wid].take_item(book, 1);
                }
                self.workers[wid].stack.pop();
            }

            Task::Fish {
                bank,
                water,
                ticks_left,
            } => self.step_fishing(wid, catalog, world, bank, water, ticks_left),

            Task::TendFlower {
                pos,
                plant,
                ticks_left,
            } => {
                let w = &mut self.workers[wid];
                if w.pos.manhattan(pos) > 1 {
                    self.approach(wid, world, pos);
                    return;
                }
                if ticks_left > 1 {
                    if let Some(Task::TendFlower { ticks_left: t, .. }) =
                        self.workers[wid].stack.last_mut()
                    {
                        *t -= 1;
                    }
                    return;
                }
                self.workers[wid].stack.pop();
                let acted = match plant {
                    Some(species) => {
                        let seed = catalog.flower_seed_item;
                        if self.workers[wid].count(seed) >= 1
                            && world.plant_flower(catalog, pos, species)
                        {
                            self.workers[wid].take_item(seed, 1);
                            true
                        } else {
                            false
                        }
                    }
                    None => world.weed_flower(pos),
                };
                if acted {
                    world.push_fx(pos, FxKind::CompileFlash, 2);
                    if wid == 0 {
                        self.whims.satisfy_beauty(140);
                    }
                    if self.bark_cooldown == 0 {
                        world.emit_bark(catalog, pos, BarkEvent::Gardening);
                        self.bark_cooldown = 160;
                    }
                }
            }

            Task::LayFloor { pos, ticks_left } => {
                let w = &mut self.workers[wid];
                if w.pos.manhattan(pos) > 1 {
                    self.approach(wid, world, pos);
                    return;
                }
                if ticks_left > 1 {
                    if let Some(Task::LayFloor { ticks_left: t, .. }) =
                        self.workers[wid].stack.last_mut()
                    {
                        *t -= 1;
                    }
                    return;
                }
                self.workers[wid].stack.pop();
                let plank = catalog.wood_plank_item;
                if self.workers[wid].count(plank) >= 1 && world.lay_living_plank(pos, plank) {
                    self.workers[wid].take_item(plank, 1);
                    world.push_fx(pos, FxKind::CompileFlash, 2);
                    world.record_build("Wood Floor", true);
                    if wid == 0 {
                        self.whims.satisfy_beauty(140);
                    }
                    if self.bark_cooldown == 0 {
                        world.emit_bark(catalog, pos, BarkEvent::Flooring);
                        self.bark_cooldown = 160;
                    }
                }
            }

            Task::MoveProp {
                slot,
                from,
                to,
                picked_up,
                ticks_left,
            } => {
                if !world.living_props.contains_key(&slot) {
                    self.workers[wid].stack.pop();
                    return;
                }
                if !picked_up {
                    if self.workers[wid].pos.manhattan(from) > 1 {
                        self.approach(wid, world, from);
                        return;
                    }
                    if let Some(Task::MoveProp { picked_up: p, .. }) =
                        self.workers[wid].stack.last_mut()
                    {
                        *p = true;
                    }
                    self.approach(wid, world, to);
                    return;
                }
                if self.workers[wid].pos.manhattan(to) > 1 {
                    self.approach(wid, world, to);
                    return;
                }
                if ticks_left > 1 {
                    if let Some(Task::MoveProp { ticks_left: t, .. }) =
                        self.workers[wid].stack.last_mut()
                    {
                        *t -= 1;
                    }
                    return;
                }
                self.workers[wid].stack.pop();
                if world
                    .score_prop_pos(catalog, slot, to, Some(slot))
                    .is_some()
                {
                    world.living_prop_pos.insert(slot, to);
                    world.push_fx(to, FxKind::CompileFlash, 3);
                    if wid == 0 {
                        self.whims.satisfy_beauty(140);
                    }
                    if self.bark_cooldown == 0 {
                        world.emit_bark(catalog, to, BarkEvent::Rearrange);
                        self.bark_cooldown = 120;
                    }
                }
            }
        }
    }

    /// One tick fishing at the workshop pond (pure catch-and-release leisure).
    fn step_fishing(
        &mut self,
        wid: usize,
        catalog: &Catalog,
        world: &mut World,
        bank: Pos,
        water: Pos,
        ticks_left: u16,
    ) {
        let rod = catalog.fishing_rod_item;
        let w = &mut self.workers[wid];
        let pond_ok = matches!(
            world.cell(water).map(|c| c.surface),
            Some(SurfaceTile::Pond { .. })
        );
        if w.pos != bank || !pond_ok || w.count(rod) == 0 {
            w.stack.pop();
            return;
        }
        if ticks_left == FISH_TICKS / 2 {
            world.push_fx(water, FxKind::CompileFlash, 3);
            if self.bark_cooldown == 0 {
                world.emit_bark(catalog, bank, BarkEvent::Fishing);
                self.bark_cooldown = 160;
            }
        }
        if ticks_left > 1 {
            if let Some(Task::Fish { ticks_left: t, .. }) = w.stack.last_mut() {
                *t -= 1;
            }
            return;
        }
        w.stack.pop();
        // Put the fishing rod neatly back in the alcove when done.
        if wid == 0 && self.workers[0].count(rod) > 0 {
            self.push_store_in_alcove(catalog, world, &[(rod, 1)]);
        }
    }

    /// Walk up to the site of the task on top of the stack, or give it up if there is
    /// no way there.
    fn approach(&mut self, wid: usize, world: &mut World, site: Pos) {
        let w = &mut self.workers[wid];
        if can_walk(w.pos, site, world) {
            w.stack.push(Task::MoveTo(site));
        } else {
            world.reserved.remove(&site);
            w.stack.pop();
        }
    }

    /// One tick on the bench or under a tree.
    fn step_lazing(
        &mut self,
        wid: usize,
        catalog: &Catalog,
        world: &mut World,
        pos: Pos,
        pastime: Pastime,
        ticks_left: u16,
    ) {
        let w = &mut self.workers[wid];
        let seat = world.seat_at(pos).filter(|_| w.pos == pos);
        let bookless = pastime == Pastime::Read && w.count(catalog.book_item) == 0;
        let Some(seat) = seat.filter(|_| !bookless) else {
            // Her seat is gone, or she never got there.
            w.stack.pop();
            return;
        };
        let (event, whole) = match pastime {
            Pastime::Read => (BarkEvent::Reading, READ_TICKS),
            Pastime::SpaceOut => (BarkEvent::SpacingOut, SPACE_OUT_TICKS),
            Pastime::Nap => (BarkEvent::FellAsleep, NAP_TICKS),
        };
        if ticks_left == whole && self.bark_cooldown == 0 {
            world.emit_bark(catalog, pos, event);
            self.bark_cooldown = 160;
        }
        if ticks_left > 1 {
            if let Some(Task::Laze { ticks_left: t, .. }) = w.stack.last_mut() {
                *t -= 1;
            }
            return;
        }
        w.stack.pop();
        let in_shade = matches!(seat, Seat::Tree(_));
        match pastime {
            Pastime::Read => {
                w.stack.push(Task::Bookshelf { put: true });
                w.stack.push(Task::MoveTo(world.workbench_pos(catalog)));
            }
            Pastime::SpaceOut if in_shade && scatter(world.tick, pos).is_multiple_of(3) => {
                w.stack.push(Task::Laze {
                    pos,
                    pastime: Pastime::Nap,
                    ticks_left: NAP_TICKS,
                });
            }
            Pastime::SpaceOut | Pastime::Nap => {}
        }
    }

    /// Consume `1×` provision item from Isako's inventory to activate its non-punishing
    /// focus / Mojo speed buff (100% conserved via `ledger.consumed_provisions`).
    fn consume_provision(&mut self, catalog: &Catalog, world: &mut World, item: ItemId) {
        let Some(prov) = catalog.item(item).provision else {
            return;
        };
        if self.at_bench(catalog, world, item) == 0 {
            return;
        }
        self.take_at_bench(catalog, world, item, 1);
        *world.ledger.consumed_provisions.entry(item).or_insert(0) += 1;
        if prov.mojo_boost {
            world.mojo_buff_ticks = world.mojo_buff_ticks.max(prov.duration_ticks);
        } else {
            world.focus_q8 = 256u16.saturating_add(prov.focus_bonus_q8);
            world.focus_buff_ticks = prov.duration_ticks;
            world.active_provision_name = Some(catalog.item(item).name.clone());
        }
        let pos = self.workers[0].pos;
        world.push_fx(pos, FxKind::CompileFlash, 3);
        if catalog.item(item).slug == "andagi_parcel" {
            world.emit_bark(catalog, pos, BarkEvent::AndagiParcel);
        }
    }

    /// Queue in-place `upgrade_from` machine upgrades (e.g. `gantry_rig` -> `brass_gantry_rig`)
    /// and express belt upgrades once unlocked.
    fn queue_in_place_upgrades(&self, catalog: &Catalog, world: &mut World) -> bool {
        let mut emitted = false;
        for m in &catalog.machines {
            let Some(prev_kind) = m.upgrade_from else {
                continue;
            };
            if !world.unlocked_machines.contains(&m.id) {
                continue;
            }
            let targets: Vec<Pos> = world
                .machines
                .values()
                .filter(|inst| inst.kind == prev_kind && !world.ghosts.contains_key(&inst.pos))
                .map(|inst| inst.pos)
                .collect();
            for pos in targets {
                world
                    .ghosts
                    .insert(pos, GhostOp::UpgradeMachine { kind: m.id });
                world.record_ghost_pos(pos);
                emitted = true;
            }
        }
        let express_unlocked = world
            .completed_milestones
            .iter()
            .any(|&id| catalog.milestone(id).slug == "unlock_express_bus");
        if express_unlocked && !emitted {
            let mut upgraded = 0usize;
            for y in 1..world.height {
                for x in 0..world.width {
                    if upgraded >= 4 {
                        break;
                    }
                    let pos = Pos::new(x, y);
                    if !world.ghosts.contains_key(&pos)
                        && matches!(
                            world.cell(pos).map(|c| c.surface),
                            Some(SurfaceTile::Belt { tier: 1, .. })
                        )
                    {
                        world.ghosts.insert(
                            pos,
                            GhostOp::UpgradeBelt {
                                tier: 3,
                                backing_item: catalog.express_belt_item,
                            },
                        );
                        world.record_ghost_pos(pos);
                        emitted = true;
                        upgraded += 1;
                    }
                }
            }
        }
        emitted
    }

    /// Ensure a `trade_post` ghost exists (WITHOUT duplicating existing ghosts!) and
    /// either directly place it (if Isako already holds `1× trade_post`) or resolve
    /// its BOM. Prevents priority deadlocks when a Generator ghost wants `sail_cloth`.
    fn ensure_trade_post_queued_or_place(
        &mut self,
        catalog: &Catalog,
        world: &mut World,
        visited: &mut BTreeSet<ItemId>,
    ) -> bool {
        let Some(tp_id) = catalog.machine_id("trade_post") else {
            return false;
        };
        if !world.unlocked_machines.contains(&tp_id) {
            return false;
        }
        let find_tp_ghost = |w: &World| {
            w.ghosts.iter().find_map(|(&pos, g)| match g {
                GhostOp::BuildMachine { kind, .. }
                    if *kind == tp_id
                        || matches!(
                            catalog.machine(*kind).behavior,
                            MachineBehavior::DepotPort { .. }
                        ) =>
                {
                    Some((pos, g.clone()))
                }
                _ => None,
            })
        };
        let ghost_entry = if let Some(existing) = find_tp_ghost(world) {
            Some(existing)
        } else {
            let mut nodes = vec![PlannedNode {
                kind: tp_id,
                recipe: None,
                target_ore: None,
                layer: 2,
            }];
            for m in world.machines.values() {
                if m.kind != catalog.starter_kit.workbench_machine {
                    nodes.push(PlannedNode {
                        kind: m.kind,
                        recipe: m.recipe,
                        target_ore: m.target_ore,
                        layer: 0,
                    });
                }
            }
            plan_blueprint(catalog, world, nodes, &[], catalog.belt_t1_item);
            find_tp_ghost(world)
        };
        let Some((tp_pos, tp_ghost)) = ghost_entry else {
            return false;
        };
        let tp_item = catalog.machine(tp_id).item;
        if self.workers[0].count(tp_item) >= 1 {
            world.reserved.insert(tp_pos, 0);
            let ticks = ghost_build_ticks(&tp_ghost);
            let w = &mut self.workers[0];
            w.stack.push(Task::PlaceGhost {
                pos: tp_pos,
                ticks_left: ticks,
            });
            w.stack.push(Task::MoveTo(tp_pos));
            return true;
        }
        self.push_resolve_need(catalog, world, tp_item, 1, Need::InHand, visited)
    }

    /// Build a concise current-action / dependency-chain readout for Isako
    /// (e.g. `"Windmill › Wood Plank › Chop Tree"` or `"Smelter › Mine Chat (Iron Ore)"`).
    pub fn action_chain(&self, catalog: &Catalog, world: &World) -> String {
        let Some(isako) = self.workers.first() else {
            return self.active_goal_label.clone();
        };
        let mut parts: Vec<String> = Vec::new();
        let push_dedup = |parts: &mut Vec<String>, label: String| {
            let trimmed = label.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Some(last) = parts.last_mut()
                && (last.eq_ignore_ascii_case(trimmed)
                    || trimmed
                        .to_ascii_lowercase()
                        .contains(&last.to_ascii_lowercase()))
            {
                *last = trimmed.to_string();
                return;
            }
            parts.push(trimmed.to_string());
        };

        // 2. Concrete non-MoveTo tasks on Isako's LIFO stack (bottom -> top = outer -> leaf).
        let stack_tasks: Vec<&Task> = isako
            .stack
            .iter()
            .filter(|t| !matches!(t, Task::MoveTo(_)))
            .collect();

        // Leisure rest/swim breaks never inherit stale crafting dependency breadcrumbs.
        if matches!(stack_tasks.last(), Some(Task::Laze { .. }))
            || (stack_tasks.len() == 1 && matches!(stack_tasks[0], Task::Rest { .. }))
        {
            return describe_task(stack_tasks[stack_tasks.len() - 1], catalog, world);
        }

        // 1. Dependency breadcrumbs captured while backward-chaining BOM needs.
        for &dep_item in &self.active_dep_chain {
            push_dedup(&mut parts, catalog.item(dep_item).name.clone());
        }

        if stack_tasks.is_empty() {
            if matches!(isako.stack.last(), Some(Task::MoveTo(target)) if world.zones.living.contains(*target))
            {
                push_dedup(&mut parts, "Walk to Alcove".to_string());
            } else if matches!(isako.stack.last(), Some(Task::MoveTo(_))) {
                push_dedup(&mut parts, "Walk".to_string());
            }
        } else {
            for task in stack_tasks {
                let step = describe_task(task, catalog, world);
                push_dedup(&mut parts, step);
            }
        }

        if parts.is_empty() {
            return self.active_goal_label.clone();
        }
        // Prefix high-level goal when only a single leaf step is present and the goal
        // adds useful context (not generic `"Tend Workshop"` or redundant).
        if parts.len() == 1
            && self.active_dep_chain.is_empty()
            && !self.active_goal_label.is_empty()
            && self.active_goal_label != "Tend Workshop"
            && !parts[0]
                .to_ascii_lowercase()
                .contains(&self.active_goal_label.to_ascii_lowercase())
        {
            return format!("{} › {}", self.active_goal_label, parts[0]);
        }
        // Keep the chain crisp (<= 4 segments: root goal + intermediates + active leaf).
        if parts.len() > 4 {
            let root = parts[0].clone();
            let tail = parts[parts.len() - 3..].to_vec();
            parts.clear();
            parts.push(root);
            parts.extend(tail);
        }
        parts.join(" › ")
    }
}

/// Unified marginal scarcity valuation (`base * (target + 4) / (stock + 4)`):
/// drives surplus selling, overgrown seed sales, charcoal kiln gating, and
/// emergency lumber purchases from one single ~25-LOC economic principle!
pub fn marginal_value(catalog: &Catalog, world: &World, workers: &[Worker], item: ItemId) -> u64 {
    let stock = total_available_stock(catalog, world, workers, item);
    let def = catalog.item(item);
    let base: u64 = if item == catalog.credit_item {
        10
    } else {
        u64::from(def.export_value.max(1)).saturating_mul(10)
    };
    let target: u64 = if item == catalog.tree_seed_item {
        if world.tree_count() < 3 { 64 } else { 4 }
    } else if item == catalog.wood_log_item {
        if world.tree_count() == 0 { 40 } else { 24 }
    } else if item == catalog.wood_plank_item || item == catalog.coal_item {
        24
    } else if item == catalog.credit_item {
        16
    } else if def.tier == 0 {
        20
    } else {
        12
    };
    base.saturating_mul(target.saturating_add(4)) / stock.saturating_add(4)
}

/// Total immediately available stock of `item` across workers, crates, outputs, and floor piles.
pub fn total_available_stock(
    _catalog: &Catalog,
    world: &World,
    workers: &[Worker],
    item: ItemId,
) -> u64 {
    let mut total = 0u64;
    for w in workers {
        total += u64::from(w.count(item));
    }
    for m in world.machines.values() {
        total += u64::from(m.outputs.get(&item).copied().unwrap_or(0));
        total += u64::from(m.inputs.get(&item).copied().unwrap_or(0));
    }
    for (_, it, count) in world.floor_piles() {
        if it == item {
            total += u64::from(count);
        }
    }
    total
}

/// True iff selling `item` for `credit_scrip` is strictly beneficial under marginal scarcity
/// (`export_value * mv(credit_scrip) > mv(item)`).
pub fn should_sell_for_scrip(
    catalog: &Catalog,
    world: &World,
    workers: &[Worker],
    item: ItemId,
) -> bool {
    let def = catalog.item(item);
    if !def.tradeable || def.export_value == 0 || item == catalog.credit_item {
        return false;
    }
    let credit_mv = marginal_value(catalog, world, workers, catalog.credit_item);
    let item_mv = marginal_value(catalog, world, workers, item);
    u64::from(def.export_value).saturating_mul(credit_mv) > item_mv
}

/// True iff burning `2 wood_log -> 1 coal` in the charcoal kiln beats keeping the wood.
pub fn should_burn_wood_for_charcoal(catalog: &Catalog, world: &World, workers: &[Worker]) -> bool {
    let coal_mv = marginal_value(catalog, world, workers, catalog.coal_item);
    let wood_mv = marginal_value(catalog, world, workers, catalog.wood_log_item);
    coal_mv > wood_mv.saturating_mul(2)
}

/// True iff buying emergency wood (`12 credit_scrip -> 4 wood_log`) beats waiting for trees.
pub fn should_buy_emergency_wood(catalog: &Catalog, world: &World, workers: &[Worker]) -> bool {
    if world.tree_count() > 0 {
        return false;
    }
    let wood_mv = marginal_value(catalog, world, workers, catalog.wood_log_item);
    let credit_mv = marginal_value(catalog, world, workers, catalog.credit_item);
    wood_mv.saturating_mul(4) > credit_mv.saturating_mul(12)
}

fn find_trade_post(catalog: &Catalog, world: &World) -> Option<(u32, Pos)> {
    world
        .machines
        .values()
        .find(|m| {
            matches!(
                catalog.machine(m.kind).behavior,
                MachineBehavior::DepotPort { .. }
            )
        })
        .map(|m| (m.uid, m.pos))
}

/// Everything Isako could take to the Trade Post: her pockets and the alcove.
fn sellable_stock(catalog: &Catalog, world: &World, workers: &[Worker]) -> BTreeMap<ItemId, u32> {
    let mut stock = workers
        .first()
        .map(|w| w.inventory.clone())
        .unwrap_or_default();
    if let Some((_, alcove)) = world
        .alcove_storage(catalog)
        .and_then(|(uid, _)| world.machines.get(&uid).map(|m| (uid, &m.inputs)))
    {
        for (&id, &qty) in alcove {
            *stock.entry(id).or_insert(0) += qty;
        }
    }
    stock
}

fn pick_surplus_to_sell(
    catalog: &Catalog,
    world: &World,
    workers: &[Worker],
) -> Option<(ItemId, u32)> {
    let mut best: Option<(u64, ItemId, u32)> = None;
    for (id, qty) in sellable_stock(catalog, world, workers) {
        let def = catalog.item(id);
        if !def.tradeable || def.export_value == 0 {
            continue;
        }
        // Only proactively sell overgrown seeds (when grove >= 3) or deep raw surplus.
        let keep = if id == catalog.tree_seed_item {
            if world.tree_count() < 3 { u32::MAX } else { 3 }
        } else {
            16
        };
        if qty <= keep {
            continue;
        }
        if !should_sell_for_scrip(catalog, world, workers, id) {
            continue;
        }
        let mv = marginal_value(catalog, world, workers, id).max(1);
        let ratio = u64::from(def.export_value).saturating_mul(1000) / mv;
        let sell_qty = (qty - keep).min(12);
        if best.is_none_or(|(br, _, _)| ratio > br) {
            best = Some((ratio, id, sell_qty));
        }
    }
    best.map(|(_, id, q)| (id, q))
}

fn pick_item_to_sell_for_credits(
    catalog: &Catalog,
    world: &World,
    workers: &[Worker],
    wanted: &BTreeMap<ItemId, u32>,
    need_credits: u32,
) -> Option<(ItemId, u32)> {
    // Things the job itself needs are only sold for want of anything else.
    let mut best: Option<((bool, u64), ItemId, u32)> = None;
    for (id, qty) in sellable_stock(catalog, world, workers) {
        let def = catalog.item(id);
        if !def.tradeable || def.export_value == 0 || qty == 0 {
            continue;
        }
        if id == catalog.tree_seed_item && world.tree_count() < 3 {
            continue;
        }
        if id == catalog.leather_item || id == catalog.sail_cloth_item {
            continue;
        }
        let keep = 2u32;
        if qty <= keep {
            continue;
        }
        let mv = marginal_value(catalog, world, workers, id).max(1);
        let ratio = (
            !wanted.contains_key(&id),
            u64::from(def.export_value).saturating_mul(1000) / mv,
        );
        let needed_units = need_credits.div_ceil(u32::from(def.export_value));
        let sell_qty = (qty - keep).min(needed_units.max(1)).min(16);
        if best.is_none_or(|(br, _, _)| ratio > br) {
            best = Some((ratio, id, sell_qty));
        }
    }
    best.map(|(_, id, q)| (id, q))
}

fn best_affordable_provision_recipe(
    catalog: &Catalog,
    world: &World,
    credits: u32,
) -> Option<RecipeId> {
    catalog
        .recipes
        .iter()
        .filter(|r| r.craft_tag == catalog.depot_order_tag)
        .filter_map(|r| {
            let &(out_id, _) = r.outputs.first()?;
            let prov = catalog.item(out_id).provision?;
            if let Some(req_prop) = prov.req_prop
                && !world.living_props.values().any(|&p| p == req_prop)
            {
                return None;
            }
            let cost = r
                .inputs
                .iter()
                .find(|&&(id, _)| id == catalog.credit_item)
                .map(|&(_, q)| q)?;
            (cost <= credits).then_some((prov.focus_bonus_q8, r.id))
        })
        .max_by_key(|&(bonus, _)| bonus)
        .map(|(_, id)| id)
}

/// Visible per-tile construction duration in 4 Hz ticks:
/// `3` ticks (`0.75s`) per shaft/belt/tunnel/splitter/teardown tile,
/// `5` ticks (`1.25s`) per machine.
const fn ghost_build_ticks(ghost: &GhostOp) -> u8 {
    match ghost {
        GhostOp::BuildMachine { .. } | GhostOp::UpgradeMachine { .. } => 5,
        GhostOp::BuildBelt { .. }
        | GhostOp::UpgradeBelt { .. }
        | GhostOp::BuildShaft { .. }
        | GhostOp::BuildTunnel { .. }
        | GhostOp::BuildSplitter { .. }
        | GhostOp::BuildBridge { .. }
        | GhostOp::BuildBench { .. }
        | GhostOp::DeconstructSurface => 3,
    }
}

/// Small operational reserve kept free in Mall crates so multi-night `ProjectEscrow`
/// never starves belt repairs, fuel, or bottleneck expansions.
pub fn operational_reserve(catalog: &Catalog, item: ItemId) -> u32 {
    let def = catalog.item(item);
    if def.fuel_ticks > 0 {
        return 16;
    }
    match def.placeable {
        Some(PlaceableKind::Belt(_) | PlaceableKind::Shaft) => 16,
        _ if def.tier <= 1 => 8,
        _ => 4,
    }
}

/// A trip for a Mojo: `(from, to, item, qty, as_fuel)`, where a source without a
/// machine is a pile on the floor.
type Haul = ((Option<u32>, Pos), (u32, Pos), ItemId, u32, bool);

/// Queue carrying `qty` of `item` from one place to another.
fn push_haul(
    worker: &mut Worker,
    (source, source_pos): (Option<u32>, Pos),
    (dest, dest_pos): (u32, Pos),
    item: ItemId,
    qty: u32,
    as_fuel: bool,
) {
    worker.stack.extend([
        Task::Transfer {
            machine_uid: Some(dest),
            item,
            delta: qty as i32,
            as_fuel,
        },
        Task::MoveTo(dest_pos),
        Task::Transfer {
            machine_uid: source,
            item,
            delta: -(qty as i32),
            as_fuel: false,
        },
        Task::MoveTo(source_pos),
    ]);
}

/// Whether `m` is a furnace that has gone out.
fn is_cold(catalog: &Catalog, m: &crate::factory::world::MachineInstance) -> bool {
    catalog.machine(m.kind).fuel_tag && m.fuel_qty == 0 && m.fuel_ticks_left == 0
}

/// Where Isako steps into the chat from.
fn mining_pos(world: &World) -> Pos {
    Pos::new(
        1.min(world.width.saturating_sub(1)),
        (world.height / 6).max(1),
    )
}

/// True iff a machine's own output buffer is backed up (`blocked_ticks > 0` or
/// `>= 4` queued outputs) OR its outgoing belt chain is backed up (`>= 2` stalled
/// items starting right at its `Out` port). Used across all gofer/Mojo/resolver
/// paths so workers never waste trips feeding an already-backed-up upstream unit.
fn machine_is_backed_up(catalog: &Catalog, world: &World, uid: u32) -> bool {
    let Some(m) = world.machines.get(&uid) else {
        return false;
    };
    if m.blocked_ticks > 0 {
        return true;
    }
    // Check the active recipe's own output buffer (not passive byproducts like
    // Sawmill `tree_seed`s or leftover outputs from a prior recipe!).
    if let Some(rid) = m.recipe {
        let r = catalog.recipe(rid);
        if r.outputs.iter().any(|&(oid, oq)| {
            m.outputs.get(&oid).copied().unwrap_or(0) >= oq.saturating_mul(3).max(6)
        }) {
            return true;
        }
    } else {
        let out_total: u32 = m.outputs.values().copied().sum();
        if out_total >= 6 {
            return true;
        }
    }
    // Trace outgoing belt chains from every `Out` port: if the very first belt
    // tile holds an item AND >= 2 tiles along the chain hold items, the downstream
    // line is backed up ahead of the consumer.
    for (_port_cell, adj_opt, _dir, io) in
        m.world_ports(catalog, world.scale, world.width, world.height)
    {
        if io != PortIo::Out {
            continue;
        }
        let Some(start) = adj_opt else { continue };
        let first_occupied = matches!(
            world.cell(start).map(|c| c.surface),
            Some(
                SurfaceTile::Belt { item: Some(_), .. }
                    | SurfaceTile::Splitter { item: Some(_), .. }
                    | SurfaceTile::Tunnel { item: Some(_), .. }
            )
        );
        if !first_occupied {
            continue;
        }
        let mut cur = start;
        let mut occupied = 0u16;
        for _ in 0..32 {
            let Some(c) = world.cell(cur) else { break };
            let next_step = match c.surface {
                SurfaceTile::Belt { dir, item, .. }
                | SurfaceTile::Splitter { dir, item, .. }
                | SurfaceTile::Tunnel { dir, item, .. } => {
                    if item.is_some() {
                        occupied += 1;
                    }
                    cur.step(dir, world.width, world.height)
                }
                _ => break,
            };
            if occupied >= 2 {
                return true;
            }
            let Some(np) = next_step else { break };
            cur = np;
        }
    }
    false
}

/// Find any belt/splitter/tunnel carrying `item` to scoop directly (Factorio `F`
/// pickup), preferring backed-up / stalled belts first and breaking ties by nearest
/// Manhattan distance to `near`.
fn find_belt_item_to_scoop(world: &World, item: ItemId, near: Pos) -> Option<Pos> {
    let cut_off = world.cut_off();
    let mut best: Option<(bool, u16, Pos)> = None;
    for y in 0..world.height {
        for x in 0..world.width {
            let pos = Pos::new(x, y);
            if cut_off.contains(pos) {
                continue;
            }
            let Some(c) = world.cell(pos) else { continue };
            let dir_and_timer = match c.surface {
                SurfaceTile::Belt {
                    dir,
                    item: Some((it, t)),
                    ..
                }
                | SurfaceTile::Splitter {
                    dir,
                    item: Some((it, t)),
                    ..
                }
                | SurfaceTile::Tunnel {
                    dir,
                    item: Some((it, t)),
                    ..
                } if it == item => Some((dir, t)),
                _ => None,
            };
            let Some((dir, timer)) = dir_and_timer else {
                continue;
            };
            let stalled = timer == 0
                && pos
                    .step(dir, world.width, world.height)
                    .and_then(|np| world.cell(np))
                    .is_none_or(|nc| {
                        matches!(
                            nc.surface,
                            SurfaceTile::Empty
                                | SurfaceTile::Belt {
                                    item: Some((_, 0)),
                                    ..
                                }
                                | SurfaceTile::Splitter {
                                    item: Some((_, 0)),
                                    ..
                                }
                                | SurfaceTile::Tunnel {
                                    item: Some((_, 0)),
                                    ..
                                }
                        )
                    });
            let target = if stalled {
                pos
            } else {
                // Lead moving belt items downstream so Isako walks to an intercept tile
                // ahead of the item instead of chasing it from behind!
                let lead = (pos.manhattan(near) / 2).clamp(1, 6);
                let mut cur = pos;
                let mut cur_dir = dir;
                for _ in 0..lead {
                    let Some(np) = cur.step(cur_dir, world.width, world.height) else {
                        break;
                    };
                    if cut_off.contains(np) {
                        break;
                    }
                    let Some(nc) = world.cell(np) else { break };
                    match nc.surface {
                        SurfaceTile::Belt {
                            dir: nd, item: ni, ..
                        }
                        | SurfaceTile::Splitter {
                            dir: nd, item: ni, ..
                        }
                        | SurfaceTile::Tunnel {
                            dir: nd, item: ni, ..
                        } => {
                            cur = np;
                            cur_dir = nd;
                            if ni.is_some() {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                cur
            };
            let key = (!stalled, target.manhattan(near), target);
            if best.is_none_or(|b| key < b) {
                best = Some(key);
            }
        }
    }
    best.map(|(_, _, p)| p)
}

/// Scoop 1 unit of `item` from a belt/splitter/tunnel at `pos` or within 2 tiles
/// (handles items that slid along a live belt while walking to intercept).
fn scoop_belt_item_near(world: &mut World, pos: Pos, item: ItemId) -> bool {
    let mut best: Option<(u16, Pos)> = None;
    let y0 = pos.y.saturating_sub(2);
    let y1 = (pos.y + 2).min(world.height.saturating_sub(1));
    let x0 = pos.x.saturating_sub(2);
    let x1 = (pos.x + 2).min(world.width.saturating_sub(1));
    for y in y0..=y1 {
        for x in x0..=x1 {
            let cand = Pos::new(x, y);
            let d = pos.manhattan(cand);
            if d > 2 {
                continue;
            }
            let has_item = world.cell(cand).is_some_and(|c| match c.surface {
                SurfaceTile::Belt {
                    item: Some((it, _)),
                    ..
                }
                | SurfaceTile::Splitter {
                    item: Some((it, _)),
                    ..
                }
                | SurfaceTile::Tunnel {
                    item: Some((it, _)),
                    ..
                } => it == item,
                _ => false,
            });
            if has_item && best.is_none_or(|(bd, bp)| (d, cand) < (bd, bp)) {
                best = Some((d, cand));
            }
        }
    }
    if let Some((_, cand)) = best
        && let Some(c) = world.cell_mut(cand)
    {
        match &mut c.surface {
            SurfaceTile::Belt { item: slot, .. }
            | SurfaceTile::Splitter { item: slot, .. }
            | SurfaceTile::Tunnel { item: slot, .. } => {
                *slot = None;
                return true;
            }
            _ => {}
        }
    }
    false
}

struct ProcessorNeed {
    uid: u32,
    pos: Pos,
    recipe: RecipeId,
    needs_fuel: bool,
    cold: bool,
    fuel_item: ItemId,
    missing_input: Option<(ItemId, u32)>,
}

/// True for one-off buildable machines, Living Space props, bridges/benches, hand
/// tools, and provisions (items that should be crafted on demand in exact quantities
/// rather than speculatively mass-produced or chosen as a processor's default recipe).
fn is_one_off_item(catalog: &Catalog, item: ItemId) -> bool {
    let def = catalog.item(item);
    matches!(
        def.placeable,
        Some(
            PlaceableKind::Machine(_)
                | PlaceableKind::LivingProp(_)
                | PlaceableKind::Bridge
                | PlaceableKind::Bench
        )
    ) || def.provision.is_some()
        || catalog.tools.iter().any(|t| t.item == item)
}

fn find_processor_for_item(
    catalog: &Catalog,
    world: &World,
    item: ItemId,
    want_qty: u32,
    need: Need,
    here: Pos,
) -> Option<ProcessorNeed> {
    let producible = world.producible_items(catalog);
    let is_raw_ore = catalog.ores.iter().any(|o| o.item == item);
    let best_hand_ticks = if is_raw_ore {
        None
    } else {
        catalog
            .recipes_producing(item)
            .filter(|alt| {
                alt.craft_tag != catalog.trade_tag && alt.craft_tag != catalog.depot_order_tag
            })
            .filter_map(|alt| alt.hand_ticks)
            .min()
    };
    let has_hand_alt = best_hand_ticks.is_some();
    let one_off = is_one_off_item(catalog, item);
    // Keep final crafts of hand-craftable machines/props/benches/tools handmade at the
    // workbench (only T3/T4 factory-only one-offs with `hand_ticks: None` use the Assembler).
    if one_off && has_hand_alt {
        return None;
    }
    let wb_pos = world.workbench_pos(catalog);

    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    struct ProcessorRank {
        machine_ticks: u16,
        priority: u8,
        has_out_belt: bool,
        has_in_belt: bool,
        has_inputs: bool,
        recipe_tier: u8,
        rev_starved: std::cmp::Reverse<u32>,
        uid: u32,
    }

    // Rank every compatible, powered, non-backed-up `(recipe, machine)` pair:
    // - Fastest dedicated processor first (`machine_ticks`: e.g. Sawmill 4t beats slow
    //   Assembler fallback 10t; Heated Mixer 6t beats slow Assembler fallback 16t)
    // - Priority 0: already configured to `r.id` (zero retarget cost)
    // - Priority 1: unassigned (`m.recipe.is_none()`)
    // - Priority 2: idle multi-recipe processor that can safely retarget to `r.id`
    //   (preferring unbelted machines, empty inputs, lower recipe tier, and longest idle).
    let mut best: Option<(
        ProcessorRank,
        &crate::factory::catalog::RecipeDef,
        &crate::factory::world::MachineInstance,
    )> = None;

    for r in catalog.recipes_producing(item) {
        if !r.inputs.iter().all(|(id, _)| producible.contains(id)) {
            continue;
        }
        for m in world.machines.values() {
            if m.disabled {
                continue;
            }
            if !matches!(
                catalog.machine(m.kind).behavior,
                MachineBehavior::Processor { craft_tag, .. } if craft_tag == r.craft_tag
            ) {
                continue;
            }
            if machine_is_backed_up(catalog, world, m.uid) {
                continue;
            }
            let def = catalog.machine(m.kind);
            if def.power_draw_su > 0 {
                let net = world
                    .networks
                    .get(usize::from(m.network_id))
                    .copied()
                    .unwrap_or_default();
                if net.overstressed || net.rpm_tier == 0 || net.supply_su < def.power_draw_su {
                    continue;
                }
            }

            let priority = if m.recipe == Some(r.id) {
                0u8
            } else if m.recipe.is_none() {
                1u8
            } else {
                // Only retarget an idle processor (never interrupt an active craft
                // or yank a recipe out from under a freshly-loaded ready input batch).
                if m.active_craft.is_some() {
                    continue;
                }
                let ready_for_current = m.recipe.is_some_and(|cur_rid| {
                    let cur = catalog.recipe(cur_rid);
                    cur.inputs
                        .iter()
                        .all(|&(iid, iq)| m.inputs.get(&iid).copied().unwrap_or(0) >= iq)
                });
                if ready_for_current {
                    continue;
                }
                // Don't hijack a smelter/crusher into charcoal-burning or stone-sifting
                // when the user just asked for raw mineable ore/coal.
                if r.slug == "smelt_charcoal" || (is_raw_ore && r.slug.starts_with("sift_")) {
                    continue;
                }
                2u8
            };

            let ports = m.world_ports(catalog, world.scale, world.width, world.height);
            let has_out_belt = ports.iter().any(|&(cell, _, dir, io)| {
                io == PortIo::Out && world.port_is_belted(cell, dir, io)
            });
            let has_in_belt = ports
                .iter()
                .any(|&(cell, _, dir, io)| io == PortIo::In && world.port_is_belted(cell, dir, io));

            // Avoid retargeting a machine whose outgoing belt feeds another line if
            // a hand-craftable alternative exists (machine-only items like copper_ingot
            // can still retarget when no unbelted processor is available).
            if priority == 2 && has_out_belt && has_hand_alt {
                continue;
            }

            // When gathering a hand-craftable ingredient for a workbench or nearby-hand
            // job (e.g. `Furnish` or `Flooring` while already inside her alcove), don't
            // hike across the map to a slow fallback machine if crafting at the bench
            // right beside her is faster overall. (`Need::Produce` project batches always
            // prefer processors so she can load a batch and laze at the river!)
            if need != Need::Produce
                && let Some(ht) = best_hand_ticks
            {
                let out_q = r
                    .outputs
                    .iter()
                    .find(|&&(oid, _)| oid == item)
                    .map_or(1, |&(_, q)| q.max(1));
                let est_crafts = want_qty.div_ceil(out_q).clamp(1, 4);
                let return_to_wb = if need == Need::AtBench {
                    u32::from(m.pos.manhattan(wb_pos))
                } else {
                    0
                };
                let proc_ticks = u32::from(here.manhattan(m.pos))
                    + return_to_wb
                    + u32::from(r.machine_ticks).saturating_mul(est_crafts);
                let hand_ticks_total =
                    u32::from(here.manhattan(wb_pos)) + u32::from(ht).saturating_mul(est_crafts);
                if proc_ticks > hand_ticks_total {
                    continue;
                }
            }

            let key = ProcessorRank {
                machine_ticks: r.machine_ticks,
                priority,
                has_out_belt,
                has_in_belt,
                has_inputs: m.inputs.values().any(|&q| q > 0),
                recipe_tier: r.tier,
                rev_starved: std::cmp::Reverse(m.starved_ticks),
                uid: m.uid,
            };
            if best.as_ref().is_none_or(|(bk, _, _)| key < *bk) {
                best = Some((key, r, m));
            }
        }
    }

    let (_, r, m) = best?;
    let def = catalog.machine(m.kind);
    let needs_fuel = def.fuel_tag && m.fuel_qty < 2 && m.fuel_ticks_left < 8;
    let out_per_craft = r
        .outputs
        .iter()
        .find(|&&(oid, _)| oid == item)
        .map_or(1, |&(_, q)| q.max(1));
    let min_crafts = if need == Need::Produce { 2 } else { 1 };
    let crafts = if one_off {
        1
    } else {
        want_qty.div_ceil(out_per_craft).clamp(min_crafts, 4)
    };
    let missing_input = r.inputs.iter().find_map(|&(in_id, iq)| {
        let cur = m.inputs.get(&in_id).copied().unwrap_or(0);
        let input_cap = iq.saturating_mul(4).max(8);
        let target_in = if one_off {
            iq
        } else {
            iq.saturating_mul(crafts).min(input_cap).min(POCKET_ITEMS)
        };
        if cur < iq {
            let want = target_in.saturating_sub(cur).max(iq).min(POCKET_ITEMS);
            Some((in_id, want))
        } else {
            None
        }
    });
    Some(ProcessorNeed {
        uid: m.uid,
        pos: m.pos,
        recipe: r.id,
        needs_fuel,
        cold: is_cold(catalog, m),
        fuel_item: catalog.coal_item,
        missing_input,
    })
}

/// If a compatible powered, non-cold, non-backed-up processor exists for `item` and
/// is currently busy running another recipe, return its position so Isako waits or
/// takes a break instead of trekking across the map to hand-craft!
fn busy_processor_for_item(catalog: &Catalog, world: &World, item: ItemId) -> Option<Pos> {
    let producible = world.producible_items(catalog);
    for r in catalog.recipes_producing(item) {
        if !r.inputs.iter().all(|(id, _)| producible.contains(id)) {
            continue;
        }
        for m in world.machines.values() {
            if m.disabled || machine_is_backed_up(catalog, world, m.uid) || is_cold(catalog, m) {
                continue;
            }
            if !matches!(
                catalog.machine(m.kind).behavior,
                MachineBehavior::Processor { craft_tag, .. } if craft_tag == r.craft_tag
            ) {
                continue;
            }
            let def = catalog.machine(m.kind);
            if def.power_draw_su > 0 {
                let net = world
                    .networks
                    .get(usize::from(m.network_id))
                    .copied()
                    .unwrap_or_default();
                if net.overstressed || net.rpm_tier == 0 || net.supply_su < def.power_draw_su {
                    continue;
                }
            }
            let ready_for_current = m.recipe.is_some_and(|cur_rid| {
                let cur = catalog.recipe(cur_rid);
                cur.inputs
                    .iter()
                    .all(|&(iid, iq)| m.inputs.get(&iid).copied().unwrap_or(0) >= iq)
            });
            if m.active_craft.is_some() || ready_for_current {
                return Some(m.pos);
            }
        }
    }
    None
}

/// The next piece of furniture (or slot upgrade) for Isako to craft & install:
/// starts with the cheap Night-1 basics (first 3 non-shelf basics + plank shelf),
/// then builds any remaining base slot or slot upgrade whose recipe inputs are
/// already in stock (never hijacking factory production just for decor).
fn next_living_prop(catalog: &Catalog, world: &World, workers: &[Worker]) -> Option<PropId> {
    let props = || {
        catalog
            .living_props
            .iter()
            .filter(|p| p.room_tier_req <= world.room_tier)
    };
    let has_assembler = catalog
        .machine_id("deployer_assembler")
        .is_some_and(|m| world.machine_count(m) > 0);
    let can_craft = |item: ItemId| {
        catalog
            .recipes_producing(item)
            .next()
            .is_some_and(|r| r.hand_ticks.is_some() || has_assembler)
    };
    let all_inputs_in_stock = |item: ItemId| {
        catalog.recipes_producing(item).next().is_some_and(|r| {
            (r.hand_ticks.is_some() || has_assembler)
                && r.inputs.iter().all(|&(part, qty)| {
                    total_available_stock(catalog, world, workers, part) >= u64::from(qty)
                })
        })
    };
    let t2_inputs_in_stock = |item: ItemId| {
        catalog.recipes_producing(item).next().is_some_and(|r| {
            (r.hand_ticks.is_some() || has_assembler)
                && r.inputs.iter().all(|&(part, qty)| {
                    catalog.item(part).tier < 2
                        || total_available_stock(catalog, world, workers, part) >= u64::from(qty)
                })
        })
    };

    // 1. First three cheap Tier-1 basics, then the plank bookshelf (she'll actively
    // gather basic wood/stone/alloy for these once she has a Press).
    let basics = world
        .living_props
        .values()
        .filter(|&&p| catalog.prop(p).books == 0)
        .count();
    if basics < 3
        && let Some(basic) = props().find(|p| {
            p.tier == 1
                && p.books == 0
                && p.upgrade_from.is_none()
                && !world.living_props.contains_key(&p.slot)
                && can_craft(p.item)
        })
    {
        return Some(basic.id);
    }
    if let Some(shelf) = props().find(|p| {
        p.books > 0
            && p.upgrade_from.is_none()
            && !world.living_props.contains_key(&p.slot)
            && can_craft(p.item)
    }) {
        return Some(shelf.id);
    }

    // 2. Any upgrade or additional slot prop whose inputs are ALREADY in stock
    // (preferring bookshelf upgrades first when her brass is ready, then higher tier
    // upgrades she can afford right now, then remaining Tier-1 base props).
    if let Some(shelf_up) = props().find(|p| {
        p.books > 0
            && world.living_props.get(&p.slot).copied() == p.upgrade_from
            && t2_inputs_in_stock(p.item)
    }) {
        return Some(shelf_up.id);
    }

    props()
        .filter(|p| {
            let slot_matches = match p.upgrade_from {
                None => !world.living_props.contains_key(&p.slot),
                Some(prev) => world.living_props.get(&p.slot).copied() == Some(prev),
            };
            slot_matches && all_inputs_in_stock(p.item)
        })
        .min_by_key(|p| (p.tier, p.id))
        .map(|p| p.id)
}

/// Return an interior coordinate strictly inside `world.zones.living` (avoiding the
/// outer border wall whenever the Living Space is at least `3×3`).
fn living_interior_pos(world: &World, offset_x: u16, offset_y: u16) -> Pos {
    let l = world.zones.living;
    if l.w == 0 || l.h == 0 {
        return world.zones.threshold;
    }
    let max_x = l.right().saturating_sub(1);
    let min_x = l.x.saturating_add(1).min(max_x);
    let inner_max_x = l.right().saturating_sub(2).max(min_x).min(max_x);
    let max_y = l.bottom().saturating_sub(1);
    let min_y = l.y.saturating_add(1).min(max_y);
    let inner_max_y = l.bottom().saturating_sub(2).max(min_y).min(max_y);
    Pos::new(
        l.x.saturating_add(offset_x).clamp(min_x, inner_max_x),
        l.y.saturating_add(offset_y).clamp(min_y, inner_max_y),
    )
}

/// Derive a live human-readable Director goal label directly from the remaining
/// active ghosts in `world.ghosts` + `world.kinetic_ghosts`, making stale
/// emergency or completed labels structurally unrepresentable.
fn derive_active_ghost_label(catalog: &Catalog, world: &World) -> String {
    if let Some((_, GhostOp::BuildMachine { kind, .. })) = world
        .ghosts
        .iter()
        .filter(|(_, g)| matches!(g, GhostOp::BuildMachine { .. }))
        .min_by_key(|(pos, g)| (g.build_priority(catalog), **pos))
    {
        return format!("Build {}", catalog.item(catalog.machine(*kind).item).name);
    }
    if let Some((_, GhostOp::UpgradeMachine { kind })) = world
        .ghosts
        .iter()
        .filter(|(_, g)| matches!(g, GhostOp::UpgradeMachine { .. }))
        .min_by_key(|(pos, _)| **pos)
    {
        return format!("Upgrade {}", catalog.item(catalog.machine(*kind).item).name);
    }
    if world.ghosts.is_empty() && !world.kinetic_ghosts.is_empty() {
        return "Reconnect Kinetic Shafts".to_string();
    }
    if world
        .ghosts
        .values()
        .any(|g| matches!(g, GhostOp::BuildBridge { .. }))
    {
        return "Build Wooden Bridge".to_string();
    }
    if world
        .ghosts
        .values()
        .any(|g| matches!(g, GhostOp::BuildBench { .. }))
    {
        return "Build Bench".to_string();
    }
    if world.ghosts.values().any(|g| {
        matches!(
            g,
            GhostOp::BuildBelt { .. }
                | GhostOp::BuildTunnel { .. }
                | GhostOp::BuildSplitter { .. }
                | GhostOp::UpgradeBelt { .. }
        )
    }) {
        return "Route Conveyor Belts".to_string();
    }
    if !world.kinetic_ghosts.is_empty() {
        return "Reconnect Kinetic Shafts".to_string();
    }
    "Build Workshop Line".to_string()
}

/// Concise human-readable description of a single reactive [`Task`] for the
/// bottom `Action:` dependency-chain HUD line.
fn describe_task(task: &Task, catalog: &Catalog, world: &World) -> String {
    match task {
        Task::MoveTo(_) => "Walk".to_string(),
        Task::MineChat { target_ore, .. } => match target_ore {
            Some(id) => format!("Mine Chat ({})", catalog.item(*id).name),
            None => "Mine Chat".to_string(),
        },
        Task::HandCraft { recipe } => {
            let r = catalog.recipe(*recipe);
            if let Some(&(oid, _)) = r.outputs.first() {
                format!("Craft {}", catalog.item(oid).name)
            } else {
                format!("Craft {}", r.slug)
            }
        }
        Task::PlaceGhost { pos, .. } => {
            let ghost = world
                .kinetic_ghosts
                .get(pos)
                .or_else(|| world.ghosts.get(pos));
            match ghost {
                Some(GhostOp::BuildMachine { kind, .. }) => {
                    format!("Build {}", catalog.item(catalog.machine(*kind).item).name)
                }
                Some(GhostOp::UpgradeMachine { kind }) => {
                    format!("Upgrade {}", catalog.item(catalog.machine(*kind).item).name)
                }
                Some(GhostOp::BuildShaft { .. }) => "Build Shaft".to_string(),
                Some(GhostOp::BuildBelt { tier, .. } | GhostOp::UpgradeBelt { tier, .. }) => {
                    if *tier >= 3 {
                        "Build Express Belt".to_string()
                    } else {
                        "Build Belt".to_string()
                    }
                }
                Some(GhostOp::BuildTunnel { .. }) => "Build Tunnel".to_string(),
                Some(GhostOp::BuildSplitter { .. }) => "Build Splitter".to_string(),
                Some(GhostOp::BuildBridge { .. }) => "Build Wooden Bridge".to_string(),
                Some(GhostOp::BuildBench { .. }) => "Build Bench".to_string(),
                _ => "Build".to_string(),
            }
        }
        Task::RemoveEntity { pos, .. } => {
            if matches!(
                world.cell(*pos).map(|c| c.surface),
                Some(SurfaceTile::Rock { boulder: true })
            ) {
                "Mine Boulder".to_string()
            } else if matches!(
                world.cell(*pos).map(|c| c.surface),
                Some(SurfaceTile::Rock { boulder: false })
            ) {
                "Mine Rock".to_string()
            } else {
                "Dismantle".to_string()
            }
        }
        Task::Transfer {
            machine_uid,
            item,
            delta,
            as_fuel,
        } => {
            let item_name = &catalog.item(*item).name;
            if machine_uid.is_some() && *machine_uid == world.alcove_storage(catalog).map(|a| a.0) {
                return if *delta > 0 {
                    format!("Store {item_name} in Alcove")
                } else {
                    format!("Fetch {item_name} from Alcove")
                };
            }
            if *delta > 0 {
                if let Some(uid) = machine_uid
                    && let Some(m) = world.machines.get(uid)
                {
                    let mname = &catalog.item(catalog.machine(m.kind).item).name;
                    if *as_fuel {
                        return format!("Fuel {mname}");
                    }
                    return format!("Feed {mname} ({item_name})");
                }
                if *item == catalog.coal_item && world.coal_heap.is_some() {
                    return "Pile Up Coal".to_string();
                }
                format!("Stash {item_name}")
            } else if let Some(uid) = machine_uid
                && let Some(m) = world.machines.get(uid)
            {
                let mname = &catalog.item(catalog.machine(m.kind).item).name;
                format!("Take {item_name} ({mname})")
            } else {
                format!("Scoop {item_name}")
            }
        }
        Task::SetRecipe { recipe, .. } => {
            let r = catalog.recipe(*recipe);
            if let Some(&(oid, _)) = r.outputs.first() {
                format!("Set Recipe ({})", catalog.item(oid).name)
            } else {
                "Set Recipe".to_string()
            }
        }
        Task::TendTree { plant: true, .. } => "Plant Tree".to_string(),
        Task::TendTree { plant: false, .. } => "Chop Tree".to_string(),
        Task::TendFlower { plant: Some(_), .. } => "Plant Flowers".to_string(),
        Task::TendFlower { plant: None, .. } => "Weed Flowerbed".to_string(),
        Task::Trade {
            sell_item,
            buy_recipe,
            ..
        } => {
            if let Some(rid) = buy_recipe {
                let r = catalog.recipe(*rid);
                if let Some(&(oid, _)) = r.outputs.first() {
                    return format!("Buy {}", catalog.item(oid).name);
                }
            }
            if let Some((sid, _)) = sell_item {
                return format!("Sell {}", catalog.item(*sid).name);
            }
            "Trade".to_string()
        }
        Task::Laze { pos, pastime, .. } => {
            let what = match pastime {
                Pastime::Read => "Read",
                Pastime::SpaceOut => "Space Out",
                Pastime::Nap => "Doze",
            };
            let place = match world.seat_at(*pos) {
                Some(Seat::Bench) => "on the Bench",
                _ => "under a Tree",
            };
            format!("{what} {place}")
        }
        Task::Bookshelf { put: true } => "Shelve Book".to_string(),
        Task::Bookshelf { put: false } => "Pick a Book".to_string(),
        Task::Fish { .. } => "Fish at Pond".to_string(),
        Task::LayFloor { .. } => "Lay Wood Floor".to_string(),
        Task::MoveProp { slot, .. } => format!("Move {slot:?}"),
        Task::Rest { pos, .. } => {
            if matches!(
                world.cell(*pos).map(|c| c.surface),
                Some(SurfaceTile::Water)
            ) {
                "Swim in River".to_string()
            } else if world.zones.living.contains(*pos) {
                "Rest in Alcove".to_string()
            } else {
                "Wait".to_string()
            }
        }
    }
}

/// Whether there is a way on foot from `from` to `to`, which may be a water tile.
pub fn can_walk(from: Pos, to: Pos, world: &World) -> bool {
    from == to || step_avoiding_obstacles(from, to, world).is_some()
}

/// A number that looks random, for choices that don't matter.
fn scatter(tick: u64, pos: Pos) -> u64 {
    let seed = tick ^ (u64::from(pos.x) << 40) ^ (u64::from(pos.y) << 52);
    seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40
}

/// Where someone swimming at `here` drifts to next. Only along the bank she can walk
/// home from: there is no walking through the water in between.
fn drift(here: Pos, world: &World) -> Option<Pos> {
    let is_water = |p: Pos| matches!(world.cell(p).map(|c| c.surface), Some(SurfaceTile::Water));
    if !is_water(here) {
        return None;
    }
    let (w, h) = world.active_bounds();
    let options: Vec<Pos> = (-1..=1)
        .flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)))
        .filter(|&d| d != (0, 0))
        .filter_map(|(dx, dy)| {
            let x = here.x.checked_add_signed(dx)?;
            let y = here.y.checked_add_signed(dy)?;
            // Not over a corner of the bank.
            let wet = is_water(Pos::new(x, here.y)) || is_water(Pos::new(here.x, y));
            (wet && x < w && y < h).then_some(Pos::new(x, y))
        })
        .filter(|&p| {
            is_water(p)
                && world.zones.hud.is_none_or(|hud| !hud.contains(p))
                && can_walk(world.zones.threshold, p, world)
        })
        .collect();
    let pick = scatter(world.tick, here) as usize;
    (!options.is_empty()).then(|| options[pick % options.len()])
}

/// Advance one tile from `cur` toward `target` on foot: around `zones.hud`,
/// unbridged `SurfaceTile::Water` (unless `target` itself is a `Water` tile, for a
/// swim) and the Living Space walls, which open only at [`ZoneRects::hatch`].
///
/// Every step lies on a shortest path, so repeated calls never oscillate: either
/// the whole straight walk is clear (and nothing can be shorter), or a BFS from
/// the goal picks a strictly closer tile. Returns `None` on arrival, or when the
/// goal can't be reached.
///
/// [`ZoneRects::hatch`]: crate::factory::world::ZoneRects::hatch
fn step_avoiding_obstacles(cur: Pos, target: Pos, world: &World) -> Option<Pos> {
    let max_x = world.width.saturating_sub(1);
    let max_y = world.height.saturating_sub(1);
    let cur = Pos::new(cur.x.min(max_x), cur.y.min(max_y));
    let clamped = Pos::new(target.x.min(max_x), target.y.min(max_y));
    let bl = world.zones.hud;
    let goal = match bl {
        Some(r) if r.contains(clamped) => project_outside_rect(clamped, r, max_x, max_y),
        _ => clamped,
    };
    if cur == goal {
        return None;
    }

    // Escape `bl` immediately if a viewport resize landed on top of the worker.
    if let Some(r) = bl
        && r.contains(cur)
    {
        let exit = project_outside_rect(cur, r, max_x, max_y);
        if cur == exit {
            return None;
        }
        return Some(step_toward(cur, exit, max_x, max_y));
    }

    // On a canvas so small that the hatch would open onto nothing, there are no walls.
    let walled = world
        .zones
        .hatch()
        .is_some_and(|hatch| hatch.x <= max_x && hatch.y < max_y);
    let is_wall = |p: Pos| walled && world.zones.is_living_wall(p);
    // The river runs on below its last row, under the status line, so there is no
    // walking around its end.
    let is_river = |p: Pos| {
        matches!(
            world.cell(p).map(|c| c.surface),
            Some(SurfaceTile::Water | SurfaceTile::Bridge { .. })
        )
    };
    let mouth = (0..world.height)
        .rev()
        .find(|&y| (0..world.width).any(|x| is_river(Pos::new(x, y))));
    let is_pond = |p: Pos| {
        matches!(
            world.cell(p).map(|c| c.surface),
            Some(SurfaceTile::Pond { .. })
        )
    };
    let is_water = |p: Pos| {
        matches!(
            world.cell(p).map(|c| c.surface),
            Some(SurfaceTile::Water | SurfaceTile::Pond { .. })
        ) || mouth.is_some_and(|y| p.y > y && is_river(Pos::new(p.x, y)))
    };
    let can_stand = |p: Pos| {
        !is_pond(p)
            && (p == goal || (bl.is_none_or(|r| !r.contains(p)) && !is_water(p) && !is_wall(p)))
    };
    // No squeezing diagonally between two water tiles, or past a wall's corner or door jamb.
    // Symmetric in `a` and `b`, so the BFS below may run backwards.
    let can_step = |a: Pos, b: Pos| {
        if a.x == b.x || a.y == b.y {
            return true;
        }
        let (c, d) = (Pos::new(b.x, a.y), Pos::new(a.x, b.y));
        !(is_water(c) && is_water(d)) && !is_wall(c) && !is_wall(d)
    };

    // Fast path: the entire straight walk is clear.
    let first = step_toward(cur, goal, max_x, max_y);
    let mut at = cur;
    let clear = loop {
        let next = step_toward(at, goal, max_x, max_y);
        if !can_stand(next) || !can_step(at, next) {
            break false;
        }
        if next == goal {
            break true;
        }
        at = next;
    };
    if clear {
        return Some(first);
    }

    // Full-grid BFS from `goal` back to `cur`.
    let w = usize::from(world.width);
    let h = usize::from(world.height);
    let idx_of = |p: Pos| usize::from(p.y) * w + usize::from(p.x);
    let neighbours = |p: Pos| {
        [
            (-1i32, 0i32),
            (1, 0),
            (0, -1),
            (0, 1),
            (-1, -1),
            (1, -1),
            (-1, 1),
            (1, 1),
        ]
        .into_iter()
        .filter_map(move |(dx, dy)| {
            let x = u16::try_from(i32::from(p.x) + dx).ok()?;
            let y = u16::try_from(i32::from(p.y) + dy).ok()?;
            (x <= max_x && y <= max_y).then_some(Pos::new(x, y))
        })
    };
    let mut dist = vec![u16::MAX; w * h];
    let mut q = std::collections::VecDeque::new();
    dist[idx_of(goal)] = 0;
    q.push_back(goal);
    while let Some(p) = q.pop_front() {
        if p == cur {
            break;
        }
        let next_d = dist[idx_of(p)].saturating_add(1);
        for np in neighbours(p) {
            let nidx = idx_of(np);
            if dist[nidx] == u16::MAX && (np == cur || can_stand(np)) && can_step(p, np) {
                dist[nidx] = next_d;
                q.push_back(np);
            }
        }
    }

    // Unreachable (e.g. the corner island before its bridge) leaves `cur_d` at `MAX`;
    // nothing next to `cur` is closer then, so `MoveTo` pops cleanly.
    let cur_d = dist[idx_of(cur)];
    neighbours(cur)
        .filter(|&np| dist[idx_of(np)] < cur_d && can_stand(np) && can_step(cur, np))
        .min_by_key(|&np| (dist[idx_of(np)], np.manhattan(goal), np))
}

fn step_toward(cur: Pos, goal: Pos, max_x: u16, max_y: u16) -> Pos {
    let nx = if cur.x < goal.x {
        cur.x.saturating_add(1)
    } else if cur.x > goal.x {
        cur.x.saturating_sub(1)
    } else {
        cur.x
    };
    let ny = if cur.y < goal.y {
        cur.y.saturating_add(1)
    } else if cur.y > goal.y {
        cur.y.saturating_sub(1)
    } else {
        cur.y
    };
    Pos::new(nx.min(max_x), ny.min(max_y))
}

fn project_outside_rect(p: Pos, bl: Rect, max_x: u16, max_y: u16) -> Pos {
    let mut cands: Vec<Pos> = Vec::with_capacity(4);
    if bl.x > 0 {
        cands.push(Pos::new(bl.x - 1, p.y.min(max_y)));
    }
    if bl.y > 0 {
        cands.push(Pos::new(p.x.min(max_x), bl.y - 1));
    }
    if bl.right() <= max_x {
        cands.push(Pos::new(bl.right(), p.y.min(max_y)));
    }
    if bl.bottom() <= max_y {
        cands.push(Pos::new(p.x.min(max_x), bl.bottom()));
    }
    cands
        .into_iter()
        .filter(|c| !bl.contains(*c))
        .min_by_key(|c| (c.manhattan(p), c.x, c.y))
        .unwrap_or(Pos::new(0, 1.min(max_y)))
}
