//! Upper-third chat mining ("Lexical Geology") with duplicate-line-safe
//! positional scroll tracking and quiet-chat west-seam deep-bore fallback.
//!
//! Pure and UI-agnostic: callers feed lightweight [`ChatScanRow`]s sampled
//! from the upper third of the rendered chat buffer (already skipping inline
//! images, unrevealed spoilers, selections, and scrollback).

use std::collections::VecDeque;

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
    /// Privacy-safe FNV-1a hash of the first 8 non-space glyphs so width rewraps
    /// preserve existing depletion masks cleanly.
    #[serde(default)]
    pub prefix_hash: u64,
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
    /// Effective east border column width of the sampled chat rows (`>= 1`).
    pub chat_width: u16,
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

    /// Compute `(h, w, solid, reachable)` for the current upper-third chat quarry.
    /// A cell is `reachable` iff it is empty/depleted and connected via 4-neighbors
    /// to the open east border (`col = w - 1` or right of a row's letters).
    fn compute_frontier_grid(
        &self,
        incoming: &[ChatScanRow],
    ) -> (usize, usize, Vec<bool>, Vec<bool>) {
        let h = incoming.len().min(self.rows.len());
        if h == 0 {
            return (0, 0, Vec::new(), Vec::new());
        }
        let max_col = incoming
            .iter()
            .take(h)
            .flat_map(|r| r.cells.iter())
            .map(|c| usize::from(c.col).saturating_add(usize::from(c.width.max(1))))
            .max()
            .unwrap_or(1);
        // Add 1 open margin column on the east edge so every row's rightmost letter
        // is reachable from the workshop seam.
        let w = (max_col + 1).clamp(2, 127);
        let mut solid = vec![false; h * w];
        for (r_idx, row) in incoming.iter().take(h).enumerate() {
            let mask = self.rows[r_idx].depleted_cols;
            for &cell in &row.cells {
                if cell.col >= 126
                    || (mask & (1u128 << cell.col)) != 0
                    || matches!(cell.ch, '\u{2500}'..='\u{259F}')
                {
                    continue;
                }
                let c = usize::from(cell.col);
                if c < w {
                    solid[r_idx * w + c] = true;
                }
                if cell.width == 2 && c + 1 < w {
                    solid[r_idx * w + c + 1] = true;
                }
            }
        }
        let mut reachable = vec![false; h * w];
        let mut q = VecDeque::new();
        for r in 0..h {
            let idx = r * w + (w - 1);
            if !solid[idx] {
                reachable[idx] = true;
                q.push_back((r, w - 1));
            }
        }
        while let Some((r, c)) = q.pop_front() {
            let neighbors = [
                (r.wrapping_sub(1), c, r > 0),
                (r + 1, c, r + 1 < h),
                (r, c.wrapping_sub(1), c > 0),
                (r, c + 1, c + 1 < w),
            ];
            for (nr, nc, ok) in neighbors {
                if !ok {
                    continue;
                }
                let nidx = nr * w + nc;
                if !solid[nidx] && !reachable[nidx] {
                    reachable[nidx] = true;
                    q.push_back((nr, nc));
                }
            }
        }
        (h, w, solid, reachable)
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

    /// Select an exposed-frontier chat cell for `preferred_ore`:
    /// - Only cells directly adjacent to the east-border flood-fill are mineable
    ///   (tunneling behind unmined letters is structurally unrepresentable!).
    /// - If `preferred_ore` is buried behind unmined stone/filler, targets the
    ///   exposed frontier cell closest to the nearest buried `preferred_ore` so
    ///   Isako physically digs through stone to reach it.
    pub fn select_frontier_target(
        &self,
        catalog: &Catalog,
        incoming: &[ChatScanRow],
        preferred_ore: Option<ItemId>,
        cur_chat_pos: Option<(u16, u16)>,
    ) -> Option<FrontierTarget> {
        let (h, w, _solid, reachable) = self.compute_frontier_grid(incoming);
        if h == 0 || w == 0 {
            return None;
        }
        let mut exposed: Vec<FrontierTarget> = Vec::new();
        let mut buried_pref: Vec<(u8, u8)> = Vec::new();

        for (r_idx, row) in incoming.iter().take(h).enumerate() {
            let mask = self.rows[r_idx].depleted_cols;
            for &cell in &row.cells {
                if cell.col >= 126
                    || (mask & (1u128 << cell.col)) != 0
                    || matches!(cell.ch, '\u{2500}'..='\u{259F}')
                {
                    continue;
                }
                let Some(ore) = Self::classify_cell(catalog, cell) else {
                    continue;
                };
                let c = usize::from(cell.col);
                let cw = usize::from(cell.width.max(1));
                // Check 4-neighbors around the cell's occupied column(s), preferring east first.
                let mut stand: Option<(usize, usize)> = None;
                let east_c = c + cw;
                if east_c < w && reachable[r_idx * w + east_c] {
                    stand = Some((east_c, r_idx));
                } else {
                    'probe: for dc in 0..cw {
                        let cc = c + dc;
                        if cc >= w {
                            continue;
                        }
                        let cands = [
                            (r_idx.wrapping_sub(1), cc, r_idx > 0),
                            (r_idx + 1, cc, r_idx + 1 < h),
                            (r_idx, cc.wrapping_sub(1), cc > 0),
                            (r_idx, cc + 1, cc + 1 < w),
                        ];
                        for (nr, nc, ok) in cands {
                            if ok && reachable[nr * w + nc] {
                                stand = Some((nc, nr));
                                break 'probe;
                            }
                        }
                    }
                }
                if let Some((sc, sr)) = stand {
                    exposed.push(FrontierTarget {
                        cell_row: r_idx as u8,
                        cell_col: cell.col,
                        stand_col: sc.min(126) as u8,
                        stand_row: sr as u8,
                        chat_width: w as u16,
                        ore,
                    });
                } else if preferred_ore == Some(ore) {
                    buried_pref.push((r_idx as u8, cell.col));
                }
            }
        }

        if exposed.is_empty() {
            return None;
        }
        let ref_pos = cur_chat_pos.unwrap_or(((w.saturating_sub(1)) as u16, 0));
        let dist_to_ref = |t: &FrontierTarget| -> u16 {
            u16::from(t.stand_col).abs_diff(ref_pos.0) + u16::from(t.stand_row).abs_diff(ref_pos.1)
        };

        // 1. Prefer an exposed cell matching `preferred_ore` directly.
        if let Some(best_direct) = exposed
            .iter()
            .filter(|t| preferred_ore.is_none() || preferred_ore == Some(t.ore))
            .min_by_key(|t| (dist_to_ref(t), std::cmp::Reverse(t.cell_col), t.cell_row))
        {
            return Some(*best_direct);
        }

        // 2. If `preferred_ore` is buried behind solid letters, dig the exposed
        //    frontier cell closest to the nearest buried vein!
        if !buried_pref.is_empty()
            && let Some(best_dig) = exposed.iter().min_by_key(|t| {
                let min_d = buried_pref
                    .iter()
                    .map(|&(br, bc)| {
                        u16::from(t.cell_col.abs_diff(bc)) + u16::from(t.cell_row.abs_diff(br))
                    })
                    .min()
                    .unwrap_or(u16::MAX);
                (min_d, dist_to_ref(t), std::cmp::Reverse(t.cell_col))
            })
        {
            return Some(*best_dig);
        }

        // 3. Otherwise chip the nearest exposed frontier letter.
        exposed
            .iter()
            .min_by_key(|t| (dist_to_ref(t), std::cmp::Reverse(t.cell_col), t.cell_row))
            .copied()
    }

    /// Advance a worker smoothly (`<= max_steps` tiles) from `from` toward `goal`
    /// through cleared/empty chat cells without ever teleporting.
    pub fn step_chat_walk(
        &self,
        incoming: &[ChatScanRow],
        from: (u16, u16),
        goal: (u16, u16),
        max_steps: usize,
    ) -> (u16, u16) {
        if from == goal || max_steps == 0 {
            return from;
        }
        let (h, w, solid, _) = self.compute_frontier_grid(incoming);
        if h > 0 && w > 0 {
            let sr = usize::from(from.1).min(h - 1);
            let sc = usize::from(from.0).min(w - 1);
            let gr = usize::from(goal.1).min(h - 1);
            let gc = usize::from(goal.0).min(w - 1);
            if sr == gr && sc == gc {
                return goal;
            }
            // BFS from `goal` backwards so we can walk `max_steps` forward from `(sr, sc)`.
            let mut dist = vec![u16::MAX; h * w];
            let mut q = VecDeque::new();
            dist[gr * w + gc] = 0;
            q.push_back((gr, gc));
            while let Some((r, c)) = q.pop_front() {
                let d = dist[r * w + c].saturating_add(1);
                let neighbors = [
                    (r.wrapping_sub(1), c, r > 0),
                    (r + 1, c, r + 1 < h),
                    (r, c.wrapping_sub(1), c > 0),
                    (r, c + 1, c + 1 < w),
                ];
                for (nr, nc, ok) in neighbors {
                    if !ok {
                        continue;
                    }
                    let nidx = nr * w + nc;
                    if (!solid[nidx] || (nr == sr && nc == sc)) && dist[nidx] == u16::MAX {
                        dist[nidx] = d;
                        q.push_back((nr, nc));
                    }
                }
            }
            if dist[sr * w + sc] < u16::MAX {
                let mut r = sr;
                let mut c = sc;
                for _ in 0..max_steps {
                    if r == gr && c == gc {
                        break;
                    }
                    let cur_d = dist[r * w + c];
                    let neighbors = [
                        (r.wrapping_sub(1), c, r > 0),
                        (r + 1, c, r + 1 < h),
                        (r, c.wrapping_sub(1), c > 0),
                        (r, c + 1, c + 1 < w),
                    ];
                    if let Some((nr, nc, _)) = neighbors
                        .into_iter()
                        .filter(|&(nr, nc, ok)| ok && dist[nr * w + nc] < cur_d)
                        .min_by_key(|&(nr, nc, _)| dist[nr * w + nc])
                    {
                        r = nr;
                        c = nc;
                    } else {
                        break;
                    }
                }
                return (c as u16, r as u16);
            }
        }
        // Fallback: direct clamped Manhattan step (`<= max_steps` tiles total).
        let mut cx = from.0;
        let mut cy = from.1;
        for _ in 0..max_steps {
            if cx < goal.0 {
                cx += 1;
            } else if cx > goal.0 {
                cx -= 1;
            } else if cy < goal.1 {
                cy += 1;
            } else if cy > goal.1 {
                cy -= 1;
            } else {
                break;
            }
        }
        (cx, cy)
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

    /// Peek the exact next exposed-frontier chat cell `(row_idx, col, ore_id)` that
    /// [`Self::mine_strike`] would target (returns `None` when chat is quiet or
    /// fully depleted and west-seam deep-bore would be used instead).
    pub fn peek_target_cell(
        &self,
        catalog: &Catalog,
        incoming: &[ChatScanRow],
        preferred_ore: Option<ItemId>,
    ) -> Option<(u8, u8, ItemId)> {
        self.select_frontier_target(catalog, incoming, preferred_ore, None)
            .map(|t| (t.cell_row, t.cell_col, t.ore))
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
        // 1. Respect the exposed east-border frontier (never tunnel behind unmined letters!).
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
