//! Strict single-width Unicode renderer for Houseguest v2 ("Isako's Workshop")
//! over the right-column terminal canvas, with clean per-pane focus punch-through.

use tuirealm::ratatui::buffer::Buffer;
use tuirealm::ratatui::layout::{Position, Rect};
use tuirealm::ratatui::style::{Color, Modifier};

use crate::factory::brain::{Pastime, WorkerKind};
use crate::factory::catalog::{Dir, GridScale, LivingSlot, MachineBehavior};
use crate::factory::depot::CommsEntry;
use crate::factory::world::{
    BENCH_WIDTH, FlowerSpecies, FxKind, GhostOp, GroundTile, KineticTile, Pos, SurfaceTile,
    TunnelRole,
};
use crate::factory::{FactorySim, SimOutput};
use crate::ui::cells::{Ink, put, untouchable};

/// Semantic color palette for workshop rendering (`TrueColor` vs `Limited`).
#[derive(Clone, Copy)]
struct Palette {
    truecolor: bool,
    floor_bg: Color,
    living_bg: Color,
    living_dirt_bg: Color,
    living_dirt_fg: Color,
    living_plank_bg: Color,
    living_plank_fg: Color,
    grove_bg: Color,
    belt_bg: Color,
    header_bg: Color,
    frame_t1: Color,
    frame_t2: Color,
    frame_t3: Color,
    shaft_idle: Color,
    shaft_live: Color,
    belt_t1: Color,
    belt_t3: Color,
    tree_sprout: Color,
    tree_sapling: Color,
    tree_mature: Color,
    tree_trunk: Color,
    rock_fg: Color,
    boulder_fg: Color,
    water_fg: Color,
    water_bg: Color,
    pond_fg: Color,
    pond_bg: Color,
    fish_fg: Color,
    grass_fg: Color,
    ground_dirt_fg: Color,
    ground_meadow_bg: Color,
    ground_meadow_fg: Color,
    ground_pebble_fg: Color,
    ground_moss_fg: Color,
    wildflower_a: Color,
    wildflower_b: Color,
    flowerbed_bg: Color,
    flowerbed_soil_fg: Color,
    flower_cosmos: Color,
    flower_marigold: Color,
    flower_bellflower: Color,
    flower_daisy: Color,
    reed_fg: Color,
    bush_fg: Color,
    bridge_fg: Color,
    path_fg: Color,
    paper: Color,
    chalk: Color,
    compile_flash: Color,
    hair: Color,
    visor: Color,
    mojo: Color,
    fault: Color,
    text: Color,
    dim: Color,
    action_dim: Color,
    tooltip_bg: Color,
    tooltip_border: Color,
    tooltip_badge: Color,
}

impl Palette {
    fn new(truecolor: bool) -> Self {
        if truecolor {
            Self {
                truecolor: true,
                floor_bg: crate::ui::theme::TRUECOLOR_BACKGROUND,
                living_bg: Color::Rgb(22, 27, 34),
                living_dirt_bg: Color::Rgb(28, 22, 18),
                living_dirt_fg: Color::Rgb(92, 74, 56),
                living_plank_bg: Color::Rgb(42, 31, 21),
                living_plank_fg: Color::Rgb(132, 98, 64),
                grove_bg: Color::Rgb(15, 22, 18),
                belt_bg: Color::Rgb(22, 27, 34),
                header_bg: Color::Rgb(20, 25, 33),
                frame_t1: Color::Rgb(110, 118, 129),
                frame_t2: Color::Rgb(209, 134, 22),
                frame_t3: Color::Rgb(227, 179, 65),
                shaft_idle: Color::Rgb(72, 79, 88),
                shaft_live: Color::Rgb(176, 136, 62),
                belt_t1: Color::Rgb(92, 104, 120),
                belt_t3: Color::Rgb(210, 170, 75),
                tree_sprout: Color::Rgb(86, 140, 86),
                tree_sapling: Color::Rgb(63, 185, 80),
                tree_mature: Color::Rgb(126, 231, 135),
                tree_trunk: Color::Rgb(166, 124, 82),
                rock_fg: Color::Rgb(139, 148, 158),
                boulder_fg: Color::Rgb(177, 186, 196),
                water_fg: Color::Rgb(56, 139, 253),
                water_bg: Color::Rgb(15, 32, 54),
                pond_fg: Color::Rgb(78, 178, 214),
                pond_bg: Color::Rgb(14, 34, 46),
                fish_fg: Color::Rgb(236, 180, 96),
                grass_fg: Color::Rgb(63, 140, 78),
                ground_dirt_fg: Color::Rgb(58, 52, 46),
                ground_meadow_bg: Color::Rgb(15, 22, 17),
                ground_meadow_fg: Color::Rgb(48, 92, 56),
                ground_pebble_fg: Color::Rgb(84, 88, 94),
                ground_moss_fg: Color::Rgb(58, 108, 72),
                wildflower_a: Color::Rgb(196, 168, 88),
                wildflower_b: Color::Rgb(186, 134, 168),
                flowerbed_bg: Color::Rgb(34, 24, 18),
                flowerbed_soil_fg: Color::Rgb(92, 68, 50),
                flower_cosmos: Color::Rgb(238, 130, 182),
                flower_marigold: Color::Rgb(244, 182, 56),
                flower_bellflower: Color::Rgb(128, 168, 248),
                flower_daisy: Color::Rgb(235, 236, 224),
                reed_fg: Color::Rgb(88, 146, 82),
                bush_fg: Color::Rgb(74, 168, 92),
                bridge_fg: Color::Rgb(198, 144, 38),
                path_fg: Color::Rgb(150, 112, 72),
                paper: Color::Rgb(240, 230, 205),
                chalk: Color::Rgb(88, 166, 255),
                compile_flash: Color::Rgb(121, 192, 255),
                hair: Color::Rgb(95, 86, 112),
                visor: Color::Rgb(120, 225, 255),
                mojo: Color::Rgb(163, 190, 140),
                fault: Color::Rgb(248, 81, 73),
                text: Color::Rgb(201, 209, 217),
                dim: Color::Rgb(110, 118, 129),
                action_dim: Color::Rgb(139, 148, 158),
                tooltip_bg: Color::Rgb(18, 24, 34),
                tooltip_border: Color::Rgb(110, 152, 210),
                tooltip_badge: Color::Rgb(240, 198, 116),
            }
        } else {
            Self {
                truecolor: false,
                floor_bg: Color::Reset,
                living_bg: Color::Reset,
                living_dirt_bg: Color::Reset,
                living_dirt_fg: Color::DarkGray,
                living_plank_bg: Color::Reset,
                living_plank_fg: Color::Yellow,
                grove_bg: Color::Reset,
                belt_bg: Color::Reset,
                header_bg: Color::Reset,
                frame_t1: Color::Gray,
                frame_t2: Color::Yellow,
                frame_t3: Color::LightYellow,
                shaft_idle: Color::DarkGray,
                shaft_live: Color::Yellow,
                belt_t1: Color::DarkGray,
                belt_t3: Color::Yellow,
                tree_sprout: Color::Green,
                tree_sapling: Color::Green,
                tree_mature: Color::LightGreen,
                tree_trunk: Color::Yellow,
                rock_fg: Color::Gray,
                boulder_fg: Color::White,
                water_fg: Color::Cyan,
                water_bg: Color::Reset,
                pond_fg: Color::LightCyan,
                pond_bg: Color::Reset,
                fish_fg: Color::LightYellow,
                grass_fg: Color::Green,
                ground_dirt_fg: Color::DarkGray,
                ground_meadow_bg: Color::Reset,
                ground_meadow_fg: Color::Green,
                ground_pebble_fg: Color::DarkGray,
                ground_moss_fg: Color::Green,
                wildflower_a: Color::Yellow,
                wildflower_b: Color::Magenta,
                flowerbed_bg: Color::Reset,
                flowerbed_soil_fg: Color::DarkGray,
                flower_cosmos: Color::LightMagenta,
                flower_marigold: Color::LightYellow,
                flower_bellflower: Color::LightBlue,
                flower_daisy: Color::White,
                reed_fg: Color::Green,
                bush_fg: Color::LightGreen,
                bridge_fg: Color::Yellow,
                path_fg: Color::Yellow,
                paper: Color::White,
                chalk: Color::Cyan,
                compile_flash: Color::LightCyan,
                hair: Color::White,
                visor: Color::Cyan,
                mojo: Color::LightGreen,
                fault: Color::LightRed,
                text: Color::White,
                dim: Color::DarkGray,
                action_dim: Color::DarkGray,
                tooltip_bg: Color::Reset,
                tooltip_border: Color::Cyan,
                tooltip_badge: Color::LightYellow,
            }
        }
    }

    fn item_color(&self, key: &str) -> Color {
        if self.truecolor {
            match key {
                "slate" => Color::Rgb(139, 148, 158),
                "warm_slate" => Color::Rgb(156, 163, 175),
                "rust" => Color::Rgb(210, 153, 34),
                "gold_rust" => Color::Rgb(227, 179, 65),
                "ember" => Color::Rgb(255, 166, 87),
                "copper" => Color::Rgb(240, 136, 62),
                "bright_copper" => Color::Rgb(255, 166, 87),
                "mint" => Color::Rgb(126, 231, 135),
                "kira" => Color::Rgb(210, 168, 255),
                "silver" => Color::Rgb(240, 246, 252),
                "steel" => Color::Rgb(177, 186, 196),
                "ochre" => Color::Rgb(210, 153, 34),
                "teal" => Color::Rgb(63, 185, 80),
                "brass" => Color::Rgb(227, 179, 65),
                "bright_gold" => Color::Rgb(255, 211, 61),
                "cyan" => Color::Rgb(88, 166, 255),
                "prism" => Color::Rgb(188, 140, 255),
                _ => self.text,
            }
        } else {
            match key {
                "slate" | "warm_slate" => Color::Gray,
                "rust" | "ochre" | "brass" => Color::Yellow,
                "gold_rust" | "bright_gold" => Color::LightYellow,
                "ember" | "copper" | "bright_copper" => Color::LightRed,
                "mint" | "teal" => Color::LightGreen,
                "kira" | "prism" => Color::LightMagenta,
                "silver" | "steel" => Color::White,
                "cyan" => Color::LightCyan,
                _ => self.text,
            }
        }
    }
}

/// Safe clipped cell paint: skips cells inside `clip_out` (focus punch-through)
/// and protocol-image cells (`untouchable`), keeping wide glyphs intact.
#[allow(clippy::too_many_arguments)]
fn paint_cell(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    ch: char,
    fg: Color,
    bg: Color,
    modifier: Modifier,
    clip_out: Option<Rect>,
) {
    if let Some(clip) = clip_out
        && clip.contains(Position::new(x, y))
    {
        return;
    }
    if put(buf, i32::from(x), i32::from(y), ch, Ink::new(fg, modifier))
        && let Some(cell) = buf.cell_mut((x, y))
        && !untouchable(cell)
    {
        cell.set_bg(bg);
    }
}

/// Write a single-line ASCII/single-width label clipped to `max_x` and `clip_out`.
#[allow(clippy::too_many_arguments)]
fn paint_str(
    buf: &mut Buffer,
    start_x: u16,
    y: u16,
    max_x: u16,
    text: &str,
    fg: Color,
    bg: Color,
    modifier: Modifier,
    clip_out: Option<Rect>,
) {
    let mut x = start_x;
    for ch in text.chars() {
        if x >= max_x {
            break;
        }
        paint_cell(buf, x, y, ch, fg, bg, modifier, clip_out);
        x = x.saturating_add(1);
    }
}

/// Render the entire factory workshop onto `canvas`, cleanly leaving every cell
/// inside `focus_punch` byte-identical to the underlying focused pane.
/// When `isako_in_chat` is true, Isako's `2×2` sprite is painted directly inside
/// the chat pane by `chat_fx::paint_chat_isako` rather than on the workshop floor.
/// Resolve a catalog item color key into a terminal [`Color`].
pub(crate) fn item_color(key: &str, truecolor: bool) -> Color {
    Palette::new(truecolor).item_color(key)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_workshop(
    buf: &mut Buffer,
    sim: &FactorySim,
    out: &SimOutput,
    canvas: Rect,
    focus_punch: Option<Rect>,
    truecolor: bool,
    isako_in_chat: bool,
    isako_facing_left: bool,
    pixel_living_active: bool,
    hover_pos: Option<(u16, u16)>,
) {
    if canvas.width < 12 || canvas.height < 6 {
        return;
    }
    let pal = Palette::new(truecolor);
    let tick_phase = (sim.world.tick & 1) == 1;
    let any_rpm = out.telemetry.total_supply_su > 0 && !out.telemetry.any_overstressed;

    // 1. Opaque textured backdrop fill (header, alcove dirt/wood-plank floor,
    // and edge-to-edge outdoor ground cover so the pane never reads as an empty void).
    let living = out.zones.living;
    let living_inner = sim.world.living_inner_rect();
    let grove = out.zones.grove;
    let max_rpm_tier = sim
        .world
        .networks
        .iter()
        .filter(|n| n.supply_su > 0 && !n.overstressed)
        .map(|n| n.rpm_tier)
        .max()
        .unwrap_or(1);
    for row in 0..canvas.height {
        let sy = canvas.top().saturating_add(row);
        for col in 0..canvas.width {
            let sx = canvas.left().saturating_add(col);
            let p = Pos::new(col, row);
            let h = col.wrapping_mul(17) ^ row.wrapping_mul(31);
            let (ch, fg, bg) = if row == 0 {
                (' ', pal.dim, pal.header_bg)
            } else if living.contains(p) {
                if !pixel_living_active && living_inner.contains(p) {
                    if sim.world.living_planks.contains_key(&p) {
                        let grain = if (col + row) % 3 == 0 { '╌' } else { '─' };
                        (grain, pal.living_plank_fg, pal.living_plank_bg)
                    } else {
                        let speck = match h % 7 {
                            0 => '.',
                            3 => '·',
                            _ => ' ',
                        };
                        (speck, pal.living_dirt_fg, pal.living_dirt_bg)
                    }
                } else {
                    (' ', pal.dim, pal.living_bg)
                }
            } else {
                let ground = sim.world.cell(p).map_or(GroundTile::Dirt, |c| c.ground);
                let base_bg = if grove.contains(p) {
                    pal.grove_bg
                } else if matches!(
                    ground,
                    GroundTile::Meadow
                        | GroundTile::Wildflower
                        | GroundTile::Reed
                        | GroundTile::Moss
                ) {
                    pal.ground_meadow_bg
                } else {
                    pal.floor_bg
                };
                match ground {
                    GroundTile::Dirt => {
                        let speck = match h % 11 {
                            0 => '·',
                            5 => '.',
                            _ => ' ',
                        };
                        (speck, pal.ground_dirt_fg, base_bg)
                    }
                    GroundTile::Meadow => {
                        let blade = match h % 6 {
                            0 => ',',
                            2 => '\'',
                            4 => '·',
                            _ => ' ',
                        };
                        (blade, pal.ground_meadow_fg, base_bg)
                    }
                    GroundTile::Pebble => {
                        let stone = match h % 5 {
                            0 => '·',
                            2 => ':',
                            _ => '.',
                        };
                        (stone, pal.ground_pebble_fg, base_bg)
                    }
                    GroundTile::Moss => {
                        let moss = match h % 4 {
                            0 => '·',
                            2 => ',',
                            _ => ' ',
                        };
                        (moss, pal.ground_moss_fg, base_bg)
                    }
                    GroundTile::Wildflower => {
                        let flower_fg = if h % 2 == 0 {
                            pal.wildflower_a
                        } else {
                            pal.wildflower_b
                        };
                        let glyph = if h % 3 == 0 { '*' } else { '·' };
                        (glyph, flower_fg, base_bg)
                    }
                    GroundTile::Reed => {
                        let reed = if h % 2 == 0 { '╎' } else { '│' };
                        (reed, pal.reed_fg, base_bg)
                    }
                    GroundTile::Flowerbed => {
                        let furrow = match h % 3 {
                            0 => '~',
                            1 => '·',
                            _ => '.',
                        };
                        (furrow, pal.flowerbed_soil_fg, pal.flowerbed_bg)
                    }
                }
            };
            paint_cell(buf, sx, sy, ch, fg, bg, Modifier::empty(), focus_punch);
        }
    }

    // 2. Underfloor kinetic shafts (visible on empty floor cells; belts draw over).
    paint_shafts(buf, sim, canvas, focus_punch, &pal, any_rpm, max_rpm_tier);

    // 3. Living Space enclosure, threshold hatch (with crossing scanline), and
    // Unicode slot props (skipped when the pixel `easel` canvas renders them).
    paint_living_space(
        buf,
        sim,
        out,
        canvas,
        focus_punch,
        &pal,
        tick_phase,
        pixel_living_active,
    );

    // 4. Surface logistics (belts, splitters, tunnels, floor piles, trees + moving items).
    paint_logistics(buf, sim, canvas, focus_punch, &pal, max_rpm_tier);

    // 5. Chalk blueprint ghosts (revealed progressively by chalk_revealed cursor).
    paint_ghosts(buf, sim, canvas, focus_punch, &pal);

    // 6. Placed machines (RPM-scaled animation, live crate fill bars, fault badges;
    // skips `alcove_workbench` when pixel `easel` Living Space renders it).
    paint_machines(buf, sim, canvas, focus_punch, &pal, pixel_living_active);

    // 7. Workers: Isako (2×2 upright forward-looking) + Mojos (1×1), omitting
    // in-living workers when pixel `easel` Living Space renders them.
    paint_workers(
        buf,
        sim,
        out,
        canvas,
        focus_punch,
        &pal,
        tick_phase,
        isako_in_chat,
        isako_facing_left,
        pixel_living_active,
    );

    // 8. Ephemeral FX (compile flashes, west-seam sparks, Mojo bonks, trade parcels).
    paint_fx(buf, out, canvas, focus_punch, &pal);

    // 9. Compact top header, bottom-right `Inventory` and `Recent` boxes,
    // consistent bottom grumble bar (` > isako: ... `), quiet grey
    // `Action: <chain>` readout below it, and `[ Slipstream Comms ]` footer.
    paint_header(buf, sim, out, canvas, focus_punch, &pal);
    let comms = sim.slipstream_comms();
    let comms_h: u16 = if !comms.is_empty() && canvas.height >= 10 {
        let max_body = if canvas.height >= 28 { 2 } else { 1 };
        (comms.len().min(max_body) + 1) as u16
    } else {
        0
    };
    let show_action = !out.action_chain.is_empty() && canvas.height >= 5;
    let show_bark = out.telemetry.latest_bark.is_some() && canvas.height >= 4;
    let footer_h: u16 = comms_h + u16::from(show_bark) + u16::from(show_action);
    paint_hud_column(buf, sim, out, footer_h, canvas, focus_punch, &pal);
    if comms_h > 0 {
        paint_slipstream_comms(buf, comms, canvas, focus_punch, &pal);
    }
    if show_action {
        let action_y = canvas
            .bottom()
            .saturating_sub(comms_h.saturating_add(1))
            .max(canvas.top().saturating_add(1));
        paint_action_chain_at(buf, &out.action_chain, action_y, canvas, focus_punch, &pal);
    }
    if let Some(bark) = &out.telemetry.latest_bark
        && show_bark
    {
        let bark_y = canvas
            .bottom()
            .saturating_sub(
                comms_h
                    .saturating_add(u16::from(show_action))
                    .saturating_add(1),
            )
            .max(canvas.top().saturating_add(1));
        paint_bark_at(buf, bark, bark_y, canvas, focus_punch, &pal);
    }

    // 10. Floating mouse-hover inspection card (avoids focus punch-through and
    // any active Kitty/iTerm2 pixel Living Space image cells).
    if let Some(pos) = hover_pos
        && let Some(card) = super::inspect::inspect_at(
            sim,
            out,
            pos,
            canvas,
            focus_punch,
            footer_h,
            pixel_living_active,
        )
    {
        paint_tooltip(
            buf,
            &card,
            canvas,
            out.zones.living,
            focus_punch,
            footer_h,
            pixel_living_active,
            &pal,
        );
    }
}

fn paint_shafts(
    buf: &mut Buffer,
    sim: &FactorySim,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
    any_rpm: bool,
    max_rpm_tier: u8,
) {
    let fg = if any_rpm {
        if max_rpm_tier >= 3 {
            pal.frame_t3
        } else {
            pal.shaft_live
        }
    } else {
        pal.shaft_idle
    };
    let fast_phase = if max_rpm_tier >= 2 {
        (sim.world.tick & 1) == 1
    } else {
        ((sim.world.tick / 2) & 1) == 1
    };
    let mods = if any_rpm && max_rpm_tier >= 3 {
        Modifier::BOLD
    } else {
        Modifier::empty()
    };
    let max_y = canvas.height.min(sim.world.height);
    let max_x = canvas.width.min(sim.world.width);
    for y in 1..max_y {
        for x in 0..max_x {
            let Some(cell) = sim.world.cell(Pos::new(x, y)) else {
                continue;
            };
            if let KineticTile::Shaft { horiz, vert, .. } = cell.kinetic {
                let ch = match (horiz, vert) {
                    (true, true) => {
                        if any_rpm && fast_phase {
                            'x'
                        } else {
                            '+'
                        }
                    }
                    (true, false) => {
                        if any_rpm && max_rpm_tier >= 3 && fast_phase {
                            '─'
                        } else {
                            '╌'
                        }
                    }
                    (false, true) => {
                        if any_rpm && max_rpm_tier >= 3 && fast_phase {
                            '│'
                        } else {
                            '╎'
                        }
                    }
                    (false, false) => '·',
                };
                paint_cell(
                    buf,
                    canvas.left().saturating_add(x),
                    canvas.top().saturating_add(y),
                    ch,
                    fg,
                    pal.floor_bg,
                    mods,
                    focus_punch,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_living_space(
    buf: &mut Buffer,
    sim: &FactorySim,
    out: &SimOutput,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
    tick_phase: bool,
    pixel_living_active: bool,
) {
    let l = out.zones.living;
    let Some(hatch) = out.zones.hatch() else {
        return;
    };
    let rx = l.right().saturating_sub(1);
    let by = l.bottom().saturating_sub(1);
    let border_fg = match out.telemetry.room_tier {
        3 => pal.frame_t3,
        2 => pal.frame_t2,
        _ => pal.frame_t1,
    };

    for y in l.y..l.bottom() {
        if y == 0 || y >= canvas.height {
            continue;
        }
        for x in l.x..l.right() {
            if x >= canvas.width {
                continue;
            }
            let ch = if x == l.x && y == l.y {
                Some('┌')
            } else if x == rx && y == l.y {
                Some('┐')
            } else if x == l.x && y == by {
                Some('└')
            } else if x == rx && y == by {
                Some('┘')
            } else if y == l.y || y == by {
                Some('─')
            } else if x == l.x || x == rx {
                Some('│')
            } else {
                None
            };
            if let Some(c) = ch {
                paint_cell(
                    buf,
                    canvas.left().saturating_add(x),
                    canvas.top().saturating_add(y),
                    c,
                    border_fg,
                    pal.living_bg,
                    Modifier::empty(),
                    focus_punch,
                );
            }
        }
    }

    // Diegetic airlock threshold (`╤`, flashing bright cyan scanline `▒`/`░`
    // while any worker crosses the boundary between factory & Living Space).
    if hatch.x < canvas.width && hatch.y > 0 && hatch.y < canvas.height {
        let crossing = out.workers.iter().any(|w| w.threshold_crossing);
        let (ch, fg) = if crossing {
            (if tick_phase { '▒' } else { '░' }, pal.compile_flash)
        } else {
            ('╤', pal.chalk)
        };
        paint_cell(
            buf,
            canvas.left().saturating_add(hatch.x),
            canvas.top().saturating_add(hatch.y),
            ch,
            fg,
            pal.living_bg,
            Modifier::BOLD,
            focus_punch,
        );
    }

    if pixel_living_active {
        return;
    }

    // Draw each owned Living Space prop at its actual stored alcove position
    // (`world.living_prop_pos`, falling back to its preferred spot).
    let inner = sim.world.living_inner_rect();
    if inner.w < 3 || inner.h < 2 {
        return;
    }

    let slot_order = [
        LivingSlot::Light,
        LivingSlot::Wall,
        LivingSlot::Bed,
        LivingSlot::Books,
        LivingSlot::Pantry,
        LivingSlot::Media,
        LivingSlot::Pet,
        LivingSlot::Desk,
    ];
    for slot in slot_order {
        let Some(&prop_id) = out.living_props.get(&slot) else {
            continue;
        };
        let Some(pos) = sim
            .world
            .living_prop_pos
            .get(&slot)
            .copied()
            .filter(|&p| {
                p.x >= inner.x
                    && p.y >= inner.y
                    && p.x + 3 <= inner.right()
                    && p.y + 2 <= inner.bottom()
            })
            .or_else(|| {
                sim.world
                    .preferred_prop_pos(&sim.catalog, slot, Some(slot))
                    .map(|(p, _)| p)
            })
        else {
            continue;
        };
        let prop = sim.catalog.prop(prop_id);
        let item_def = sim.catalog.item(prop.item);
        let fg = pal.item_color(&item_def.color);
        for (dy, line) in prop.glyph.iter().enumerate() {
            let py = pos.y.saturating_add(dy as u16);
            if py >= canvas.height {
                continue;
            }
            for (dx, ch) in line.chars().enumerate() {
                let px = pos.x.saturating_add(dx as u16);
                if px >= canvas.width {
                    continue;
                }
                let cell_bg = if sim.world.living_planks.contains_key(&Pos::new(px, py)) {
                    pal.living_plank_bg
                } else {
                    pal.living_dirt_bg
                };
                paint_cell(
                    buf,
                    canvas.left().saturating_add(px),
                    canvas.top().saturating_add(py),
                    ch,
                    fg,
                    cell_bg,
                    Modifier::empty(),
                    focus_punch,
                );
            }
        }
    }
}

fn paint_logistics(
    buf: &mut Buffer,
    sim: &FactorySim,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
    max_rpm_tier: u8,
) {
    let tick_phase = if max_rpm_tier >= 2 {
        (sim.world.tick & 1) == 1
    } else {
        ((sim.world.tick / 2) & 1) == 1
    };
    let grove = sim.world.zones.grove;
    let max_y = canvas.height.min(sim.world.height);
    let max_x = canvas.width.min(sim.world.width);
    for y in 1..max_y {
        for x in 0..max_x {
            let Some(cell) = sim.world.cell(Pos::new(x, y)) else {
                continue;
            };
            let sx = canvas.left().saturating_add(x);
            let sy = canvas.top().saturating_add(y);
            match cell.surface {
                SurfaceTile::Belt {
                    dir, tier, item, ..
                } => {
                    if let Some((item_id, _)) = item {
                        let def = sim.catalog.item(item_id);
                        paint_cell(
                            buf,
                            sx,
                            sy,
                            def.glyph,
                            pal.item_color(&def.color),
                            pal.belt_bg,
                            Modifier::BOLD,
                            focus_punch,
                        );
                    } else {
                        let ch = belt_glyph(sim, Pos::new(x, y), dir, tier, tick_phase);
                        let fg = if tier >= 3 { pal.belt_t3 } else { pal.belt_t1 };
                        paint_cell(
                            buf,
                            sx,
                            sy,
                            ch,
                            fg,
                            pal.belt_bg,
                            Modifier::empty(),
                            focus_punch,
                        );
                    }
                }
                SurfaceTile::Tunnel { role, item, .. } => {
                    if let Some((item_id, _)) = item {
                        let def = sim.catalog.item(item_id);
                        paint_cell(
                            buf,
                            sx,
                            sy,
                            def.glyph,
                            pal.item_color(&def.color),
                            pal.belt_bg,
                            Modifier::BOLD,
                            focus_punch,
                        );
                    } else {
                        let ch = match role {
                            TunnelRole::Entry => '[',
                            TunnelRole::Exit => ']',
                        };
                        paint_cell(
                            buf,
                            sx,
                            sy,
                            ch,
                            pal.frame_t2,
                            pal.belt_bg,
                            Modifier::BOLD,
                            focus_punch,
                        );
                    }
                }
                SurfaceTile::Splitter { filter, item, .. } => {
                    if let Some((item_id, _)) = item {
                        let def = sim.catalog.item(item_id);
                        paint_cell(
                            buf,
                            sx,
                            sy,
                            def.glyph,
                            pal.item_color(&def.color),
                            pal.belt_bg,
                            Modifier::BOLD,
                            focus_punch,
                        );
                    } else {
                        let fg = if filter.is_some() {
                            pal.frame_t3
                        } else {
                            pal.frame_t1
                        };
                        paint_cell(
                            buf,
                            sx,
                            sy,
                            '┼',
                            fg,
                            pal.belt_bg,
                            Modifier::BOLD,
                            focus_punch,
                        );
                    }
                }
                SurfaceTile::FloorPile { item, count } => {
                    let def = sim.catalog.item(item);
                    let mods = if count >= 8 {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    };
                    paint_cell(
                        buf,
                        sx,
                        sy,
                        def.glyph,
                        pal.item_color(&def.color),
                        pal.floor_bg,
                        mods,
                        focus_punch,
                    );
                }
                SurfaceTile::Tree { stage, .. } => {
                    let bg = if grove.contains(Pos::new(x, y)) {
                        pal.grove_bg
                    } else {
                        pal.floor_bg
                    };
                    if sim.grid_scale() == GridScale::Spacious {
                        match stage {
                            0 => {
                                paint_cell(
                                    buf,
                                    sx,
                                    sy,
                                    ',',
                                    pal.tree_sprout,
                                    bg,
                                    Modifier::empty(),
                                    focus_punch,
                                );
                            }
                            1 => {
                                // 1×2 sapling: trunk at anchor `(x, y)` + canopy `▓` above.
                                paint_cell(
                                    buf,
                                    sx,
                                    sy,
                                    '│',
                                    pal.tree_trunk,
                                    bg,
                                    Modifier::empty(),
                                    focus_punch,
                                );
                                if let Some(cy) = y.checked_sub(1)
                                    && can_paint_tree_canopy(sim, x, cy, canvas)
                                {
                                    let cbg = if grove.contains(Pos::new(x, cy)) {
                                        pal.grove_bg
                                    } else {
                                        pal.floor_bg
                                    };
                                    paint_cell(
                                        buf,
                                        sx,
                                        canvas.top().saturating_add(cy),
                                        '▓',
                                        pal.tree_sapling,
                                        cbg,
                                        Modifier::BOLD,
                                        focus_punch,
                                    );
                                }
                            }
                            _ => {
                                // 3×2 mature tree: `╭▓╮` canopy above centered `│` trunk.
                                paint_cell(
                                    buf,
                                    sx,
                                    sy,
                                    '│',
                                    pal.tree_trunk,
                                    bg,
                                    Modifier::BOLD,
                                    focus_punch,
                                );
                                if let Some(cy) = y.checked_sub(1) {
                                    let canopy = [
                                        (
                                            x.checked_sub(1),
                                            '╭',
                                            pal.tree_sapling,
                                            Modifier::empty(),
                                        ),
                                        (Some(x), '▓', pal.tree_mature, Modifier::BOLD),
                                        (
                                            x.checked_add(1),
                                            '╮',
                                            pal.tree_sapling,
                                            Modifier::empty(),
                                        ),
                                    ];
                                    for (ox, ch, fg, mods) in canopy {
                                        if let Some(cx) = ox
                                            && can_paint_tree_canopy(sim, cx, cy, canvas)
                                        {
                                            let cbg = if grove.contains(Pos::new(cx, cy)) {
                                                pal.grove_bg
                                            } else {
                                                pal.floor_bg
                                            };
                                            paint_cell(
                                                buf,
                                                canvas.left().saturating_add(cx),
                                                canvas.top().saturating_add(cy),
                                                ch,
                                                fg,
                                                cbg,
                                                mods,
                                                focus_punch,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        let (ch, fg, mods) = match stage {
                            0 => (',', pal.tree_sprout, Modifier::empty()),
                            1 => ('╽', pal.tree_sapling, Modifier::BOLD),
                            _ => ('▓', pal.tree_mature, Modifier::BOLD),
                        };
                        paint_cell(buf, sx, sy, ch, fg, bg, mods, focus_punch);
                    }
                }
                SurfaceTile::Rock { boulder } => {
                    let (ch, fg, mods) = if boulder {
                        ('▓', pal.boulder_fg, Modifier::BOLD)
                    } else {
                        ('▲', pal.rock_fg, Modifier::empty())
                    };
                    paint_cell(buf, sx, sy, ch, fg, pal.floor_bg, mods, focus_punch);
                }
                SurfaceTile::Water => {
                    let wave = if ((sim.world.tick / 4) + u64::from(x) + u64::from(y)) & 1 == 0 {
                        '~'
                    } else {
                        '≈'
                    };
                    paint_cell(
                        buf,
                        sx,
                        sy,
                        wave,
                        pal.water_fg,
                        pal.water_bg,
                        Modifier::empty(),
                        focus_punch,
                    );
                }
                SurfaceTile::Pond { fish } => {
                    let phase = (sim.world.tick / 4).wrapping_add(u64::from(x) * 3 + u64::from(y));
                    let (ch, fg, mods) = if fish && phase.is_multiple_of(9) {
                        let dir_ch = if (phase / 9).is_multiple_of(2) {
                            '»'
                        } else {
                            '«'
                        };
                        (dir_ch, pal.fish_fg, Modifier::BOLD)
                    } else if fish && phase % 9 == 1 {
                        ('◦', pal.pond_fg, Modifier::BOLD)
                    } else {
                        let ripple = if phase & 1 == 0 { '~' } else { '·' };
                        (ripple, pal.pond_fg, Modifier::empty())
                    };
                    paint_cell(buf, sx, sy, ch, fg, pal.pond_bg, mods, focus_punch);
                }
                SurfaceTile::Bush => {
                    paint_cell(
                        buf,
                        sx,
                        sy,
                        'ψ',
                        pal.bush_fg,
                        pal.ground_meadow_bg,
                        Modifier::BOLD,
                        focus_punch,
                    );
                }
                SurfaceTile::Grass => {
                    let ch = match (x.wrapping_mul(3) ^ y.wrapping_mul(5)) % 4 {
                        0 => ',',
                        1 => '\'',
                        2 => '"',
                        _ => ',',
                    };
                    let bg = if grove.contains(Pos::new(x, y)) {
                        pal.grove_bg
                    } else {
                        pal.floor_bg
                    };
                    paint_cell(
                        buf,
                        sx,
                        sy,
                        ch,
                        pal.grass_fg,
                        bg,
                        Modifier::empty(),
                        focus_punch,
                    );
                }
                SurfaceTile::Path => {
                    let ch = match (x.wrapping_mul(5) ^ y.wrapping_mul(3)) % 3 {
                        0 => '.',
                        1 => ':',
                        _ => '.',
                    };
                    paint_cell(
                        buf,
                        sx,
                        sy,
                        ch,
                        pal.path_fg,
                        pal.floor_bg,
                        Modifier::BOLD,
                        focus_punch,
                    );
                }
                SurfaceTile::Bench { part, .. } => {
                    paint_cell(
                        buf,
                        sx,
                        sy,
                        bench_glyph(u16::from(part)),
                        pal.bridge_fg,
                        pal.floor_bg,
                        Modifier::BOLD,
                        focus_punch,
                    );
                }
                SurfaceTile::Bridge { .. } => {
                    let ch = if (x.wrapping_add(y)) & 1 == 0 {
                        '═'
                    } else {
                        '≡'
                    };
                    paint_cell(
                        buf,
                        sx,
                        sy,
                        ch,
                        pal.bridge_fg,
                        pal.water_bg,
                        Modifier::BOLD,
                        focus_punch,
                    );
                }
                SurfaceTile::Flower { species, stage, .. } => {
                    let bg = if cell.ground == GroundTile::Flowerbed {
                        pal.flowerbed_bg
                    } else {
                        pal.ground_meadow_bg
                    };
                    let species_fg = match species {
                        FlowerSpecies::Cosmos => pal.flower_cosmos,
                        FlowerSpecies::Marigold => pal.flower_marigold,
                        FlowerSpecies::Bellflower => pal.flower_bellflower,
                        FlowerSpecies::Daisy => pal.flower_daisy,
                    };
                    let (ch, fg, modifier) = match stage {
                        0 => (',', pal.tree_sapling, Modifier::empty()),
                        1 => (':', species_fg, Modifier::empty()),
                        _ => {
                            let bloom = match species {
                                FlowerSpecies::Cosmos => '*',
                                FlowerSpecies::Marigold => '◊',
                                FlowerSpecies::Bellflower => '▾',
                                FlowerSpecies::Daisy => '+',
                            };
                            (bloom, species_fg, Modifier::BOLD)
                        }
                    };
                    paint_cell(buf, sx, sy, ch, fg, bg, modifier, focus_punch);
                }
                SurfaceTile::Empty | SurfaceTile::MachinePart { .. } => {}
            }
        }
    }
}

/// One cell of a bench seen from the front: `╒══╕`.
const fn bench_glyph(part: u16) -> char {
    match part {
        0 => '╒',
        p if p + 1 == BENCH_WIDTH => '╕',
        _ => '═',
    }
}

/// True iff `(x, y)` is a safe empty/grass floor cell where an overhanging
/// `Spacious` tree canopy can render without clipping headers, Living Space,
/// the `Recent` HUD, machines, belts, or terrain obstacles.
fn can_paint_tree_canopy(sim: &FactorySim, x: u16, y: u16, canvas: Rect) -> bool {
    if y == 0 || y >= canvas.height || x >= canvas.width {
        return false;
    }
    let pos = Pos::new(x, y);
    if sim.world.zones.living.contains(pos) {
        return false;
    }
    if sim.world.zones.hud.is_some_and(|bl| bl.contains(pos)) {
        return false;
    }
    matches!(
        sim.world.cell(pos).map(|c| c.surface),
        Some(SurfaceTile::Empty | SurfaceTile::Grass | SurfaceTile::Bush)
    )
}

/// Isako sitting down, legs out in front of her: reading, staring, or asleep.
fn paint_lazing(
    buf: &mut Buffer,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
    pos: Pos,
    pastime: Pastime,
    tick: u64,
) {
    let asleep = pastime == Pastime::Nap;
    // Asleep, her glasses are off and her head has sunk.
    let face = if asleep {
        ('▖', pal.text)
    } else {
        ('─', pal.visor)
    };
    let lap = if pastime == Pastime::Read {
        // She turns a page now and then.
        let page = if tick % 40 < 2 { '/' } else { '≡' };
        (page, pal.paper)
    } else {
        ('▄', pal.text)
    };
    let mut cells = vec![
        (0, 0, '▛', pal.hair),
        (1, 0, face.0, face.1),
        (0, 1, '▐', pal.text),
        (1, 1, lap.0, lap.1),
    ];
    if asleep {
        // A slow "z", drifting up.
        let z = if (tick / 8).is_multiple_of(2) {
            'z'
        } else {
            'Z'
        };
        cells.push((2, -1, z, pal.chalk));
    }
    for (dx, dy, ch, fg) in cells {
        let x = pos.x + dx;
        let Some(y) = pos.y.checked_add_signed(dy) else {
            continue;
        };
        if y > 0 && y < canvas.height && x < canvas.width {
            paint_cell(
                buf,
                canvas.left().saturating_add(x),
                canvas.top().saturating_add(y),
                ch,
                fg,
                pal.floor_bg,
                Modifier::BOLD,
                focus_punch,
            );
        }
    }
}

fn belt_glyph(sim: &FactorySim, pos: Pos, dir: Dir, tier: u8, tick_phase: bool) -> char {
    let incoming_dir = Dir::ALL.into_iter().find(|&side| {
        let Some(nbr_pos) = pos.step(side, sim.world.width, sim.world.height) else {
            return false;
        };
        let Some(nbr) = sim.world.cell(nbr_pos) else {
            return false;
        };
        matches!(
            nbr.surface,
            SurfaceTile::Belt { dir: nd, .. }
                | SurfaceTile::Splitter { dir: nd, .. }
                | SurfaceTile::Tunnel {
                    dir: nd,
                    role: TunnelRole::Exit,
                    ..
                } if nd == side.opposite() && nd != dir
        )
    });
    if let Some(in_side) = incoming_dir {
        let corner = match (in_side, dir) {
            (Dir::South, Dir::East) | (Dir::East, Dir::South) => Some('╭'),
            (Dir::South, Dir::West) | (Dir::West, Dir::South) => Some('╮'),
            (Dir::North, Dir::East) | (Dir::East, Dir::North) => Some('╰'),
            (Dir::North, Dir::West) | (Dir::West, Dir::North) => Some('╯'),
            _ => None,
        };
        if let Some(c) = corner {
            return c;
        }
    }
    let show_arrow = ((pos.x.wrapping_add(pos.y)) & 1 == 0) == tick_phase;
    if show_arrow {
        match dir {
            Dir::East => '▸',
            Dir::West => '◂',
            Dir::North => '▴',
            Dir::South => '▾',
        }
    } else if tier >= 3 {
        match dir {
            Dir::East | Dir::West => '━',
            Dir::North | Dir::South => '┃',
        }
    } else {
        match dir {
            Dir::East | Dir::West => '─',
            Dir::North | Dir::South => '│',
        }
    }
}

fn paint_ghosts(
    buf: &mut Buffer,
    sim: &FactorySim,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    let scale = sim.grid_scale();
    // Strictly respect progressive 1-tile/tick upstream→downstream reveal order.
    for (pos, ghost) in sim.revealed_ghosts() {
        if pos.y == 0 || pos.y >= canvas.height || pos.x >= canvas.width {
            continue;
        }
        match ghost {
            GhostOp::BuildMachine { kind, .. } | GhostOp::UpgradeMachine { kind } => {
                let is_upgrade = matches!(ghost, GhostOp::UpgradeMachine { .. });
                let ghost_fg = if is_upgrade {
                    pal.compile_flash
                } else {
                    pal.chalk
                };
                let def = sim.catalog.machine(*kind);
                let (mw, mh) = def.effective_size(scale);
                let art_idle = &def.effective_art(scale).idle;
                let has_art_label = art_idle
                    .iter()
                    .any(|row| row.chars().any(|c| c.is_ascii_uppercase()));
                let compact_tag = sim.catalog.item(def.item).code;
                for dy in 0..u16::from(mh) {
                    let gy = pos.y.saturating_add(dy);
                    if gy >= canvas.height {
                        continue;
                    }
                    let art_row = art_idle.get(usize::from(dy));
                    for dx in 0..u16::from(mw) {
                        let gx = pos.x.saturating_add(dx);
                        if gx >= canvas.width {
                            continue;
                        }
                        let art_ch = art_row.and_then(|r| r.chars().nth(usize::from(dx)));
                        let (ch, mods) = if let Some(c) = art_ch
                            && c.is_ascii_uppercase()
                        {
                            (c, Modifier::BOLD)
                        } else if !has_art_label && dy == 0 && dx == u16::from(mw / 2) {
                            (compact_tag, Modifier::BOLD)
                        } else if dy == 0 && dx == 0 {
                            ('┌', Modifier::empty())
                        } else if dy == 0 && dx + 1 == u16::from(mw) {
                            ('┐', Modifier::empty())
                        } else if dy + 1 == u16::from(mh) && dx == 0 {
                            ('└', Modifier::empty())
                        } else if dy + 1 == u16::from(mh) && dx + 1 == u16::from(mw) {
                            ('┘', Modifier::empty())
                        } else if mh >= 3 && (dx == 0 || dx + 1 == u16::from(mw)) {
                            ('│', Modifier::empty())
                        } else {
                            ('░', Modifier::empty())
                        };
                        paint_cell(
                            buf,
                            canvas.left().saturating_add(gx),
                            canvas.top().saturating_add(gy),
                            ch,
                            ghost_fg,
                            pal.floor_bg,
                            if is_upgrade {
                                mods | Modifier::BOLD
                            } else {
                                mods
                            },
                            focus_punch,
                        );
                    }
                }
            }
            GhostOp::BuildBench { .. } => {
                for part in 0..BENCH_WIDTH {
                    if pos.x + part < canvas.width {
                        paint_cell(
                            buf,
                            canvas.left().saturating_add(pos.x + part),
                            canvas.top().saturating_add(pos.y),
                            bench_glyph(part),
                            pal.chalk,
                            pal.floor_bg,
                            Modifier::empty(),
                            focus_punch,
                        );
                    }
                }
            }
            GhostOp::BuildBridge { .. } => {
                paint_cell(
                    buf,
                    canvas.left().saturating_add(pos.x),
                    canvas.top().saturating_add(pos.y),
                    '═',
                    pal.chalk,
                    pal.water_bg,
                    Modifier::BOLD,
                    focus_punch,
                );
            }
            GhostOp::UpgradeBelt { .. } => {
                paint_cell(
                    buf,
                    canvas.left().saturating_add(pos.x),
                    canvas.top().saturating_add(pos.y),
                    '»',
                    pal.compile_flash,
                    pal.floor_bg,
                    Modifier::BOLD,
                    focus_punch,
                );
            }
            GhostOp::BuildBelt { dir, .. } => {
                let ch = match dir {
                    Dir::East => '▸',
                    Dir::West => '◂',
                    Dir::North => '▴',
                    Dir::South => '▾',
                };
                paint_cell(
                    buf,
                    canvas.left().saturating_add(pos.x),
                    canvas.top().saturating_add(pos.y),
                    ch,
                    pal.chalk,
                    pal.floor_bg,
                    Modifier::empty(),
                    focus_punch,
                );
            }
            GhostOp::BuildShaft { .. } => {
                paint_cell(
                    buf,
                    canvas.left().saturating_add(pos.x),
                    canvas.top().saturating_add(pos.y),
                    '·',
                    pal.chalk,
                    pal.floor_bg,
                    Modifier::empty(),
                    focus_punch,
                );
            }
            GhostOp::BuildTunnel { .. } | GhostOp::BuildSplitter { .. } => {
                paint_cell(
                    buf,
                    canvas.left().saturating_add(pos.x),
                    canvas.top().saturating_add(pos.y),
                    '░',
                    pal.chalk,
                    pal.floor_bg,
                    Modifier::empty(),
                    focus_punch,
                );
            }
            GhostOp::DeconstructSurface => {
                paint_cell(
                    buf,
                    canvas.left().saturating_add(pos.x),
                    canvas.top().saturating_add(pos.y),
                    'x',
                    pal.fault,
                    pal.floor_bg,
                    Modifier::empty(),
                    focus_punch,
                );
            }
        }
    }
}

fn paint_machines(
    buf: &mut Buffer,
    sim: &FactorySim,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
    pixel_living_active: bool,
) {
    const FILL_BARS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let scale = sim.grid_scale();
    let living = sim.world.zones.living;
    for m in sim.world.machines.values() {
        let def = sim.catalog.machine(m.kind);
        if pixel_living_active && def.slug == "alcove_workbench" && living.contains(m.pos) {
            continue;
        }
        let item_def = sim.catalog.item(def.item);
        let running = m.active_craft.is_some()
            || matches!(
                def.behavior,
                MachineBehavior::Generator { fueled: false, .. }
            )
            || m.fuel_ticks_left > 0;
        let net_info = sim.world.networks.get(usize::from(m.network_id));
        let net_overstressed = net_info.is_some_and(|n| n.overstressed);
        let rpm_tier = net_info.map_or(1, |n| n.rpm_tier);
        let anim_phase = if rpm_tier >= 2 {
            (sim.world.tick & 1) == 1
        } else {
            ((sim.world.tick / 2) & 1) == 1
        };
        let art = def.effective_art(scale);
        let art_rows = if running && anim_phase {
            &art.active
        } else {
            &art.idle
        };
        let (mw, _) = def.effective_size(scale);
        let badge_x = usize::from(mw / 2);
        let kinetic_port = def.effective_kinetic_port(scale);
        let storage_fill = match def.behavior {
            MachineBehavior::Storage { slots, stack_limit } => {
                let used: u32 = m.inputs.values().copied().sum::<u32>()
                    + m.outputs.values().copied().sum::<u32>();
                let cap: u32 = (u32::from(slots).saturating_mul(stack_limit)).max(1);
                let level = if used == 0 {
                    0usize
                } else {
                    ((u64::from(used) * 8).div_ceil(u64::from(cap)).clamp(1, 8)) as usize
                };
                Some((FILL_BARS[level], used > 0))
            }
            _ => None,
        };
        let fg = match item_def.tier {
            3.. => pal.frame_t3,
            2 => pal.frame_t2,
            _ => pal.frame_t1,
        };

        for (dy, row_str) in art_rows.iter().enumerate() {
            let gy = m.pos.y.saturating_add(dy as u16);
            if gy == 0 || gy >= canvas.height {
                continue;
            }
            for (dx, mut ch) in row_str.chars().enumerate() {
                let gx = m.pos.x.saturating_add(dx as u16);
                if gx >= canvas.width {
                    continue;
                }
                let cell_bg = if living.contains(Pos::new(gx, gy)) {
                    pal.living_bg
                } else {
                    pal.floor_bg
                };
                let mut cell_fg = fg;
                let mut mods = Modifier::empty();
                let is_kinetic_port = kinetic_port
                    .is_some_and(|p| usize::from(p.rel.0) == dx && usize::from(p.rel.1) == dy);
                if let Some((fill_ch, has_items)) = storage_fill
                    && ch == '▆'
                {
                    ch = fill_ch;
                    cell_fg = if has_items { pal.chalk } else { pal.dim };
                    mods = if has_items {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    };
                } else if (m.disabled || net_overstressed) && dy == 0 && dx == badge_x {
                    ch = '!';
                    cell_fg = pal.fault;
                    mods = Modifier::BOLD;
                } else if running && dy == 0 && dx == badge_x {
                    cell_fg = pal.item_color(&item_def.color);
                    mods = Modifier::BOLD;
                } else if is_kinetic_port {
                    cell_fg = if running && !net_overstressed {
                        if rpm_tier >= 3 {
                            pal.frame_t3
                        } else {
                            pal.shaft_live
                        }
                    } else {
                        pal.shaft_idle
                    };
                } else if ch.is_ascii_uppercase() {
                    cell_fg = if running {
                        pal.item_color(&item_def.color)
                    } else {
                        pal.text
                    };
                    mods = Modifier::BOLD;
                }
                paint_cell(
                    buf,
                    canvas.left().saturating_add(gx),
                    canvas.top().saturating_add(gy),
                    ch,
                    cell_fg,
                    cell_bg,
                    mods,
                    focus_punch,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_workers(
    buf: &mut Buffer,
    sim: &FactorySim,
    out: &SimOutput,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
    tick_phase: bool,
    isako_in_chat: bool,
    isako_facing_left: bool,
    pixel_living_active: bool,
) {
    // Paint Mojos first so Isako's upright `▛─` / `─▜` silhouette always draws on top.
    for w in out
        .workers
        .iter()
        .filter(|w| w.kind == WorkerKind::Mojo && !(pixel_living_active && w.in_living))
        .chain(out.workers.iter().filter(|w| {
            w.kind == WorkerKind::Isako && !isako_in_chat && !(pixel_living_active && w.in_living)
        }))
    {
        let bg = if w.in_living {
            if sim.world.living_planks.contains_key(&w.pos) {
                pal.living_plank_bg
            } else {
                pal.living_dirt_bg
            }
        } else {
            pal.floor_bg
        };
        match w.kind {
            WorkerKind::Isako => {
                let x = w.pos.x;
                let y = w.pos.y;
                if w.swimming {
                    // Swimming in the river: Isako's head (`▛─` / `─▜`) bobs
                    // above animated cyan river waves (`~▛─~`).
                    let (left_ch, left_fg, right_ch, right_fg) = if isako_facing_left {
                        ('─', pal.visor, '▜', pal.hair)
                    } else {
                        ('▛', pal.hair, '─', pal.visor)
                    };
                    if y > 0 && y < canvas.height {
                        if x < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x),
                                canvas.top().saturating_add(y),
                                left_ch,
                                left_fg,
                                pal.water_bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                        if x + 1 < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x + 1),
                                canvas.top().saturating_add(y),
                                right_ch,
                                right_fg,
                                pal.water_bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                        let ripple = if tick_phase { '~' } else { '≈' };
                        if let Some(lx) = x.checked_sub(1)
                            && matches!(
                                sim.world.cell(Pos::new(lx, y)).map(|c| c.surface),
                                Some(SurfaceTile::Water)
                            )
                        {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(lx),
                                canvas.top().saturating_add(y),
                                ripple,
                                pal.water_fg,
                                pal.water_bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                        let rx = x.saturating_add(2);
                        if rx < canvas.width
                            && matches!(
                                sim.world.cell(Pos::new(rx, y)).map(|c| c.surface),
                                Some(SurfaceTile::Water)
                            )
                        {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(rx),
                                canvas.top().saturating_add(y),
                                ripple,
                                pal.water_fg,
                                pal.water_bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                    }
                    continue;
                }
                if let Some(water) = w.fishing {
                    // Fishing at the pond: Isako faces the water holding her rod,
                    // with a bobbing float on the adjacent pond tile.
                    let face_left = water.x < w.pos.x;
                    let (left_ch, left_fg, right_ch, right_fg) = if face_left {
                        ('─', pal.visor, '▜', pal.hair)
                    } else {
                        ('▛', pal.hair, '─', pal.visor)
                    };
                    if y > 0 && y < canvas.height {
                        if x < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x),
                                canvas.top().saturating_add(y),
                                left_ch,
                                left_fg,
                                bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                        if x + 1 < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x + 1),
                                canvas.top().saturating_add(y),
                                right_ch,
                                right_fg,
                                bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                    }
                    let foot_y = y.saturating_add(1);
                    if foot_y > 0 && foot_y < canvas.height {
                        let (lfoot, rfoot) = if face_left {
                            ('/', '▐')
                        } else {
                            ('▐', '\\')
                        };
                        if x < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x),
                                canvas.top().saturating_add(foot_y),
                                lfoot,
                                if face_left { pal.bridge_fg } else { pal.text },
                                bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                        if x + 1 < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x + 1),
                                canvas.top().saturating_add(foot_y),
                                rfoot,
                                if face_left { pal.text } else { pal.bridge_fg },
                                bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                    }
                    if water.y > 0 && water.y < canvas.height && water.x < canvas.width {
                        let bob = match (sim.world.tick / 3) % 4 {
                            0 => ('◎', pal.fish_fg),
                            2 => ('o', pal.fault),
                            _ => ('◦', pal.pond_fg),
                        };
                        paint_cell(
                            buf,
                            canvas.left().saturating_add(water.x),
                            canvas.top().saturating_add(water.y),
                            bob.0,
                            bob.1,
                            pal.pond_bg,
                            Modifier::BOLD,
                            focus_punch,
                        );
                    }
                    continue;
                }
                if let Some(pastime) = w.lazing {
                    paint_lazing(
                        buf,
                        canvas,
                        focus_punch,
                        pal,
                        w.pos,
                        pastime,
                        sim.world.tick,
                    );
                    continue;
                }
                // Upright, forward-looking 2×2 token (facing right `▛─` or left `─▜`).
                let x = w.pos.x;
                let y = w.pos.y;
                let foot_y = y.saturating_add(1);
                if isako_facing_left {
                    if y > 0 && y < canvas.height {
                        if x < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x),
                                canvas.top().saturating_add(y),
                                '─',
                                pal.visor,
                                bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                        if x + 1 < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x + 1),
                                canvas.top().saturating_add(y),
                                '▜',
                                pal.hair,
                                bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                    }
                    if foot_y > 0 && foot_y < canvas.height {
                        let front = if w.carrying.is_some() {
                            '─'
                        } else if w.busy {
                            if tick_phase { '+' } else { '<' }
                        } else {
                            '│'
                        };
                        if x < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x),
                                canvas.top().saturating_add(foot_y),
                                front,
                                if w.busy { pal.chalk } else { pal.text },
                                bg,
                                Modifier::empty(),
                                focus_punch,
                            );
                        }
                        if x + 1 < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x + 1),
                                canvas.top().saturating_add(foot_y),
                                '▐',
                                pal.text,
                                bg,
                                Modifier::empty(),
                                focus_punch,
                            );
                        }
                    }
                    // Carried item single-letter code ABOVE her head (or in front of
                    // her lower hand when against row 1) — never against her visor.
                    if let Some(item_id) = w.carrying {
                        let def = sim.catalog.item(item_id);
                        let carry_pos = if y >= 2 && x + 1 < canvas.width {
                            Some((x + 1, y - 1))
                        } else if x >= 1 && foot_y < canvas.height {
                            Some((x - 1, foot_y))
                        } else {
                            None
                        };
                        if let Some((cx, cy)) = carry_pos {
                            let carry_bg = if out.zones.living.contains(Pos::new(cx, cy)) {
                                pal.living_bg
                            } else {
                                bg
                            };
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(cx),
                                canvas.top().saturating_add(cy),
                                def.code,
                                pal.item_color(&def.color),
                                carry_bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                    }
                } else {
                    if y > 0 && y < canvas.height {
                        if x < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x),
                                canvas.top().saturating_add(y),
                                '▛',
                                pal.hair,
                                bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                        if x + 1 < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x + 1),
                                canvas.top().saturating_add(y),
                                '─',
                                pal.visor,
                                bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                    }
                    if foot_y > 0 && foot_y < canvas.height {
                        if x < canvas.width {
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x),
                                canvas.top().saturating_add(foot_y),
                                '▐',
                                pal.text,
                                bg,
                                Modifier::empty(),
                                focus_punch,
                            );
                        }
                        if x + 1 < canvas.width {
                            let front = if w.carrying.is_some() {
                                '─'
                            } else if w.busy {
                                if tick_phase { '+' } else { '>' }
                            } else {
                                '│'
                            };
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(x + 1),
                                canvas.top().saturating_add(foot_y),
                                front,
                                if w.busy { pal.chalk } else { pal.text },
                                bg,
                                Modifier::empty(),
                                focus_punch,
                            );
                        }
                    }
                    // Carried item single-letter code ABOVE her head (or in front of
                    // her lower hand when against row 1) — never against her visor.
                    if let Some(item_id) = w.carrying {
                        let def = sim.catalog.item(item_id);
                        let carry_pos = if y >= 2 && x < canvas.width {
                            Some((x, y - 1))
                        } else if x + 2 < canvas.width && foot_y < canvas.height {
                            Some((x + 2, foot_y))
                        } else {
                            None
                        };
                        if let Some((cx, cy)) = carry_pos {
                            let carry_bg = if out.zones.living.contains(Pos::new(cx, cy)) {
                                pal.living_bg
                            } else {
                                bg
                            };
                            paint_cell(
                                buf,
                                canvas.left().saturating_add(cx),
                                canvas.top().saturating_add(cy),
                                def.code,
                                pal.item_color(&def.color),
                                carry_bg,
                                Modifier::BOLD,
                                focus_punch,
                            );
                        }
                    }
                }
            }
            WorkerKind::Mojo => {
                if w.pos.y > 0 && w.pos.y < canvas.height && w.pos.x < canvas.width {
                    let ch = if w.busy && tick_phase { 'O' } else { 'o' };
                    paint_cell(
                        buf,
                        canvas.left().saturating_add(w.pos.x),
                        canvas.top().saturating_add(w.pos.y),
                        ch,
                        pal.mojo,
                        bg,
                        Modifier::BOLD,
                        focus_punch,
                    );
                    if let Some(item_id) = w.carrying
                        && w.pos.y >= 2
                    {
                        let def = sim.catalog.item(item_id);
                        let cy = w.pos.y.saturating_sub(1);
                        let carry_bg = if out.zones.living.contains(Pos::new(w.pos.x, cy)) {
                            pal.living_bg
                        } else {
                            pal.floor_bg
                        };
                        paint_cell(
                            buf,
                            canvas.left().saturating_add(w.pos.x),
                            canvas.top().saturating_add(cy),
                            def.code,
                            pal.item_color(&def.color),
                            carry_bg,
                            Modifier::BOLD,
                            focus_punch,
                        );
                    }
                }
            }
        }
    }
}

fn paint_fx(
    buf: &mut Buffer,
    out: &SimOutput,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    for ev in &out.fx {
        if ev.pos.y == 0 || ev.pos.y >= canvas.height || ev.pos.x >= canvas.width {
            continue;
        }
        let sx = canvas.left().saturating_add(ev.pos.x);
        let sy = canvas.top().saturating_add(ev.pos.y);
        match ev.kind {
            FxKind::CompileFlash => {
                paint_cell(
                    buf,
                    sx,
                    sy,
                    '▒',
                    pal.compile_flash,
                    pal.floor_bg,
                    Modifier::BOLD,
                    focus_punch,
                );
            }
            FxKind::Strike { .. } => {
                paint_cell(
                    buf,
                    sx,
                    sy,
                    '*',
                    pal.frame_t3,
                    pal.floor_bg,
                    Modifier::BOLD,
                    focus_punch,
                );
            }
            FxKind::MojoBonk => {
                paint_cell(
                    buf,
                    sx,
                    sy,
                    '?',
                    pal.fault,
                    pal.floor_bg,
                    Modifier::BOLD,
                    focus_punch,
                );
            }
            FxKind::PodLand { .. } => {
                paint_cell(
                    buf,
                    sx,
                    sy,
                    '+',
                    pal.chalk,
                    pal.floor_bg,
                    Modifier::BOLD,
                    focus_punch,
                );
            }
            FxKind::TradeParcel { incoming, ref text } => {
                let fg = if incoming { pal.chalk } else { pal.frame_t3 };
                let label = format!(" {text} ");
                let len = label.chars().count() as u16;
                let start_x = canvas
                    .right()
                    .saturating_sub(len)
                    .max(canvas.left().saturating_add(1));
                paint_str(
                    buf,
                    start_x,
                    sy,
                    canvas.right(),
                    &label,
                    fg,
                    pal.header_bg,
                    Modifier::BOLD,
                    focus_punch,
                );
            }
            FxKind::Bark { .. } => {}
        }
    }
}

fn paint_header(
    buf: &mut Buffer,
    sim: &FactorySim,
    out: &SimOutput,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    let t = &out.telemetry;
    let s = sim.stock_summary();
    let wood_total = s.wood.saturating_add(s.planks);
    let prov = s
        .active_provision
        .as_deref()
        .map(|name| format!(" [{name}]"))
        .unwrap_or_default();
    let stock_seg = if canvas.width >= 60 {
        let tree_seg = if s.trees > 0 {
            format!(" T:{}", s.trees)
        } else {
            String::new()
        };
        format!(
            "W:{wood_total} L:{} {}c{tree_seg}{prov}",
            s.leather, s.credits
        )
    } else {
        format!("W:{wood_total} {}c", s.credits)
    };
    let status = if t.any_overstressed {
        format!(
            " Isako's Workshop | T{} | ! OVERSTRESS {}/{} SU | {stock_seg} | {} ",
            t.room_tier, t.total_demand_su, t.total_supply_su, t.goal
        )
    } else if let Some(bps) = t.escrow_bps
        && !t.goal.contains('%')
    {
        format!(
            " Isako's Workshop | T{} | SU {}/{} | {stock_seg} | {} {}% ",
            t.room_tier,
            t.total_demand_su,
            t.total_supply_su,
            t.goal,
            bps / 100
        )
    } else {
        format!(
            " Isako's Workshop | T{} | SU {}/{} | {stock_seg} | {} ",
            t.room_tier, t.total_demand_su, t.total_supply_su, t.goal
        )
    };
    let max_chars = usize::from(canvas.width);
    let display = if status.chars().count() > max_chars && max_chars >= 2 {
        let mut clipped: String = status.chars().take(max_chars - 1).collect();
        clipped.push('…');
        clipped
    } else {
        status
    };
    let fg = if t.any_overstressed {
        pal.fault
    } else {
        pal.text
    };
    paint_str(
        buf,
        canvas.left(),
        canvas.top(),
        canvas.right(),
        &display,
        fg,
        pal.header_bg,
        Modifier::BOLD,
        focus_punch,
    );
}

fn paint_bark_at(
    buf: &mut Buffer,
    bark: &str,
    y: u16,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    if canvas.height < 4 || y <= canvas.top() || y >= canvas.bottom() {
        return;
    }
    let raw = format!(" > isako: {bark} ");
    let max_chars = usize::from(canvas.width);
    let line = if raw.chars().count() > max_chars && max_chars >= 2 {
        let mut clipped: String = raw.chars().take(max_chars - 1).collect();
        clipped.push('…');
        clipped
    } else {
        raw
    };
    for x in canvas.left()..canvas.right() {
        paint_cell(
            buf,
            x,
            y,
            ' ',
            pal.dim,
            pal.header_bg,
            Modifier::empty(),
            focus_punch,
        );
    }
    paint_str(
        buf,
        canvas.left(),
        y,
        canvas.right(),
        &line,
        pal.chalk,
        pal.header_bg,
        Modifier::BOLD,
        focus_punch,
    );
}

fn paint_action_chain_at(
    buf: &mut Buffer,
    action_chain: &str,
    y: u16,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    if canvas.height < 5 || y <= canvas.top() || y >= canvas.bottom() || action_chain.is_empty() {
        return;
    }
    let raw = format!("  Action: {action_chain} ");
    let max_chars = usize::from(canvas.width);
    let line = if raw.chars().count() > max_chars && max_chars >= 2 {
        let mut clipped: String = raw.chars().take(max_chars - 1).collect();
        clipped.push('…');
        clipped
    } else {
        raw
    };
    for x in canvas.left()..canvas.right() {
        paint_cell(
            buf,
            x,
            y,
            ' ',
            pal.action_dim,
            pal.header_bg,
            Modifier::empty(),
            focus_punch,
        );
    }
    paint_str(
        buf,
        canvas.left(),
        y,
        canvas.right(),
        &line,
        pal.action_dim,
        pal.header_bg,
        Modifier::empty(),
        focus_punch,
    );
}

fn paint_slipstream_comms(
    buf: &mut Buffer,
    comms: &[CommsEntry],
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    let max_body = if canvas.height >= 28 { 2 } else { 1 };
    let body_lines = comms.len().min(max_body);
    if body_lines == 0 {
        return;
    }
    let footer_h = (body_lines + 1) as u16;
    let y_hdr = canvas.bottom().saturating_sub(footer_h);

    // Header separator bar: `─[ Slipstream Comms ]───────`
    for x in canvas.left()..canvas.right() {
        paint_cell(
            buf,
            x,
            y_hdr,
            '─',
            pal.frame_t1,
            pal.header_bg,
            Modifier::empty(),
            focus_punch,
        );
    }
    paint_str(
        buf,
        canvas.left().saturating_add(1),
        y_hdr,
        canvas.right(),
        "[ Slipstream Comms ]",
        pal.chalk,
        pal.header_bg,
        Modifier::BOLD,
        focus_punch,
    );

    let start = comms.len().saturating_sub(body_lines);
    for (idx, entry) in comms[start..].iter().enumerate() {
        let y = y_hdr.saturating_add(1 + idx as u16);
        for x in canvas.left()..canvas.right() {
            paint_cell(
                buf,
                x,
                y,
                ' ',
                pal.dim,
                pal.header_bg,
                Modifier::empty(),
                focus_punch,
            );
        }
        let prefix = format!(" {}.isako: ", entry.speaker_user);
        let prefix_fg = crate::ui::theme::user_style(&entry.speaker_user)
            .fg
            .unwrap_or(pal.chalk);
        paint_str(
            buf,
            canvas.left(),
            y,
            canvas.right(),
            &prefix,
            prefix_fg,
            pal.header_bg,
            Modifier::BOLD,
            focus_punch,
        );
        let prefix_len = prefix.chars().count() as u16;
        let msg_x = canvas.left().saturating_add(prefix_len);
        if msg_x >= canvas.right() {
            continue;
        }
        let avail = usize::from(canvas.right().saturating_sub(msg_x));
        let msg = if entry.text.chars().count() > avail && avail >= 2 {
            let mut clipped: String = entry.text.chars().take(avail - 1).collect();
            clipped.push('…');
            clipped
        } else {
            entry.text.clone()
        };
        paint_str(
            buf,
            msg_x,
            y,
            canvas.right(),
            &msg,
            pal.text,
            pal.header_bg,
            Modifier::empty(),
            focus_punch,
        );
    }
}

/// Bottom-right HUD column: `Recent`, with `Inventory` directly above it when the
/// workshop has reserved space for it.
fn paint_hud_column(
    buf: &mut Buffer,
    sim: &FactorySim,
    out: &SimOutput,
    footer_h: u16,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    use crate::factory::world::{
        DEFAULT_BUILD_LOG_FOOTER_H, INVENTORY_H, Rect as Zone, compute_build_log_rect,
    };
    // `Recent` sits at the foot of `zones.hud`, lifted further only when
    // `[ Slipstream Comms ]` adds extra footer rows. If that lift would push
    // `Inventory` out of the reserved floor, `Recent` gets shorter instead.
    let Some(mut recent) = compute_build_log_rect(
        canvas.width,
        canvas.height,
        footer_h.max(DEFAULT_BUILD_LOG_FOOTER_H),
    ) else {
        return;
    };
    if let Some(hud) = out.zones.hud
        && (hud.x, hud.w) == (recent.x, recent.w)
        && hud.h >= recent.h + INVENTORY_H
    {
        let bottom = recent.bottom();
        recent.y = recent.y.max(hud.y + INVENTORY_H);
        recent.h = bottom.saturating_sub(recent.y);
        let zone = Zone::new(hud.x, recent.y - INVENTORY_H, hud.w, INVENTORY_H);
        paint_inventory(buf, sim, zone, canvas, focus_punch, pal);
    }
    paint_build_log(buf, sim, recent, canvas, focus_punch, pal);
}

/// What Isako is carrying: `o Iron Ore 14`, a row for each kind.
fn paint_inventory(
    buf: &mut Buffer,
    sim: &FactorySim,
    zone: crate::factory::world::Rect,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    let Some(isako) = sim.brain.workers.first() else {
        return;
    };
    let title = format!(
        " Inventory {}/{} ",
        isako.carried_total(&sim.catalog),
        crate::factory::brain::POCKET_ITEMS
    );
    paint_hud_box(buf, zone, &title, canvas, focus_punch, pal);

    let x0 = canvas.left().saturating_add(zone.x + 1);
    let max_x = canvas.left().saturating_add(zone.right().saturating_sub(1));
    let top = canvas.top().saturating_add(zone.y + 1);
    let rows = usize::from(zone.h.saturating_sub(2));
    let inner_w = usize::from(zone.w.saturating_sub(2));
    let mut put = |x: u16, y: u16, text: &str, fg: Color| {
        paint_str(
            buf,
            x,
            y,
            max_x,
            text,
            fg,
            pal.header_bg,
            Modifier::empty(),
            focus_punch,
        );
        x.saturating_add(text.chars().count() as u16)
    };
    if isako.carried_total(&sim.catalog) == 0 {
        put(x0, top, " (empty)", pal.dim);
    }
    for (y, (item, qty)) in (top..).zip(isako.pockets(&sim.catalog).take(rows)) {
        let def = sim.catalog.item(item);
        let count = format!(" {qty}");
        // The count always shows in full; a long name gives way.
        let name_w = inner_w.saturating_sub(2 + count.len());
        let name = if def.name.chars().count() > name_w {
            let mut clipped: String = def.name.chars().take(name_w.saturating_sub(1)).collect();
            clipped.push('…');
            clipped
        } else {
            def.name.clone()
        };
        let x = put(
            x0,
            y,
            &format!("{} ", def.glyph),
            pal.item_color(&def.color),
        );
        let x = put(x, y, &name, pal.dim);
        put(x, y, &count, pal.text);
    }
}

/// Empty bordered HUD box with `title` set into its top edge.
fn paint_hud_box(
    buf: &mut Buffer,
    zone: crate::factory::world::Rect,
    title: &str,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    let rx = zone.right().saturating_sub(1);
    let by = zone.bottom().saturating_sub(1);
    for y in zone.y..zone.bottom() {
        for x in zone.x..zone.right() {
            let (ch, fg) = if x == zone.x && y == zone.y {
                ('┌', pal.frame_t1)
            } else if x == rx && y == zone.y {
                ('┐', pal.frame_t1)
            } else if x == zone.x && y == by {
                ('└', pal.frame_t1)
            } else if x == rx && y == by {
                ('┘', pal.frame_t1)
            } else if y == zone.y || y == by {
                ('─', pal.frame_t1)
            } else if x == zone.x || x == rx {
                ('│', pal.frame_t1)
            } else {
                (' ', pal.dim)
            };
            paint_cell(
                buf,
                canvas.left().saturating_add(x),
                canvas.top().saturating_add(y),
                ch,
                fg,
                pal.header_bg,
                Modifier::empty(),
                focus_punch,
            );
        }
    }

    // Header title embedded in top border: `┌─ Title ───┐`
    paint_str(
        buf,
        canvas.left().saturating_add(zone.x + 2),
        canvas.top().saturating_add(zone.y),
        canvas.left().saturating_add(rx),
        title,
        pal.chalk,
        pal.header_bg,
        Modifier::BOLD,
        focus_punch,
    );
}

fn paint_build_log(
    buf: &mut Buffer,
    sim: &FactorySim,
    zone: crate::factory::world::Rect,
    canvas: Rect,
    focus_punch: Option<Rect>,
    pal: &Palette,
) {
    paint_hud_box(buf, zone, " Recent ", canvas, focus_punch, pal);

    let rx = zone.right().saturating_sub(1);
    let inner_x = canvas.left().saturating_add(zone.x + 1);
    let inner_max_x = canvas.left().saturating_add(rx);
    let inner_w = usize::from(zone.w.saturating_sub(2));
    let inner_rows = usize::from(zone.h.saturating_sub(2));
    if inner_w < 4 || inner_rows == 0 {
        return;
    }

    let builds = sim.recent_builds();
    if builds.is_empty() {
        let placeholder = " (awaiting build)";
        let display: String = placeholder.chars().take(inner_w).collect();
        paint_str(
            buf,
            inner_x,
            canvas.top().saturating_add(zone.y + 1),
            inner_max_x,
            &display,
            pal.dim,
            pal.header_bg,
            Modifier::empty(),
            focus_punch,
        );
        return;
    }

    // Show newest constructions first at eye level inside the box.
    for (row_idx, entry) in builds.iter().rev().take(inner_rows).enumerate() {
        let raw = if entry.count > 1 {
            format!("+ {} ×{}", entry.name, entry.count)
        } else {
            format!("+ {}", entry.name)
        };
        let display = if raw.chars().count() > inner_w && inner_w >= 2 {
            let mut clipped: String = raw.chars().take(inner_w - 1).collect();
            clipped.push('…');
            clipped
        } else {
            raw
        };
        let fg = if row_idx == 0 { pal.text } else { pal.dim };
        paint_str(
            buf,
            inner_x,
            canvas.top().saturating_add(zone.y + 1 + row_idx as u16),
            inner_max_x,
            &display,
            fg,
            pal.header_bg,
            if row_idx == 0 {
                Modifier::BOLD
            } else {
                Modifier::empty()
            },
            focus_punch,
        );
    }
}

/// Word-wrap a tooltip body line to at most `max_w` terminal columns (single-width chars).
fn wrap_tooltip_line(line: &str, max_w: usize) -> Vec<String> {
    if max_w == 0 {
        return Vec::new();
    }
    if line.chars().count() <= max_w {
        return vec![line.to_string()];
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut cur_len = 0usize;
    for word in line.split_whitespace() {
        let wlen = word.chars().count();
        if cur_len == 0 {
            if wlen <= max_w {
                current.push_str(word);
                cur_len = wlen;
            } else {
                // Hard-break an overly long token.
                for ch in word.chars() {
                    if cur_len >= max_w {
                        out.push(std::mem::take(&mut current));
                        cur_len = 0;
                    }
                    current.push(ch);
                    cur_len += 1;
                }
            }
        } else if cur_len + 1 + wlen <= max_w {
            current.push(' ');
            current.push_str(word);
            cur_len += 1 + wlen;
        } else {
            out.push(std::mem::take(&mut current));
            if wlen <= max_w {
                current.push_str(word);
                cur_len = wlen;
            } else {
                cur_len = 0;
                for ch in word.chars() {
                    if cur_len >= max_w {
                        out.push(std::mem::take(&mut current));
                        cur_len = 0;
                    }
                    current.push(ch);
                    cur_len += 1;
                }
            }
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Semantic accent color for a tooltip badge (`CRAFTING`, `STARVED`, etc.).
fn tooltip_badge_color(badge: &str, pal: &Palette) -> Color {
    match badge {
        "STARVED" | "NO POWER" | "OVERSTRESSED" | "COLD" | "OUTPUT FULL" | "STALLED" => pal.fault,
        "CRAFTING" | "RUNNING" | "MINING" | "MATURE" | "ONLINE" | "PLANKED" | "SHADED" => {
            pal.tree_mature
        }
        _ => pal.tooltip_badge,
    }
}

/// Paint a rounded floating inspection card for the hovered workshop cell.
///
/// Placement avoids the hovered anchor cell, any focused `focus_punch` pane,
/// the top header and bottom footers, and — when `pixel_living_active` is true —
/// the entire Living Space Kitty/iTerm2 pixel rect so inline graphics are never
/// overwritten or sheared.
#[allow(clippy::too_many_arguments)]
fn paint_tooltip(
    buf: &mut Buffer,
    card: &super::inspect::InspectCard,
    canvas: Rect,
    living_zone: crate::factory::world::Rect,
    focus_punch: Option<Rect>,
    footer_h: u16,
    pixel_living_active: bool,
    pal: &Palette,
) {
    let avail_top = canvas.top().saturating_add(1);
    let avail_bottom = canvas.bottom().saturating_sub(footer_h);
    let avail_h = avail_bottom.saturating_sub(avail_top);
    if canvas.width < 14 || avail_h < 3 {
        return;
    }
    let safe = Rect::new(canvas.left(), avail_top, canvas.width, avail_h);

    let max_inner_w = usize::from(canvas.width.saturating_sub(4)).clamp(10, 44);
    let max_body_lines = usize::from(avail_h.saturating_sub(2)).min(10);
    if max_body_lines == 0 {
        return;
    }

    let mut wrapped: Vec<String> = Vec::new();
    let mut truncated = false;
    for raw in &card.lines {
        for part in wrap_tooltip_line(raw, max_inner_w) {
            if wrapped.len() < max_body_lines {
                wrapped.push(part);
            } else {
                truncated = true;
                break;
            }
        }
        if truncated {
            break;
        }
    }
    if truncated && let Some(last) = wrapped.last_mut() {
        let mut s: String = last.chars().take(max_inner_w.saturating_sub(1)).collect();
        s.push('…');
        *last = s;
    }

    let title_chars = card.title.chars().count();
    let badge_chars = card.badge.as_ref().map_or(0, |b| b.chars().count() + 3);
    let header_min = title_chars + badge_chars + 1;
    let body_max = wrapped.iter().map(|s| s.chars().count()).max().unwrap_or(0);
    let inner_w = body_max.max(header_min).clamp(14, max_inner_w);
    let box_w = ((inner_w + 4) as u16).min(safe.width);
    let box_h = ((wrapped.len() + 2) as u16).min(safe.height);
    if box_w < 8 || box_h < 3 {
        return;
    }

    // Screen-space Living Space rect (protected whenever pixel graphics are live).
    let living_screen =
        if pixel_living_active && living_zone.x < canvas.width && living_zone.y < canvas.height {
            Some(Rect::new(
                canvas.left().saturating_add(living_zone.x),
                canvas.top().saturating_add(living_zone.y),
                living_zone
                    .w
                    .min(canvas.width.saturating_sub(living_zone.x)),
                living_zone
                    .h
                    .min(canvas.height.saturating_sub(living_zone.y)),
            ))
        } else {
            None
        };

    let fits = |x: u16, y: u16| -> Option<Rect> {
        if x < safe.left()
            || y < safe.top()
            || x.saturating_add(box_w) > safe.right()
            || y.saturating_add(box_h) > safe.bottom()
        {
            return None;
        }
        let r = Rect::new(x, y, box_w, box_h);
        if let Some(fp) = focus_punch
            && super::living_gfx::rects_intersect(r, fp)
        {
            return None;
        }
        if let Some(ls) = living_screen
            && super::living_gfx::rects_intersect(r, ls)
        {
            return None;
        }
        Some(r)
    };

    let clamp_x = |x: u16| -> u16 {
        let max_x = safe.right().saturating_sub(box_w);
        x.clamp(safe.left(), max_x)
    };
    let clamp_y = |y: u16| -> u16 {
        let max_y = safe.bottom().saturating_sub(box_h);
        y.clamp(safe.top(), max_y)
    };

    let (ax, ay) = card.anchor;
    let mut chosen: Option<Rect> = None;

    if card.in_living
        && let Some(ls) = living_screen
    {
        // Hovering inside the Kitty pixel Living Space: dock cleanly outside it.
        let candidates = [
            // Directly below the Living Space, aligned near cursor X.
            (clamp_x(ax.saturating_sub(2)), ls.bottom()),
            // Directly below, flush with Living Space left/right edges.
            (clamp_x(ls.left()), ls.bottom()),
            (clamp_x(ls.right().saturating_sub(box_w)), ls.bottom()),
            // Directly to the left of the Living Space, aligned near cursor Y.
            (
                ls.left().saturating_sub(box_w.saturating_add(1)),
                clamp_y(ay.saturating_sub(box_h / 2)),
            ),
            // Directly to the right of the Living Space.
            (
                ls.right().saturating_add(1),
                clamp_y(ay.saturating_sub(box_h / 2)),
            ),
            // Bottom-left / bottom-right fallback inside safe.
            (safe.left(), safe.bottom().saturating_sub(box_h)),
            (
                safe.right().saturating_sub(box_w),
                safe.bottom().saturating_sub(box_h),
            ),
        ];
        for (cx, cy) in candidates {
            if let Some(r) = fits(cx, cy) {
                chosen = Some(r);
                break;
            }
        }
    } else {
        let right_x = ax.saturating_add(2);
        let left_x = ax.saturating_sub(box_w.saturating_add(1));
        let below_y = ay.saturating_add(1);
        let above_y = ay.saturating_sub(box_h);
        let mid_y = clamp_y(ay.saturating_sub(box_h / 2));

        let candidates = [
            // Natural cursor-adjacent quadrants (never covering anchor cell).
            (right_x, below_y),
            (left_x, below_y),
            (right_x, above_y),
            (left_x, above_y),
            (right_x, mid_y),
            (left_x, mid_y),
            // Clamped horizontally while staying strictly below/above anchor row.
            (clamp_x(right_x), below_y),
            (clamp_x(left_x), below_y),
            (clamp_x(right_x), above_y),
            (clamp_x(left_x), above_y),
            // Opposite corners of safe area as last clean fallback.
            (safe.left(), safe.bottom().saturating_sub(box_h)),
            (safe.left(), safe.top()),
            (
                safe.right().saturating_sub(box_w),
                safe.bottom().saturating_sub(box_h),
            ),
        ];
        for (cx, cy) in candidates {
            if let Some(r) = fits(cx, cy) {
                chosen = Some(r);
                break;
            }
        }
    }

    // If pixel Living Space is active and no non-overlapping spot exists on a tiny
    // viewport, skip painting rather than corrupting inline Kitty image cells.
    let rect = match chosen {
        Some(r) => r,
        None if pixel_living_active => return,
        None => Rect::new(
            clamp_x(ax.saturating_add(2)),
            clamp_y(ay.saturating_add(1)),
            box_w,
            box_h,
        ),
    };

    let rx = rect.right().saturating_sub(1);
    let by = rect.bottom().saturating_sub(1);

    // Paint background fill + rounded border (`╭─╮│╰─╯`).
    for y in rect.top()..rect.bottom() {
        for x in rect.left()..rect.right() {
            let ch = if y == rect.top() && x == rect.left() {
                '╭'
            } else if y == rect.top() && x == rx {
                '╮'
            } else if y == by && x == rect.left() {
                '╰'
            } else if y == by && x == rx {
                '╯'
            } else if y == rect.top() || y == by {
                '─'
            } else if x == rect.left() || x == rx {
                '│'
            } else {
                ' '
            };
            paint_cell(
                buf,
                x,
                y,
                ch,
                pal.tooltip_border,
                pal.tooltip_bg,
                Modifier::empty(),
                focus_punch,
            );
        }
    }

    // Title embedded in the top border: `╭─ Title ── BADGE ─╮`
    let badge_reserve = card
        .badge
        .as_ref()
        .map_or(0u16, |b| (b.chars().count() as u16).saturating_add(3));
    let title_start = rect.left().saturating_add(2);
    let title_max_x = rx.saturating_sub(badge_reserve.saturating_add(1));
    let title_label = format!(" {} ", card.title);
    paint_str(
        buf,
        title_start,
        rect.top(),
        title_max_x,
        &title_label,
        pal.chalk,
        pal.tooltip_bg,
        Modifier::BOLD,
        focus_punch,
    );

    if let Some(badge) = &card.badge {
        let badge_label = format!(" {badge} ");
        let blen = badge_label.chars().count() as u16;
        let bx = rx.saturating_sub(blen.saturating_add(1));
        if bx > title_start.saturating_add(2) {
            paint_str(
                buf,
                bx,
                rect.top(),
                rx,
                &badge_label,
                tooltip_badge_color(badge, pal),
                pal.tooltip_bg,
                Modifier::BOLD,
                focus_punch,
            );
        }
    }

    // Body lines with subtle styling for flavor quotes (`"..."`).
    let body_x = rect.left().saturating_add(2);
    let body_max_x = rx.saturating_sub(1);
    for (idx, line) in wrapped.iter().enumerate() {
        let y = rect.top().saturating_add(1 + idx as u16);
        if y >= by {
            break;
        }
        let is_quote = line.starts_with('"') || line.ends_with('"');
        let (fg, mods) = if is_quote {
            (pal.paper, Modifier::ITALIC)
        } else {
            (pal.text, Modifier::empty())
        };
        paint_str(
            buf,
            body_x,
            y,
            body_max_x,
            line,
            fg,
            pal.tooltip_bg,
            mods,
            focus_punch,
        );
    }
}
