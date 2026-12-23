//! Non-destructive upper-third chat mining ("Lexical Geology") over the
//! post-render `ratatui::Buffer`.
//!
//! Reads rendered characters from the upper third of `#chat-log-frame` (inside
//! borders), skipping inline protocol images, unrevealed spoiler spans, and
//! wide trailing cells. Depleted cells keep their original glyphs intact and
//! are restyled in-place as readable carved bedrock slate.

use tuirealm::ratatui::buffer::Buffer;
use tuirealm::ratatui::layout::{Position, Rect};
use tuirealm::ratatui::style::{Color, Modifier};

use crate::factory::chat_mine::{ChatScanCell, ChatScanRow};
use crate::factory::world::{FxEvent, FxKind};
use crate::ui::cells::{untouchable, width};

/// Compute the inner upper-third mining band of the chat pane (inside borders).
/// Returns an empty rect if the chat pane is too small to mine cleanly.
pub(crate) fn upper_third_inner(chat: Rect) -> Rect {
    if chat.width < 4 || chat.height < 6 {
        return Rect::default();
    }
    let inner_w = chat.width.saturating_sub(2);
    let inner_h = chat.height.saturating_sub(2);
    let band_h = (inner_h / 3).max(1);
    Rect::new(chat.x + 1, chat.y + 1, inner_w, band_h)
}

/// Sample mineable cells from the upper third of the already-rendered chat
/// frame buffer. Skips protocol-image cells, unrevealed spoiler rects, and
/// whitespace.
pub(crate) fn scan_upper_third(buf: &Buffer, band: Rect, skip_rects: &[Rect]) -> Vec<ChatScanRow> {
    if band.is_empty() {
        return Vec::new();
    }
    let mut rows = Vec::with_capacity(usize::from(band.height));
    for y in band.top()..band.bottom() {
        let mut raw_chars: Vec<(u8, char, u8, bool)> = Vec::new();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut skip_next_wide = false;

        for x in band.left()..band.right() {
            let col = x.saturating_sub(band.left());
            if col >= 126 {
                break;
            }
            if skip_next_wide {
                skip_next_wide = false;
                continue;
            }
            let Some(cell) = buf.cell((x, y)) else {
                continue;
            };
            let sym = cell.symbol();
            for b in sym.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            let w = width(cell).max(1);
            if w > 1 {
                skip_next_wide = true;
            }
            let pos = Position::new(x, y);
            let blocked = untouchable(cell) || skip_rects.iter().any(|rect| rect.contains(pos));
            if blocked {
                continue;
            }
            let mut chars = sym.chars();
            let Some(ch) = chars.next() else {
                continue;
            };
            // Skip multi-codepoint grapheme clusters only if whitespace.
            if ch.is_whitespace() {
                raw_chars.push((col as u8, ch, w.min(2) as u8, false));
                continue;
            }
            raw_chars.push((col as u8, ch, w.min(2) as u8, true));
        }

        // Detect ALL-CAPS runs (`>= 3` consecutive ASCII uppercase letters).
        let mut upper_flags = vec![false; raw_chars.len()];
        let mut run_start: Option<usize> = None;
        for (i, &(_, ch, _, mineable)) in raw_chars.iter().enumerate() {
            if mineable && ch.is_ascii_uppercase() {
                if run_start.is_none() {
                    run_start = Some(i);
                }
            } else {
                if let Some(start) = run_start
                    && i - start >= 3
                {
                    for flag in &mut upper_flags[start..i] {
                        *flag = true;
                    }
                }
                run_start = None;
            }
        }
        if let Some(start) = run_start
            && raw_chars.len() - start >= 3
        {
            for flag in &mut upper_flags[start..] {
                *flag = true;
            }
        }

        let mut cells = Vec::new();
        for (i, &(col, ch, w, mineable)) in raw_chars.iter().enumerate() {
            if mineable {
                cells.push(ChatScanCell {
                    col,
                    ch,
                    width: w,
                    in_upper_run: upper_flags[i],
                });
            }
        }

        rows.push(ChatScanRow {
            hash64: hash,
            cells,
        });
    }
    rows
}

/// Apply non-destructive "Depleted Strata" styling and brief strike glints to
/// the upper third of the chat pane. Original glyphs are NEVER erased.
pub(crate) fn apply_chat_depletion(
    buf: &mut Buffer,
    band: Rect,
    depleted_masks: &[u128],
    fx: &[FxEvent],
    skip_rects: &[Rect],
    truecolor: bool,
) {
    if band.is_empty() {
        return;
    }
    let bedrock_fg = if truecolor {
        Color::Rgb(72, 79, 88)
    } else {
        Color::DarkGray
    };
    let strike_fg = if truecolor {
        Color::Rgb(255, 211, 61)
    } else {
        Color::LightYellow
    };

    for (r_idx, &mask) in depleted_masks.iter().enumerate() {
        if mask == 0 {
            continue;
        }
        let y = band.top().saturating_add(r_idx as u16);
        if y >= band.bottom() {
            break;
        }
        for col in 0..band.width.min(126) {
            if (mask & (1u128 << col)) == 0 {
                continue;
            }
            let x = band.left().saturating_add(col);
            let pos = Position::new(x, y);
            if skip_rects.iter().any(|rect| rect.contains(pos)) {
                continue;
            }
            let Some(cell) = buf.cell_mut((x, y)) else {
                continue;
            };
            if untouchable(cell) || cell.symbol().trim().is_empty() {
                continue;
            }
            cell.set_fg(bedrock_fg);
            cell.modifier.remove(Modifier::BOLD);
        }
    }

    // Highlight any active mining strike cell in-place without replacing its glyph.
    for ev in fx {
        if let FxKind::Strike {
            chat_cell: Some((row_idx, col)),
        } = ev.kind
        {
            let y = band.top().saturating_add(u16::from(row_idx));
            let x = band.left().saturating_add(u16::from(col));
            if y >= band.bottom() || x >= band.right() {
                continue;
            }
            let pos = Position::new(x, y);
            if skip_rects.iter().any(|rect| rect.contains(pos)) {
                continue;
            }
            if let Some(cell) = buf.cell_mut((x, y))
                && !untouchable(cell)
                && !cell.symbol().trim().is_empty()
            {
                cell.set_fg(strike_fg);
                cell.modifier.insert(Modifier::BOLD);
            }
        }
    }
}
