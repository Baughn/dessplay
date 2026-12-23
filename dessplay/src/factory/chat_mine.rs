//! Upper-third chat mining ("Lexical Geology") with duplicate-line-safe
//! positional scroll tracking and quiet-chat west-seam deep-bore fallback.
//!
//! Pure and UI-agnostic: callers feed lightweight [`ChatScanRow`]s sampled
//! from the upper third of the rendered chat buffer (already skipping inline
//! images, unrevealed spoilers, selections, and scrollback).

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

/// Persisted depletion mask for one visual row in the quarry window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarryRow {
    /// Row content hash used to align vertical scroll shifts.
    pub hash64: u64,
    /// Unique monotonic row identity (distinguishes duplicate `"lol"` lines).
    pub seq_id: u64,
    /// Bit `col` is `1` iff that column has already been depleted.
    pub depleted_cols: u128,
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
                    });
                }
                self.rows = next;
                return;
            }
        }
        // Resize / rewrap / major scroll jump: rebuild cleanly, reusing masks
        // by first unused matching hash where possible.
        let mut old = self.rows.clone();
        let mut next = Vec::with_capacity(h);
        for row in incoming {
            if let Some(pos) = old.iter().position(|r| r.hash64 == row.hash64) {
                let matched = old.remove(pos);
                next.push(matched);
            } else {
                self.next_seq = self.next_seq.saturating_add(1);
                next.push(QuarryRow {
                    hash64: row.hash64,
                    seq_id: self.next_seq,
                    depleted_cols: 0,
                });
            }
        }
        self.rows = next;
    }

    /// Classify a single chat cell into a raw ore [`ItemId`] using `catalog.ores`.
    pub fn classify_cell(catalog: &Catalog, cell: ChatScanCell) -> Option<ItemId> {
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

    /// Peek the exact next unmined chat cell `(row_idx, col, ore_id)` that
    /// [`Self::mine_strike`] would target (returns `None` when chat is quiet or
    /// fully depleted and west-seam deep-bore would be used instead).
    pub fn peek_target_cell(
        &self,
        catalog: &Catalog,
        incoming: &[ChatScanRow],
        preferred_ore: Option<ItemId>,
    ) -> Option<(u8, u8, ItemId)> {
        let mut best: Option<(u8, u8, ItemId)> = None;
        for (r_idx, row) in incoming.iter().enumerate() {
            let Some(qrow) = self.rows.get(r_idx) else {
                continue;
            };
            for &cell in row.cells.iter().rev() {
                if cell.col >= 126 {
                    continue;
                }
                if (qrow.depleted_cols & (1u128 << cell.col)) != 0 {
                    continue;
                }
                let Some(ore) = Self::classify_cell(catalog, cell) else {
                    continue;
                };
                if preferred_ore.is_none() || preferred_ore == Some(ore) {
                    return Some((r_idx as u8, cell.col, ore));
                }
                if best.is_none() {
                    best = Some((r_idx as u8, cell.col, ore));
                }
            }
        }
        best
    }

    /// Extract ore matching `preferred_ore` (or any unmined glyph if `None`)
    /// from the visible chat rows; falls back cleanly to the west-seam
    /// sub-strata deep-bore when chat is quiet or depleted.
    pub fn mine_strike(
        &mut self,
        catalog: &Catalog,
        incoming: &[ChatScanRow],
        preferred_ore: Option<ItemId>,
        vein_mult: u8,
        deep_bore_q8: u16,
    ) -> Option<MineHit> {
        // 1. Scan visible chat rows nearest the west workshop border (rightmost
        //    chat cols first, matching Isako reaching across the `│` seam).
        let mut best: Option<(usize, ChatScanCell, ItemId)> = None;
        for (r_idx, row) in incoming.iter().enumerate() {
            let Some(qrow) = self.rows.get(r_idx) else {
                continue;
            };
            for &cell in row.cells.iter().rev() {
                if cell.col >= 126 {
                    continue;
                }
                if (qrow.depleted_cols & (1u128 << cell.col)) != 0 {
                    continue;
                }
                let Some(ore) = Self::classify_cell(catalog, cell) else {
                    continue;
                };
                if preferred_ore.is_none() || preferred_ore == Some(ore) {
                    best = Some((r_idx, cell, ore));
                    break;
                }
                if best.is_none() {
                    best = Some((r_idx, cell, ore));
                }
            }
            if best
                .as_ref()
                .is_some_and(|(_, _, o)| preferred_ore == Some(*o))
            {
                break;
            }
        }

        if let Some((r_idx, cell, ore)) = best {
            if let Some(qrow) = self.rows.get_mut(r_idx) {
                qrow.depleted_cols |= 1u128 << cell.col;
                if cell.width == 2 && cell.col + 1 < 127 {
                    qrow.depleted_cols |= 1u128 << (cell.col + 1);
                }
            }
            let width_bonus = u32::from(cell.width.max(1));
            let qty = u32::from(vein_mult.max(1)).saturating_mul(width_bonus);
            return Some(MineHit {
                item: ore,
                qty,
                chat_cell: Some((r_idx as u8, cell.col)),
            });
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
