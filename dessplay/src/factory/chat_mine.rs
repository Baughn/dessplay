//! Upper-third chat mining ("Lexical Geology") with duplicate-line-safe
//! positional scroll tracking and quiet-chat west-seam deep-bore fallback.
//!
//! Pure and UI-agnostic: callers feed lightweight [`ChatScanRow`]s sampled
//! from the upper third of the rendered chat buffer (already skipping inline
//! images, unrevealed spoilers, selections, and scrollback).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::factory::catalog::{Catalog, ItemId};

/// One sampled character cell from the upper third of the chat pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChatScanCell {
    /// Column index inside the chat inner rect (`0..128`).
    pub col: u8,
    /// Rendered Unicode scalar at this cell.
    pub ch: char,
    /// Display width (`1` or `2` for wide CJK/emoji veins).
    pub width: u8,
    /// Whether this cell sits inside an ALL-CAPS run (`>= 3` uppercase letters).
    pub in_upper_run: bool,
}

/// One visual row sampled from the upper third of the chat pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatScanRow {
    /// FNV-1a content hash of the row's visible text.
    pub hash64: u64,
    /// Mineable cells on this row (spaces/borders/images/spoilers omitted).
    pub cells: Vec<ChatScanCell>,
}

/// Serialize `u128` as a `(lo: u64, hi: u64)` pair so RON (without `integer128`)
/// and postcard both round-trip `QuarryRow::depleted_cols` losslessly.
mod serde_u128_pair {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(val: &u128, s: S) -> Result<S::Ok, S::Error> {
        let lo = *val as u64;
        let hi = (*val >> 64) as u64;
        (lo, hi).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u128, D::Error> {
        let (lo, hi) = <(u64, u64)>::deserialize(d)?;
        Ok(u128::from(lo) | (u128::from(hi) << 64))
    }
}

/// Persisted depletion mask for one visual row in the quarry window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarryRow {
    /// Row content hash used to align vertical scroll shifts.
    pub hash64: u64,
    /// Unique monotonic row identity (distinguishes duplicate `"lol"` lines).
    pub seq_id: u64,
    /// Bit `col` is `1` iff that column has already been depleted.
    #[serde(with = "serde_u128_pair")]
    pub depleted_cols: u128,
    /// Privacy-safe FNV-1a hash of the first 8 non-space glyphs so width rewraps
    /// preserve existing depletion masks cleanly.
    #[serde(default)]
    pub prefix_hash: u64,
}

/// Every `SHAFT_SPACING`th chat row is a preferred mineshaft: two intact rows
/// between shafts, so each intact row touches exactly one of them.
const SHAFT_SPACING: u64 = 3;
/// Planning cost of digging out a letter on a shaft row.
const SHAFT_DIG_COST: u32 = 4;
/// Planning cost of digging out any other letter: worth it near a line's end, or
/// for a short crosscut up or down from a shaft.
const DIG_COST: u32 = 12;
/// Planning cost of crossing a blank cell in a sealed pocket.
const POCKET_COST: u32 = 1;

/// The quarry as terrain. Unmined letters are rock; every other cell is open, but
/// only the open cells connected on foot to the east margin are *walkable*.
///
/// Targeting and walking both read this one map, so a letter she can't walk up to
/// can't be mined, and she can't walk through rock.
struct QuarryMap {
    h: usize,
    /// Columns, including one always-open margin column on the east edge.
    w: usize,
    /// The unmined letter covering each cell (wide glyphs cover two).
    rock: Vec<Option<ChatScanCell>>,
    walkable: Vec<bool>,
}

impl QuarryMap {
    /// `None` when there is no chat to walk in.
    fn new(rows: &[QuarryRow], incoming: &[ChatScanRow]) -> Option<Self> {
        let h = incoming.len().min(rows.len());
        if h == 0 {
            return None;
        }
        let end = |c: &ChatScanCell| usize::from(c.col) + usize::from(c.width.max(1));
        let text_w = incoming[..h]
            .iter()
            .flat_map(|r| r.cells.iter().map(end))
            .max()
            .unwrap_or(1);
        let w = (text_w + 1).clamp(2, 127);
        let mut rock = vec![None; h * w];
        for (r, (row, qrow)) in incoming.iter().zip(rows).enumerate() {
            for &cell in &row.cells {
                if cell.col >= 126
                    || (qrow.depleted_cols & (1u128 << cell.col)) != 0
                    || matches!(cell.ch, '\u{2500}'..='\u{259F}')
                    || cell.ch.is_whitespace()
                {
                    continue;
                }
                for c in usize::from(cell.col)..end(&cell).min(w - 1) {
                    rock[r * w + c] = Some(cell);
                }
            }
        }
        let mut map = Self {
            h,
            w,
            rock,
            walkable: vec![true; h * w],
        };
        // The whole margin column is open, so flooding from any of it finds everything.
        let dist = map.walk_distances(w - 1);
        map.walkable = dist.iter().map(|&d| d != u32::MAX).collect();
        Some(map)
    }

    /// Orthogonal neighbours of cell `i`.
    fn neighbours(&self, i: usize) -> impl Iterator<Item = usize> + use<> {
        let (h, w) = (self.h, self.w);
        let (r, c) = (i / w, i % w);
        [
            (r > 0).then(|| i - w),
            (r + 1 < h).then(|| i + w),
            (c > 0).then(|| i - 1),
            (c + 1 < w).then(|| i + 1),
        ]
        .into_iter()
        .flatten()
    }

    /// Walking distance from open cell `from` to everywhere (`u32::MAX`: no way there).
    fn walk_distances(&self, from: usize) -> Vec<u32> {
        let mut dist = vec![u32::MAX; self.h * self.w];
        dist[from] = 0;
        let mut q = VecDeque::from([from]);
        while let Some(i) = q.pop_front() {
            for n in self.neighbours(i) {
                if self.rock[n].is_none() && dist[n] == u32::MAX {
                    dist[n] = dist[i] + 1;
                    q.push_back(n);
                }
            }
        }
        dist
    }

    /// Nearest walkable cell to `(col, row)`: itself, unless a scroll or rewrap
    /// just dropped text on top of her.
    fn footing(&self, (col, row): (u16, u16)) -> usize {
        let c = usize::from(col).min(self.w - 1);
        let r = usize::from(row).min(self.h - 1);
        let here = r * self.w + c;
        if self.walkable[here] {
            return here;
        }
        (0..self.walkable.len())
            .filter(|&i| self.walkable[i])
            .min_by_key(|&i| (i / self.w).abs_diff(r) + (i % self.w).abs_diff(c))
            .unwrap_or(self.w - 1)
    }

    fn pos(&self, i: usize) -> (u16, u16) {
        ((i % self.w) as u16, (i / self.w) as u16)
    }
}

/// Exposed chat-frontier target cell + reachable standing position for smooth walking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrontierTarget {
    /// Target letter row index (`0..H`).
    pub cell_row: u8,
    /// Target letter column index (`0..126`).
    pub cell_col: u8,
    /// Reachable empty/border standing column next to the target letter.
    pub stand_col: u8,
    /// Reachable empty/border standing row next to the target letter.
    pub stand_row: u8,
    /// Ore class of the targeted exposed frontier letter.
    pub ore: ItemId,
}

/// A mined strike result targeting either a chat glyph or the west-seam border.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MineHit {
    /// Ore yielded.
    pub item: ItemId,
    /// Quantity extracted (includes rich-vein multiplier + wide-glyph 2×).
    pub qty: u32,
    /// If mined from a visible chat cell, its `(row_idx, col)` for spark VFX.
    pub chat_cell: Option<(u8, u8)>,
}

/// Positional scroll-aligned quarry state for the upper third of chat.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatQuarry {
    /// Active visual rows (`0..H`) matching the upper third of chat.
    pub rows: Vec<QuarryRow>,
    /// Next monotonic row ID.
    next_seq: u64,
    /// Fractional Q8 deep-bore accumulator for quiet-chat west-seam mining.
    deep_bore_accum_q8: u32,
    /// Round-robin index over weighted west-seam ores.
    west_seam_cursor: u32,
}

impl ChatQuarry {
    /// Align current upper-third chat rows against the previous frame by
    /// vertical scroll offset `delta ∈ 0..=H`, preserving independent
    /// depletion masks even for duplicate identical lines (e.g. two `"lol"`s).
    pub fn sync_rows(&mut self, incoming: &[ChatScanRow]) {
        let h = incoming.len();
        if h == 0 {
            self.rows.clear();
            return;
        }
        if self.rows.len() == h {
            let best_delta = find_scroll_delta(&self.rows, incoming);
            if let Some(delta) = best_delta {
                if delta == 0 {
                    return;
                }
                let mut next = Vec::with_capacity(h);
                for prev_row in self.rows.iter().skip(delta) {
                    next.push(*prev_row);
                }
                for row in incoming.iter().skip(h - delta) {
                    self.next_seq = self.next_seq.saturating_add(1);
                    next.push(QuarryRow {
                        hash64: row.hash64,
                        seq_id: self.next_seq,
                        depleted_cols: 0,
                        prefix_hash: row_prefix_hash(row),
                    });
                }
                self.rows = next;
                return;
            }
        }
        // Resize / rewrap / major scroll jump: rebuild cleanly in 2 passes so
        // exact hashes match first and width-rewrapped lines preserve depletion
        // via their privacy-safe `prefix_hash`!
        let mut old: Vec<Option<QuarryRow>> = self.rows.iter().copied().map(Some).collect();
        let mut next: Vec<Option<QuarryRow>> = vec![None; h];

        // Pass 1: exact row hash matches.
        for (i, row) in incoming.iter().enumerate() {
            if let Some(pos) = old
                .iter()
                .position(|r| r.is_some_and(|qr| qr.hash64 == row.hash64))
                && let Some(matched) = old[pos].take()
            {
                next[i] = Some(matched);
            }
        }

        // Pass 2: prefix hash matches for lines whose tails rewrapped on pane resize.
        for (i, row) in incoming.iter().enumerate() {
            if next[i].is_some() {
                continue;
            }
            let pfx = row_prefix_hash(row);
            if pfx != 0
                && let Some(pos) = old
                    .iter()
                    .position(|r| r.is_some_and(|qr| qr.prefix_hash == pfx))
                && let Some(mut matched) = old[pos].take()
            {
                matched.hash64 = row.hash64;
                matched.prefix_hash = pfx;
                next[i] = Some(matched);
            }
        }

        // Pass 3: genuinely new lines start undepleted.
        let mut out = Vec::with_capacity(h);
        for (i, row) in incoming.iter().enumerate() {
            if let Some(matched) = next[i] {
                out.push(matched);
            } else {
                self.next_seq = self.next_seq.saturating_add(1);
                out.push(QuarryRow {
                    hash64: row.hash64,
                    seq_id: self.next_seq,
                    depleted_cols: 0,
                    prefix_hash: row_prefix_hash(row),
                });
            }
        }
        self.rows = out;
    }

    /// Classify a single chat cell into a raw ore [`ItemId`] using `catalog.ores`.
    pub fn classify_cell(catalog: &Catalog, cell: ChatScanCell) -> Option<ItemId> {
        // Never mine terminal box-drawing / block-element UI chrome (borders,
        // scrollbars, or worker sprites painted into a reused test buffer).
        if matches!(cell.ch, '\u{2500}'..='\u{259F}') {
            return None;
        }
        let lower = cell.ch.to_ascii_lowercase();
        let is_non_ascii = !cell.ch.is_ascii();
        let is_digit = cell.ch.is_ascii_digit();

        // Check high-value special rules first (kira_shard / zinc_ore).
        for rule in catalog.ores.iter().rev() {
            if rule.match_non_ascii && is_non_ascii {
                return Some(rule.item);
            }
            if rule.match_upper_run && cell.in_upper_run {
                return Some(rule.item);
            }
            if rule.match_digits && is_digit {
                return Some(rule.item);
            }
            if rule.chars.contains(&lower) {
                return Some(rule.item);
            }
        }
        // Fallback: any printable non-space glyph yields stone so nothing wastes.
        if !cell.ch.is_whitespace() {
            return Some(catalog.stone_item);
        }
        None
    }

    /// True iff at least one unmined cell matching `ore` exists anywhere in `incoming`.
    pub fn has_unmined_ore(
        &self,
        catalog: &Catalog,
        incoming: &[ChatScanRow],
        ore: ItemId,
    ) -> bool {
        for (r_idx, row) in incoming.iter().take(self.rows.len()).enumerate() {
            let mask = self.rows[r_idx].depleted_cols;
            for &cell in &row.cells {
                if cell.col >= 126 || (mask & (1u128 << cell.col)) != 0 {
                    continue;
                }
                if Self::classify_cell(catalog, cell) == Some(ore) {
                    return true;
                }
            }
        }
        false
    }

    /// Where a worker standing at workshop row `y` steps into the chat: the open
    /// margin on its east edge. `None` when there is no chat to enter.
    pub fn seam_entry(&self, incoming: &[ChatScanRow], y: u16) -> Option<(u16, u16)> {
        let map = QuarryMap::new(&self.rows, incoming)?;
        Some(((map.w - 1) as u16, y.min((map.h - 1) as u16)))
    }

    /// Select the chat letter to strike next for `preferred_ore`, for a worker at
    /// `cur_chat_pos` (default: just inside the east margin). Only letters next to
    /// a cell she can walk to qualify:
    /// - the nearest such letter of `preferred_ore`, if any;
    /// - else, if some is buried, the next letter on the cheapest dig to it, which
    ///   favours mineshafts along every [`SHAFT_SPACING`]th row over clearing rows;
    /// - else the nearest letter of any kind.
    pub fn select_frontier_target(
        &self,
        catalog: &Catalog,
        incoming: &[ChatScanRow],
        preferred_ore: Option<ItemId>,
        cur_chat_pos: Option<(u16, u16)>,
    ) -> Option<FrontierTarget> {
        let map = QuarryMap::new(&self.rows, incoming)?;
        let start = cur_chat_pos.map_or(map.w - 1, |p| map.footing(p));
        let dist = map.walk_distances(start);

        // Nearest place to stand next to rock cell `i`, with its walking distance.
        let stand_by = |i: usize| {
            map.neighbours(i)
                .filter(|&n| map.walkable[n])
                .map(|n| (dist[n], n))
                .min()
        };
        let target = |i: usize| -> Option<(u32, FrontierTarget)> {
            let cell = map.rock[i]?;
            let ore = Self::classify_cell(catalog, cell)?;
            let (d, stand) = stand_by(i)?;
            let (stand_col, stand_row) = map.pos(stand);
            Some((
                d,
                FrontierTarget {
                    cell_row: (i / map.w) as u8,
                    cell_col: cell.col,
                    stand_col: stand_col as u8,
                    stand_row: stand_row as u8,
                    ore,
                },
            ))
        };
        let nearest = |want: Option<ItemId>| {
            (0..map.rock.len())
                .filter_map(target)
                .filter(|(_, t)| want.is_none_or(|w| w == t.ore))
                .min_by_key(|(d, t)| (*d, Reverse(t.cell_col), t.cell_row))
                .map(|(_, t)| t)
        };

        if let Some(direct) = nearest(preferred_ore) {
            return Some(direct);
        }
        preferred_ore
            .and_then(|want| self.next_dig_cell(catalog, &map, want))
            .and_then(target)
            .map(|(_, t)| t)
            .or_else(|| nearest(None))
    }

    /// First rock cell to remove on the cheapest dig from walkable ground to a buried
    /// `want`. Nothing is remembered between strikes: each one makes the chosen dig
    /// cheaper by at least as much as any rival, so she sticks to it.
    fn next_dig_cell(&self, catalog: &Catalog, map: &QuarryMap, want: ItemId) -> Option<usize> {
        let n_cells = map.rock.len();
        let mut cost = vec![u32::MAX; n_cells];
        let mut from = vec![usize::MAX; n_cells];
        let mut heap = BinaryHeap::new();
        for i in (0..n_cells).filter(|&i| map.walkable[i]) {
            cost[i] = 0;
            heap.push(Reverse((0u32, i)));
        }
        while let Some(Reverse((d, i))) = heap.pop() {
            if d > cost[i] {
                continue;
            }
            if map.rock[i].and_then(|c| Self::classify_cell(catalog, c)) == Some(want) {
                // Walk the dig back to where it leaves walkable ground.
                let mut first = i;
                while !map.walkable[from[first]] {
                    first = from[first];
                }
                return Some(first);
            }
            for n in map.neighbours(i) {
                // `seq_id` belongs to the line, so shafts stay put as chat scrolls.
                let step = match map.rock[n] {
                    None => POCKET_COST,
                    Some(_) if self.rows[n / map.w].seq_id.is_multiple_of(SHAFT_SPACING) => {
                        SHAFT_DIG_COST
                    }
                    Some(_) => DIG_COST,
                };
                if d + step < cost[n] {
                    cost[n] = d + step;
                    from[n] = i;
                    heap.push(Reverse((d + step, n)));
                }
            }
        }
        None
    }

    /// Advance a worker smoothly (`<= max_steps` tiles) from `from` toward the open
    /// cell `goal`, along cells she can walk. If a scroll or rewrap buried her, she
    /// first scrambles straight out to the nearest open ground.
    pub fn step_chat_walk(
        &self,
        incoming: &[ChatScanRow],
        from: (u16, u16),
        goal: (u16, u16),
        max_steps: usize,
    ) -> (u16, u16) {
        let Some(map) = QuarryMap::new(&self.rows, incoming) else {
            return goal;
        };
        let footing = map.footing(from);
        if map.pos(footing) != from {
            let (gx, gy) = map.pos(footing);
            let (mut x, mut y) = from;
            for _ in 0..max_steps {
                if x != gx {
                    x = if x < gx { x + 1 } else { x - 1 };
                } else if y != gy {
                    y = if y < gy { y + 1 } else { y - 1 };
                }
            }
            return (x, y);
        }
        let dist = map.walk_distances(map.footing(goal));
        let mut at = footing;
        for _ in 0..max_steps {
            let Some(next) = map.neighbours(at).find(|&n| dist[n] < dist[at]) else {
                break;
            };
            at = next;
        }
        map.pos(at)
    }

    /// Mine one specific exposed cell `(row_idx, col)` that a worker has walked up to.
    pub fn mine_exposed_cell(
        &mut self,
        catalog: &Catalog,
        incoming: &[ChatScanRow],
        row_idx: u8,
        col: u8,
        vein_mult: u8,
    ) -> Option<MineHit> {
        let r_idx = usize::from(row_idx);
        let row = incoming.get(r_idx)?;
        let qrow = self.rows.get_mut(r_idx)?;
        if col >= 126 || (qrow.depleted_cols & (1u128 << col)) != 0 {
            return None;
        }
        let &cell = row.cells.iter().find(|c| c.col == col)?;
        let ore = Self::classify_cell(catalog, cell)?;
        qrow.depleted_cols |= 1u128 << cell.col;
        if cell.width == 2 && cell.col + 1 < 127 {
            qrow.depleted_cols |= 1u128 << (cell.col + 1);
        }
        let width_bonus = u32::from(cell.width.max(1));
        let qty = u32::from(vein_mult.max(1)).saturating_mul(width_bonus);
        Some(MineHit {
            item: ore,
            qty,
            chat_cell: Some((row_idx, cell.col)),
        })
    }

    /// Extract ore from the exposed chat frontier (or west-seam sub-strata
    /// deep-bore when chat is quiet or depleted).
    pub fn mine_strike(
        &mut self,
        catalog: &Catalog,
        incoming: &[ChatScanRow],
        preferred_ore: Option<ItemId>,
        vein_mult: u8,
        deep_bore_q8: u16,
    ) -> Option<MineHit> {
        // 1. Strike a letter reachable on foot from the east margin.
        if let Some(target) = self.select_frontier_target(catalog, incoming, preferred_ore, None)
            && let Some(hit) = self.mine_exposed_cell(
                catalog,
                incoming,
                target.cell_row,
                target.cell_col,
                vein_mult,
            )
        {
            return Some(hit);
        }

        // 2. Quiet-chat west-seam sub-strata deep-bore fallback.
        self.deep_bore_accum_q8 = self
            .deep_bore_accum_q8
            .saturating_add(u32::from(deep_bore_q8.max(32)));
        let whole = self.deep_bore_accum_q8 >> 8;
        if whole == 0 {
            return None;
        }
        self.deep_bore_accum_q8 &= 0xFF;

        let ore = self.pick_west_seam_ore(catalog, preferred_ore);
        Some(MineHit {
            item: ore,
            qty: whole,
            chat_cell: None,
        })
    }

    /// Expose depleted column bitmasks for post-render non-destructive styling.
    pub fn depleted_masks(&self) -> Vec<u128> {
        self.rows.iter().map(|r| r.depleted_cols).collect()
    }

    fn pick_west_seam_ore(&mut self, catalog: &Catalog, preferred: Option<ItemId>) -> ItemId {
        // If caller explicitly prefers a west-seam-capable ore (stone/iron/coal),
        // bias directly to it when available; otherwise weighted round-robin.
        if let Some(pref) = preferred
            && catalog
                .ores
                .iter()
                .any(|o| o.item == pref && o.west_seam_weight > 0)
        {
            return pref;
        }
        let total: u32 = catalog
            .ores
            .iter()
            .map(|o| u32::from(o.west_seam_weight))
            .sum();
        if total == 0 {
            return catalog.stone_item;
        }
        let slot = self.west_seam_cursor % total;
        self.west_seam_cursor = self.west_seam_cursor.wrapping_add(17);
        let mut acc = 0u32;
        for o in &catalog.ores {
            acc += u32::from(o.west_seam_weight);
            if slot < acc {
                return o.item;
            }
        }
        catalog.stone_item
    }
}

/// Build synthetic [`ChatScanRow`]s from plain ASCII/UTF-8 strings (for tests and
/// the headless replay harness).
pub fn scan_lines(lines: &[&str]) -> Vec<ChatScanRow> {
    lines
        .iter()
        .map(|line| {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for b in line.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            let chars: Vec<char> = line.chars().collect();
            let mut upper_flags = vec![false; chars.len()];
            let mut run_start: Option<usize> = None;
            for (i, &c) in chars.iter().enumerate() {
                if c.is_ascii_uppercase() {
                    if run_start.is_none() {
                        run_start = Some(i);
                    }
                } else {
                    if let Some(s) = run_start
                        && i - s >= 3
                    {
                        for flag in &mut upper_flags[s..i] {
                            *flag = true;
                        }
                    }
                    run_start = None;
                }
            }
            if let Some(s) = run_start
                && chars.len() - s >= 3
            {
                for flag in &mut upper_flags[s..] {
                    *flag = true;
                }
            }

            let mut cells = Vec::new();
            let mut col: u8 = 0;
            for (i, &ch) in chars.iter().enumerate() {
                let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1) as u8;
                if !ch.is_whitespace() && col < 126 {
                    cells.push(ChatScanCell {
                        col,
                        ch,
                        width: w.max(1),
                        in_upper_run: upper_flags[i],
                    });
                }
                col = col.saturating_add(w.max(1));
            }
            ChatScanRow {
                hash64: hash,
                cells,
            }
        })
        .collect()
}

fn row_prefix_hash(row: &ChatScanRow) -> u64 {
    if row.cells.is_empty() {
        return 0;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for cell in row.cells.iter().take(8) {
        for b in (cell.ch as u32).to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn find_scroll_delta(prev: &[QuarryRow], curr: &[ChatScanRow]) -> Option<usize> {
    let h = prev.len();
    for delta in 0..=h {
        let overlap = h - delta;
        if overlap == 0 {
            return Some(h);
        }
        let matches = (0..overlap).all(|i| prev[i + delta].hash64 == curr[i].hash64);
        if matches {
            return Some(delta);
        }
    }
    None
}
