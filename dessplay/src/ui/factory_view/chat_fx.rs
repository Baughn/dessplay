//! Destructive upper-third chat mining ("Lexical Geology") over the
//! post-render `ratatui::Buffer`.
//!
//! Reads rendered characters from the upper third of `#chat-log-frame` (inside
//! borders), skipping inline protocol images, unrevealed spoiler spans, and
//! wide trailing cells. Mined cells are visibly erased (`' '`) while at the
//! live tail (even when chat is focused) and cleanly revealed intact whenever
//! the user scrolls back, selects text, or searches.

use tuirealm::ratatui::buffer::Buffer;
use tuirealm::ratatui::layout::{Position, Rect};
use tuirealm::ratatui::style::{Color, Modifier};

use crate::factory::chat_mine::{ChatScanCell, ChatScanRow};
use crate::factory::world::{FxEvent, FxKind};
use crate::ui::cells::{Ink, put, untouchable, width};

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
        let mut hash_syms: Vec<&str> = Vec::new();
        let mut last_non_ws_idx: usize = 0;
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
            hash_syms.push(sym);
            if !sym.trim().is_empty() {
                last_non_ws_idx = hash_syms.len();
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

        // Hash only trimmed row content (up to the last non-whitespace cell) so
        // widening or narrowing the chat pane without rewrapping never mutates
        // `hash64` or wipes mined chat holes.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for sym in &hash_syms[..last_non_ws_idx] {
            for b in sym.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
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

/// Apply destructive upper-third chat mining holes (`' '`) and bright active
/// pickaxe strike sparks (`*`) over the post-render chat buffer. Skips
/// protocol-image cells and unrevealed spoiler rects, and clears wide-glyph
/// pairs together so no half-wide residue remains.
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
            let cell_w = match buf.cell((x, y)) {
                Some(cell) if !untouchable(cell) && !cell.symbol().trim().is_empty() => width(cell),
                _ => continue,
            };
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(" ");
                cell.modifier.remove(
                    Modifier::BOLD
                        | Modifier::UNDERLINED
                        | Modifier::CROSSED_OUT
                        | Modifier::REVERSED,
                );
            }
            if cell_w > 1 {
                let trail_x = x.saturating_add(1);
                if trail_x < band.right()
                    && !skip_rects
                        .iter()
                        .any(|rect| rect.contains(Position::new(trail_x, y)))
                    && let Some(trail) = buf.cell_mut((trail_x, y))
                    && !untouchable(trail)
                {
                    trail.set_symbol(" ");
                    trail.modifier.remove(
                        Modifier::BOLD
                            | Modifier::UNDERLINED
                            | Modifier::CROSSED_OUT
                            | Modifier::REVERSED,
                    );
                }
            }
        }
    }

    // Paint bright pickaxe strike spark over active mined chat cell.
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
            let cell_w = match buf.cell((x, y)) {
                Some(cell) if !untouchable(cell) => width(cell),
                _ => continue,
            };
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol("*");
                cell.set_fg(strike_fg);
                cell.modifier.insert(Modifier::BOLD);
            }
            if cell_w > 1 {
                let trail_x = x.saturating_add(1);
                if trail_x < band.right()
                    && !skip_rects
                        .iter()
                        .any(|rect| rect.contains(Position::new(trail_x, y)))
                    && let Some(trail) = buf.cell_mut((trail_x, y))
                    && !untouchable(trail)
                {
                    trail.set_symbol(" ");
                }
            }
        }
    }
}

/// Paint upright, forward-looking `2×2` Isako inside the upper third of the chat
/// pane, her pickaxe side on the cell she stands on (`chat_pos = (col, row)`).
/// She faces left, or right when `strike` (the `(row, col)` being struck) is on
/// her right, and never covers the struck letter's spark. Optionally shows her
/// carried item's single-letter `code`; skips protocol-image cells and
/// unrevealed spoilers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_chat_isako(
    buf: &mut Buffer,
    band: Rect,
    chat_pos: (u16, u16),
    strike: Option<(u8, u8)>,
    busy: bool,
    carried_code: Option<(char, Color)>,
    tick_phase: bool,
    skip_rects: &[Rect],
    truecolor: bool,
) {
    if band.width < 2 || band.height < 1 {
        return;
    }
    let (hair_fg, visor_fg, body_fg, tool_fg) = if truecolor {
        (
            Color::Rgb(95, 86, 112),
            Color::Rgb(120, 225, 255),
            Color::Rgb(201, 209, 217),
            Color::Rgb(88, 166, 255),
        )
    } else {
        (Color::White, Color::Cyan, Color::White, Color::Cyan)
    };

    let target_x = band.left().saturating_add(chat_pos.0);
    let target_y = band.top().saturating_add(chat_pos.1);
    let max_ix = band.right().saturating_sub(2);
    // Facing LEFT (`─▜` / `<▐`) or RIGHT (`▛─` / `▐>`), with the hand on `chat_pos`.
    let facing_left = strike.is_none_or(|(_, col)| u16::from(col) <= chat_pos.0);
    let ix = if facing_left {
        target_x
    } else {
        target_x.saturating_sub(1)
    }
    .clamp(band.left(), max_ix.max(band.left()));
    let spark = strike.map(|(row, col)| {
        Position::new(
            band.left().saturating_add(u16::from(col)),
            band.top().saturating_add(u16::from(row)),
        )
    });
    let iy = if band.height >= 2 {
        target_y
            .min(band.bottom().saturating_sub(2))
            .max(band.top())
    } else {
        band.top()
    };

    let cells = if facing_left {
        let pick = if busy {
            if tick_phase { '<' } else { '─' }
        } else if carried_code.is_some() {
            '─'
        } else {
            '│'
        };
        [
            (ix, iy, '─', Ink::new(visor_fg, Modifier::BOLD)),
            (
                ix.saturating_add(1),
                iy,
                '▜',
                Ink::new(hair_fg, Modifier::BOLD),
            ),
            (
                ix,
                iy.saturating_add(1),
                pick,
                Ink::new(if busy { tool_fg } else { body_fg }, Modifier::BOLD),
            ),
            (
                ix.saturating_add(1),
                iy.saturating_add(1),
                '▐',
                Ink::new(body_fg, Modifier::empty()),
            ),
        ]
    } else {
        let pick = if busy {
            if tick_phase { '>' } else { '─' }
        } else if carried_code.is_some() {
            '─'
        } else {
            '│'
        };
        [
            (ix, iy, '▛', Ink::new(hair_fg, Modifier::BOLD)),
            (
                ix.saturating_add(1),
                iy,
                '─',
                Ink::new(visor_fg, Modifier::BOLD),
            ),
            (
                ix,
                iy.saturating_add(1),
                '▐',
                Ink::new(body_fg, Modifier::empty()),
            ),
            (
                ix.saturating_add(1),
                iy.saturating_add(1),
                pick,
                Ink::new(if busy { tool_fg } else { body_fg }, Modifier::BOLD),
            ),
        ]
    };

    for (x, y, ch, ink) in cells {
        if x < band.left() || x >= band.right() || y < band.top() || y >= band.bottom() {
            continue;
        }
        let pos = Position::new(x, y);
        if spark == Some(pos) || skip_rects.iter().any(|rect| rect.contains(pos)) {
            continue;
        }
        let _ = put(buf, i32::from(x), i32::from(y), ch, ink);
    }

    // Place the carried item badge ABOVE Isako's head (or in front of her lower
    // hand when against the top border) — never against her visor on row `iy`.
    if let Some((code, color)) = carried_code {
        let carry_pos = if iy > band.top() {
            let head_x = if facing_left {
                ix.saturating_add(1)
            } else {
                ix
            };
            Some((head_x, iy.saturating_sub(1)))
        } else {
            let foot_y = iy.saturating_add(1);
            let hand_x = if facing_left {
                ix.checked_sub(1)
            } else {
                Some(ix.saturating_add(2))
            };
            hand_x.map(|hx| (hx, foot_y))
        };
        if let Some((cx, cy)) = carry_pos
            && cx >= band.left()
            && cx < band.right()
            && cy >= band.top()
            && cy < band.bottom()
            && spark != Some(Position::new(cx, cy))
            && !skip_rects
                .iter()
                .any(|rect| rect.contains(Position::new(cx, cy)))
        {
            let _ = put(
                buf,
                i32::from(cx),
                i32::from(cy),
                code,
                Ink::new(color, Modifier::BOLD),
            );
        }
    }
}
