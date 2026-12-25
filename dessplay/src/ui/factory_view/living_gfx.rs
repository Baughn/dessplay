//! Single-canvas opaque `easel` Living Space compositor for Houseguest v2.
//!
//! Embeds pre-exported chibi sticker PNGs (`sprites/*.png`, ~65 KiB total) via
//! `include_bytes!`, decodes them once into a static `OnceLock<SpriteAtlas>`
//! (`< 0.5 MiB` decoded RGBA RAM, zero `resvg`), and composites the Living
//! Space interior onto ONE opaque `#1e2127` canvas stored in ONE cached
//! `ratatui_image::protocol::Protocol` slot.
//!
//! Only activates on `TrueColor` terminals advertising `Kitty` or `Iterm2`
//! graphics (never `Sixel`, `Halfblocks`, `Limited`, `tmux`, or SSH), and is
//! hard-suppressed whenever any modal/overlay is open or `focus_punch`
//! intersects the Living Space rectangle.

use std::path::Path;
use std::sync::OnceLock;

use image::imageops::{FilterType, flip_horizontal, overlay, resize};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::{Image, Resize};
use tuirealm::ratatui::buffer::Buffer;
use tuirealm::ratatui::layout::{Rect, Size};
use tuirealm::ratatui::widgets::Widget;

use crate::factory::brain::WorkerKind;
use crate::factory::catalog::LivingSlot;
use crate::factory::{FactorySim, LivingPose, SimOutput};

/// Static decoded RGBA sprite atlas (`< 0.5 MiB` total RAM, decoded once).
struct SpriteAtlas {
    isako_stand: RgbaImage,
    isako_walk1: RgbaImage,
    isako_walk2: RgbaImage,
    isako_desk: RgbaImage,
    isako_sofa: RgbaImage,
    isako_visor: RgbaImage,
    mojo_bounce: RgbaImage,
    mojo_treat: RgbaImage,
    mojo_sleep: RgbaImage,
    alcove_workbench: RgbaImage,
    crate_planning_table: RgbaImage,
    iron_drafting_desk: RgbaImage,
    triple_crt_rack: RgbaImage,
    bedroll_pallet: RgbaImage,
    camp_cot: RgbaImage,
    sage_sofa_futon: RgbaImage,
    coal_oil_lamp: RgbaImage,
    amber_work_lamp: RgbaImage,
    electric_strip_light: RgbaImage,
    corner_provision_stack: RgbaImage,
    brass_kettle_bar: RgbaImage,
    mini_fridge: RgbaImage,
    chalk_wallboard: RgbaImage,
    plank_bookshelf: RgbaImage,
    pointless_bookshelf: RgbaImage,
    relay_globe: RgbaImage,
    handheld_monitor: RgbaImage,
    retro_crt_tv_a: RgbaImage,
    retro_crt_tv_b: RgbaImage,
    folded_rag: RgbaImage,
    mojo_basket: RgbaImage,
    mojo_cushion: RgbaImage,
}

fn decode_png(bytes: &[u8]) -> RgbaImage {
    match image::load_from_memory_with_format(bytes, ImageFormat::Png) {
        Ok(img) => img.to_rgba8(),
        Err(error) => {
            tracing::error!(%error, "decoding embedded factory living sprite PNG");
            RgbaImage::new(1, 1)
        }
    }
}

static ATLAS: OnceLock<SpriteAtlas> = OnceLock::new();

fn atlas() -> &'static SpriteAtlas {
    ATLAS.get_or_init(|| SpriteAtlas {
        isako_stand: decode_png(include_bytes!("sprites/isako_stand.png")),
        isako_walk1: decode_png(include_bytes!("sprites/isako_walk1.png")),
        isako_walk2: decode_png(include_bytes!("sprites/isako_walk2.png")),
        isako_desk: decode_png(include_bytes!("sprites/isako_desk.png")),
        isako_sofa: decode_png(include_bytes!("sprites/isako_sofa.png")),
        isako_visor: decode_png(include_bytes!("sprites/isako_visor.png")),
        mojo_bounce: decode_png(include_bytes!("sprites/mojo_bounce.png")),
        mojo_treat: decode_png(include_bytes!("sprites/mojo_treat.png")),
        mojo_sleep: decode_png(include_bytes!("sprites/mojo_sleep.png")),
        alcove_workbench: decode_png(include_bytes!("sprites/alcove_workbench.png")),
        crate_planning_table: decode_png(include_bytes!("sprites/crate_planning_table.png")),
        iron_drafting_desk: decode_png(include_bytes!("sprites/iron_drafting_desk.png")),
        triple_crt_rack: decode_png(include_bytes!("sprites/triple_crt_rack.png")),
        bedroll_pallet: decode_png(include_bytes!("sprites/bedroll_pallet.png")),
        camp_cot: decode_png(include_bytes!("sprites/camp_cot.png")),
        sage_sofa_futon: decode_png(include_bytes!("sprites/sage_sofa_futon.png")),
        coal_oil_lamp: decode_png(include_bytes!("sprites/coal_oil_lamp.png")),
        amber_work_lamp: decode_png(include_bytes!("sprites/amber_work_lamp.png")),
        electric_strip_light: decode_png(include_bytes!("sprites/electric_strip_light.png")),
        corner_provision_stack: decode_png(include_bytes!("sprites/corner_provision_stack.png")),
        brass_kettle_bar: decode_png(include_bytes!("sprites/brass_kettle_bar.png")),
        mini_fridge: decode_png(include_bytes!("sprites/mini_fridge.png")),
        chalk_wallboard: decode_png(include_bytes!("sprites/chalk_wallboard.png")),
        plank_bookshelf: decode_png(include_bytes!("sprites/plank_bookshelf.png")),
        pointless_bookshelf: decode_png(include_bytes!("sprites/pointless_bookshelf.png")),
        relay_globe: decode_png(include_bytes!("sprites/relay_globe.png")),
        handheld_monitor: decode_png(include_bytes!("sprites/handheld_monitor.png")),
        retro_crt_tv_a: decode_png(include_bytes!("sprites/retro_crt_tv_a.png")),
        retro_crt_tv_b: decode_png(include_bytes!("sprites/retro_crt_tv_b.png")),
        folded_rag: decode_png(include_bytes!("sprites/folded_rag.png")),
        mojo_basket: decode_png(include_bytes!("sprites/mojo_basket.png")),
        mojo_cushion: decode_png(include_bytes!("sprites/mojo_cushion.png")),
    })
}

impl SpriteAtlas {
    fn isako(&self, pose: LivingPose) -> &RgbaImage {
        match pose {
            LivingPose::Walk1 => &self.isako_walk1,
            LivingPose::Walk2 => &self.isako_walk2,
            LivingPose::Desk => &self.isako_desk,
            LivingPose::Sofa => &self.isako_sofa,
            LivingPose::Visor => &self.isako_visor,
            _ => &self.isako_stand,
        }
    }

    fn mojo(&self, pose: LivingPose) -> &RgbaImage {
        match pose {
            LivingPose::MojoTreat => &self.mojo_treat,
            LivingPose::MojoSleep => &self.mojo_sleep,
            _ => &self.mojo_bounce,
        }
    }

    fn prop(&self, slug: &str, tv_frame: u8) -> Option<&RgbaImage> {
        Some(match slug {
            "alcove_workbench" => &self.alcove_workbench,
            "crate_planning_table" => &self.crate_planning_table,
            "iron_drafting_desk" => &self.iron_drafting_desk,
            "triple_crt_rack" => &self.triple_crt_rack,
            "bedroll_pallet" => &self.bedroll_pallet,
            "camp_cot" => &self.camp_cot,
            "sage_sofa_futon" => &self.sage_sofa_futon,
            "coal_oil_lamp" => &self.coal_oil_lamp,
            "amber_work_lamp" => &self.amber_work_lamp,
            "electric_strip_light" => &self.electric_strip_light,
            "corner_provision_stack" => &self.corner_provision_stack,
            "brass_kettle_bar" => &self.brass_kettle_bar,
            "mini_fridge" => &self.mini_fridge,
            "chalk_wallboard" => &self.chalk_wallboard,
            "plank_bookshelf" => &self.plank_bookshelf,
            "pointless_bookshelf" => &self.pointless_bookshelf,
            "relay_globe" => &self.relay_globe,
            "handheld_monitor" => &self.handheld_monitor,
            "retro_crt_tv" => {
                if (tv_frame & 1) == 1 {
                    &self.retro_crt_tv_b
                } else {
                    &self.retro_crt_tv_a
                }
            }
            "folded_rag" => &self.folded_rag,
            "mojo_basket" => &self.mojo_basket,
            "mojo_cushion" => &self.mojo_cushion,
            _ => return None,
        })
    }
}

/// Complete cache key for the single Living Space protocol image. When equal
/// across frames (e.g. while Isako & Mojos are working on the factory floor),
/// zero compositing or Kitty encoding occurs (`0 Hz`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LivingCanvasKey {
    pub room_tier: u8,
    pub props: Vec<(LivingSlot, String)>,
    /// Books to be seen on a plank shelf.
    pub books: u8,
    pub has_workbench: bool,
    pub isako: Option<(LivingPose, u8, u8)>,
    pub isako_facing_left: bool,
    pub mojos: Vec<(LivingPose, u8, u8)>,
    pub mojo_bounce_phase: bool,
    pub tv_frame: u8,
    pub cols: u16,
    pub rows: u16,
    pub cell_w: u16,
    pub cell_h: u16,
}

impl LivingCanvasKey {
    /// Build a cache key from the current frame's simulation output and pixel target.
    pub(crate) fn from_sim(
        sim: &FactorySim,
        out: &SimOutput,
        playing: bool,
        isako_facing_left: bool,
        cols: u16,
        rows: u16,
        cell_size: (u16, u16),
    ) -> Self {
        let l = out.zones.living;
        let props: Vec<(LivingSlot, String)> = out
            .living_props
            .iter()
            .map(|(&slot, &pid)| (slot, sim.catalog.prop(pid).slug.clone()))
            .collect();
        let has_tv = props.iter().any(|(_, slug)| slug == "retro_crt_tv");
        let tv_frame = if playing && has_tv {
            ((sim.world.tick / 4) & 1) as u8
        } else {
            0
        };
        let has_workbench = sim
            .world
            .machines
            .values()
            .any(|m| sim.catalog.machine(m.kind).slug == "alcove_workbench");

        let norm = |p: crate::factory::world::Pos| -> (u8, u8) {
            let rx = p.x.saturating_sub(l.x);
            let ry = p.y.saturating_sub(l.y);
            let xp = ((u32::from(rx) * 100) / u32::from(l.w.max(1))).min(100) as u8;
            let yp = ((u32::from(ry) * 100) / u32::from(l.h.max(1))).min(100) as u8;
            (xp, yp)
        };

        let isako = out
            .workers
            .iter()
            .find(|w| w.kind == WorkerKind::Isako && w.in_living)
            .map(|w| {
                let (xp, yp) = norm(w.pos);
                (w.living_pose, xp, yp)
            });

        let mojos: Vec<(LivingPose, u8, u8)> = out
            .workers
            .iter()
            .filter(|w| w.kind == WorkerKind::Mojo && w.in_living)
            .map(|w| {
                let (xp, yp) = norm(w.pos);
                (w.living_pose, xp, yp)
            })
            .collect();
        let has_bouncing_mojo = mojos
            .iter()
            .any(|(pose, _, _)| matches!(pose, LivingPose::MojoTreat | LivingPose::MojoBounce));
        let mojo_bounce_phase = has_bouncing_mojo && ((sim.world.tick / 2) & 1) == 1;

        Self {
            room_tier: out.telemetry.room_tier,
            books: if props.iter().any(|(_, slug)| slug == "plank_bookshelf") {
                sim.world.shelved_books.min(PLANK_SPINES.len() as u32) as u8
            } else {
                0
            },
            props,
            has_workbench,
            isako_facing_left: isako.is_some() && isako_facing_left,
            isako,
            mojos,
            mojo_bounce_phase,
            tv_frame,
            cols,
            rows,
            cell_w: cell_size.0.max(4),
            cell_h: cell_size.1.max(8),
        }
    }
}

/// Single-slot cached `ratatui_image` Living Space renderer (`< 2 MiB` RAM).
#[derive(Default)]
pub(crate) struct LivingCompositor {
    picker: Option<Picker>,
    cached: Option<(LivingCanvasKey, Protocol)>,
    recompose_count: u64,
}

impl std::fmt::Debug for LivingCompositor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LivingCompositor")
            .field("has_picker", &self.picker.is_some())
            .field("protocol", &self.picker.as_ref().map(Picker::protocol_type))
            .field("cached_key", &self.cached.as_ref().map(|(k, _)| k))
            .field("recompose_count", &self.recompose_count)
            .finish()
    }
}

impl LivingCompositor {
    /// Install the terminal image protocol picker queried at UI startup.
    pub(crate) fn set_picker(&mut self, picker: Picker) {
        self.picker = Some(picker);
        self.cached = None;
    }

    /// Drop any cached encoded protocol frame (used when resetting the workshop).
    pub(crate) fn clear_cache(&mut self) {
        self.cached = None;
    }

    /// True iff pixel Living Space rendering is supported and safe on this
    /// terminal (`TrueColor` + `Kitty` or `Iterm2` only; excludes `Sixel`,
    /// `Halfblocks`, `Limited`, `tmux`, and SSH).
    pub(crate) fn is_pixel_capable(&self, truecolor: bool) -> bool {
        truecolor
            && self.picker.as_ref().is_some_and(|p| {
                matches!(
                    p.protocol_type(),
                    ProtocolType::Kitty | ProtocolType::Iterm2
                )
            })
    }

    /// Cell font size `(cw, ch)` reported by the active picker.
    pub(crate) fn cell_size(&self) -> (u16, u16) {
        self.picker.as_ref().map_or((8, 16), |p| {
            let fs = p.font_size();
            (fs.width, fs.height)
        })
    }

    /// Total number of full RGBA recomposites performed (for `0 Hz` cache tests).
    #[cfg(test)]
    pub(crate) fn recompose_count(&self) -> u64 {
        self.recompose_count
    }

    /// Render the single-canvas Living Space image into `inner_rect`,
    /// recompositing ONLY when `key` changed.
    pub(crate) fn paint(
        &mut self,
        buf: &mut Buffer,
        inner_rect: Rect,
        key: LivingCanvasKey,
    ) -> bool {
        if inner_rect.width < 4 || inner_rect.height < 2 {
            return false;
        }
        let Some(picker) = self.picker.as_ref() else {
            return false;
        };
        let needs_recompose = self.cached.as_ref().is_none_or(|(k, _)| *k != key);
        if needs_recompose {
            let rgba = compose_living_rgba(&key);
            let proto = match picker.new_protocol(
                DynamicImage::ImageRgba8(rgba),
                Size::new(inner_rect.width, inner_rect.height),
                Resize::Fit(None),
            ) {
                Ok(proto) => proto,
                Err(error) => {
                    tracing::debug!(%error, "encoding living space protocol image");
                    return false;
                }
            };
            self.recompose_count = self.recompose_count.saturating_add(1);
            self.cached = Some((key, proto));
        }
        if let Some((_, proto)) = self.cached.as_ref() {
            Image::new(proto).render(inner_rect, buf);
            true
        } else {
            false
        }
    }
}

/// Composite the opaque Living Space RGBA image for `key` at exact terminal
/// pixel dimensions (`cols * cell_w` × `rows * cell_h`, clamped to `<= 640×360`
/// so memory stays tiny even on huge 4K monitors).
pub(crate) fn compose_living_rgba(key: &LivingCanvasKey) -> RgbaImage {
    let raw_w = u32::from(key.cols)
        .saturating_mul(u32::from(key.cell_w))
        .max(64);
    let raw_h = u32::from(key.rows)
        .saturating_mul(u32::from(key.cell_h))
        .max(48);
    // Keep internal canvas crisp and compact (`<= 640×360`).
    let (w, h) = if raw_w > 640 || raw_h > 360 {
        let sx = 640.0 / raw_w as f32;
        let sy = 360.0 / raw_h as f32;
        let s = sx.min(sy);
        (
            ((raw_w as f32 * s).round() as u32).max(64),
            ((raw_h as f32 * s).round() as u32).max(48),
        )
    } else {
        (raw_w, raw_h)
    };

    let mut canvas = RgbaImage::from_pixel(w, h, Rgba([0x1e, 0x21, 0x27, 255]));
    paint_room_backdrop(&mut canvas, key);

    let sprites = atlas();
    // Uniform scale anchored to a canonical `320×160` studio reference box.
    let scale = ((w as f32 / 320.0).min(h as f32 / 160.0)).clamp(0.45, 1.5);

    let prop_slug = |slot: LivingSlot| -> Option<&str> {
        key.props
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, slug)| slug.as_str())
    };

    // Layer 1: Wall & ceiling fixtures (Light, Wall, Media).
    if let Some(slug) = prop_slug(LivingSlot::Light)
        && let Some(img) = sprites.prop(slug, key.tv_frame)
    {
        let anchor_y = if slug == "electric_strip_light" {
            0.22
        } else {
            0.34
        };
        blit_scaled(&mut canvas, img, 0.50, anchor_y, scale);
    }
    if let Some(slug) = prop_slug(LivingSlot::Wall)
        && let Some(img) = sprites.prop(slug, key.tv_frame)
    {
        blit_scaled(&mut canvas, img, 0.28, 0.58, scale);
    }
    if let Some(slug) = prop_slug(LivingSlot::Books)
        && let Some(img) = sprites.prop(slug, key.tv_frame)
    {
        let img = with_books(img, key.books);
        blit_scaled(&mut canvas, &img, 0.63, 0.60, scale);
    }
    if let Some(slug) = prop_slug(LivingSlot::Media)
        && let Some(img) = sprites.prop(slug, key.tv_frame)
    {
        blit_scaled(&mut canvas, img, 0.80, 0.62, scale);
    }

    // Layer 2: Standing floor furniture (Workbench, Desk, Pantry, Bed, Pet).
    if key.has_workbench
        && let Some(img) = sprites.prop("alcove_workbench", key.tv_frame)
    {
        blit_scaled(&mut canvas, img, 0.13, 0.80, scale);
    }
    if let Some(slug) = prop_slug(LivingSlot::Desk)
        && let Some(img) = sprites.prop(slug, key.tv_frame)
    {
        blit_scaled(&mut canvas, img, 0.36, 0.86, scale);
    }
    if let Some(slug) = prop_slug(LivingSlot::Pantry)
        && let Some(img) = sprites.prop(slug, key.tv_frame)
    {
        blit_scaled(&mut canvas, img, 0.90, 0.88, scale);
    }
    if let Some(slug) = prop_slug(LivingSlot::Bed)
        && let Some(img) = sprites.prop(slug, key.tv_frame)
    {
        blit_scaled(&mut canvas, img, 0.65, 0.90, scale);
    }
    if let Some(slug) = prop_slug(LivingSlot::Pet)
        && let Some(img) = sprites.prop(slug, key.tv_frame)
    {
        blit_scaled(&mut canvas, img, 0.20, 0.96, scale);
    }

    // Layer 3: In-living Mojos (balloon squash-and-stretch bounce in place).
    for (idx, &(pose, xp, yp)) in key.mojos.iter().enumerate() {
        let (img, ax, ay, y_lift_px) = match pose {
            LivingPose::MojoSleep => (
                sprites.mojo(LivingPose::MojoSleep),
                0.20 + idx as f32 * 0.08,
                0.95,
                0i64,
            ),
            LivingPose::MojoTreat | LivingPose::MojoBounce => {
                let ax = (f32::from(xp) / 100.0).clamp(0.14, 0.86);
                let ay = (0.68 + (f32::from(yp) / 100.0) * 0.26).clamp(0.68, 0.96);
                if key.mojo_bounce_phase {
                    let lift = if pose == LivingPose::MojoTreat { 5 } else { 4 };
                    (
                        sprites.mojo(LivingPose::MojoBounce),
                        ax,
                        ay,
                        (lift as f32 * scale).round() as i64,
                    )
                } else {
                    (sprites.mojo(LivingPose::MojoTreat), ax, ay, 0)
                }
            }
            _ => (
                sprites.mojo(pose),
                (f32::from(xp) / 100.0).clamp(0.14, 0.86),
                (0.68 + (f32::from(yp) / 100.0) * 0.26).clamp(0.68, 0.96),
                0,
            ),
        };
        blit_scaled_lift(&mut canvas, img, ax, ay, scale, y_lift_px);
    }

    // Layer 4: In-living Isako (drawn on top of furniture & Mojos; flipped
    // horizontally when walking/facing left so she looks in her direction of travel).
    if let Some((pose, xp, yp)) = key.isako {
        let img = sprites.isako(pose);
        let flipped;
        let sprite =
            if key.isako_facing_left && !matches!(pose, LivingPose::Desk | LivingPose::Sofa) {
                flipped = flip_horizontal(img);
                &flipped
            } else {
                img
            };
        let (ax, ay) = match pose {
            LivingPose::Desk => {
                if prop_slug(LivingSlot::Desk).is_some() {
                    (0.36, 0.91)
                } else {
                    (0.16, 0.88)
                }
            }
            LivingPose::Sofa => (0.65, 0.92),
            LivingPose::Visor => (0.50, 0.97),
            _ => (
                (f32::from(xp) / 100.0).clamp(0.14, 0.86),
                (0.74 + (f32::from(yp) / 100.0) * 0.22).clamp(0.74, 0.96),
            ),
        };
        blit_scaled(&mut canvas, sprite, ax, ay, scale);
    }

    canvas
}

/// Book spines along the top of a plank shelf: `(x, width, height, colour)`.
const PLANK_SPINES: [(u32, u32, u32, [u8; 3]); 4] = [
    (13, 5, 12, [0xe0, 0x5a, 0x63]),
    (20, 4, 10, [0x6c, 0x8f, 0xd6]),
    (26, 6, 13, [0x55, 0xa8, 0x8f]),
    (34, 4, 11, [0xe3, 0xa9, 0x4a]),
];

/// The plank shelf with the first `books` books standing on it.
fn with_books(shelf: &RgbaImage, books: u8) -> RgbaImage {
    let mut img = shelf.clone();
    for &(x0, w, h, [r, g, b]) in PLANK_SPINES.iter().take(usize::from(books)) {
        for y in 0..=h {
            for x in 0..w + 2 {
                let edge = y == h || x == 0 || x == w + 1;
                let band = y == h - 3;
                let rgb = if edge {
                    [0x3d, 0x35, 0x46]
                } else if band {
                    [0xf2, 0xe6, 0xc8]
                } else {
                    [r, g, b]
                };
                img.put_pixel(x0 - 1 + x, 20 - y, Rgba([rgb[0], rgb[1], rgb[2], 255]));
            }
        }
    }
    img
}

fn paint_room_backdrop(canvas: &mut RgbaImage, key: &LivingCanvasKey) {
    let (w, h) = canvas.dimensions();
    let wall_bottom = (h * 58) / 100;
    let (wall_rgb, floor_rgb, trim_rgb): ([u8; 3], [u8; 3], [u8; 3]) = match key.room_tier {
        3 => ([0x25, 0x28, 0x35], [0x1c, 0x20, 0x29], [0x58, 0x50, 0x38]),
        2 => ([0x23, 0x27, 0x30], [0x1c, 0x1f, 0x26], [0x46, 0x43, 0x38]),
        _ => ([0x21, 0x25, 0x2d], [0x1b, 0x1e, 0x24], [0x34, 0x3b, 0x48]),
    };

    let light_slug = key
        .props
        .iter()
        .find(|(s, _)| *s == LivingSlot::Light)
        .map(|(_, slug)| slug.as_str());
    let light_cx = (w / 2) as i32;
    let light_cy = ((h * 22) / 100) as i32;
    let max_dist_sq = ((w as i32 * w as i32) / 3 + (h as i32 * h as i32) / 2).max(1);

    for y in 0..h {
        let base = if y == wall_bottom {
            trim_rgb
        } else if y < wall_bottom {
            wall_rgb
        } else {
            floor_rgb
        };
        for x in 0..w {
            let mut rgb = base;
            if let Some(slug) = light_slug {
                let dx = x as i32 - light_cx;
                let dy = y as i32 - light_cy;
                let d2 = dx * dx + dy * dy;
                if d2 < max_dist_sq {
                    let strength = (max_dist_sq - d2) * 100 / max_dist_sq;
                    let (dr, dg, db) = match slug {
                        "electric_strip_light" => (16, 20, 26),
                        "amber_work_lamp" => (24, 17, 7),
                        _ => (20, 12, 4),
                    };
                    rgb[0] = rgb[0].saturating_add(((dr * strength) / 100) as u8);
                    rgb[1] = rgb[1].saturating_add(((dg * strength) / 100) as u8);
                    rgb[2] = rgb[2].saturating_add(((db * strength) / 100) as u8);
                }
            }
            canvas.put_pixel(x, y, Rgba([rgb[0], rgb[1], rgb[2], 255]));
        }
    }
}

fn blit_scaled(
    canvas: &mut RgbaImage,
    sprite: &RgbaImage,
    center_x_frac: f32,
    bottom_y_frac: f32,
    scale: f32,
) {
    blit_scaled_lift(canvas, sprite, center_x_frac, bottom_y_frac, scale, 0);
}

fn blit_scaled_lift(
    canvas: &mut RgbaImage,
    sprite: &RgbaImage,
    center_x_frac: f32,
    bottom_y_frac: f32,
    scale: f32,
    y_lift_px: i64,
) {
    let (cw, ch) = canvas.dimensions();
    let (sw, sh) = sprite.dimensions();
    let tw = ((sw as f32 * scale).round() as u32).max(1);
    let th = ((sh as f32 * scale).round() as u32).max(1);
    let x = ((cw as f32 * center_x_frac).round() as i64) - (i64::from(tw) / 2);
    let y = ((ch as f32 * bottom_y_frac).round() as i64) - i64::from(th) - y_lift_px;
    if tw == sw && th == sh {
        overlay(canvas, sprite, x, y);
    } else {
        let scaled = resize(sprite, tw, th, FilterType::Triangle);
        overlay(canvas, &scaled, x, y);
    }
}

/// Export a rich `Encoder Sanctum` Living Space preview PNG for visual
/// verification (`cargo run -p dessplay --example factory -- --export-living-png <path>`).
pub fn export_sanctum_preview_png(path: &Path) -> Result<(), String> {
    let key = LivingCanvasKey {
        room_tier: 3,
        books: 0,
        props: vec![
            (LivingSlot::Light, "electric_strip_light".to_string()),
            (LivingSlot::Wall, "relay_globe".to_string()),
            (LivingSlot::Books, "pointless_bookshelf".to_string()),
            (LivingSlot::Desk, "triple_crt_rack".to_string()),
            (LivingSlot::Bed, "sage_sofa_futon".to_string()),
            (LivingSlot::Pantry, "mini_fridge".to_string()),
            (LivingSlot::Media, "retro_crt_tv".to_string()),
            (LivingSlot::Pet, "mojo_cushion".to_string()),
        ],
        has_workbench: true,
        isako: Some((LivingPose::Sofa, 65, 80)),
        isako_facing_left: false,
        mojos: vec![
            (LivingPose::MojoSleep, 20, 90),
            (LivingPose::MojoTreat, 48, 82),
        ],
        mojo_bounce_phase: true,
        tv_frame: 1,
        cols: 48,
        rows: 12,
        cell_w: 10,
        cell_h: 20,
    };
    let img = compose_living_rgba(&key);
    img.save(path)
        .map_err(|e| format!("saving {}: {e}", path.display()))
}

/// True iff two terminal cell rectangles share at least one cell.
pub(crate) fn rects_intersect(a: Rect, b: Rect) -> bool {
    !a.is_empty()
        && !b.is_empty()
        && a.left() < b.right()
        && b.left() < a.right()
        && a.top() < b.bottom()
        && b.top() < a.bottom()
}

#[cfg(test)]
mod shelf_tests {
    use super::*;

    #[test]
    fn every_piece_of_furniture_has_a_picture() -> Result<(), String> {
        let catalog = crate::factory::catalog::Catalog::load_default().map_err(|e| e.0)?;
        for prop in &catalog.living_props {
            assert!(atlas().prop(&prop.slug, 0).is_some(), "{}", prop.slug);
        }
        Ok(())
    }

    #[test]
    fn every_furniture_slot_is_drawn_and_a_plank_shelf_fills_up() -> Result<(), String> {
        let catalog = crate::factory::catalog::Catalog::load_default().map_err(|e| e.0)?;
        let key = |props, books| LivingCanvasKey {
            room_tier: 1,
            props,
            books,
            has_workbench: false,
            isako: None,
            isako_facing_left: false,
            mojos: Vec::new(),
            mojo_bounce_phase: false,
            tv_frame: 0,
            cols: 40,
            rows: 10,
            cell_w: 8,
            cell_h: 16,
        };
        let bare = compose_living_rgba(&key(Vec::new(), 0));
        for prop in catalog
            .living_props
            .iter()
            .filter(|p| p.slot != LivingSlot::Light)
        {
            let with = compose_living_rgba(&key(vec![(prop.slot, prop.slug.clone())], 0));
            assert!(with != bare, "{} isn't drawn", prop.slug);
        }
        let shelf = || vec![(LivingSlot::Books, "plank_bookshelf".to_string())];
        for books in 0..4 {
            assert!(
                compose_living_rgba(&key(shelf(), books))
                    != compose_living_rgba(&key(shelf(), books + 1))
            );
        }
        if let Ok(dir) = std::env::var("SHELF_PREVIEW_DIR") {
            for (name, books, props) in [
                (
                    "t1",
                    3,
                    vec![
                        (LivingSlot::Light, "coal_oil_lamp".to_string()),
                        (LivingSlot::Bed, "bedroll_pallet".to_string()),
                        (LivingSlot::Desk, "crate_planning_table".to_string()),
                        (LivingSlot::Books, "plank_bookshelf".to_string()),
                    ],
                ),
                (
                    "t3",
                    0,
                    vec![
                        (LivingSlot::Light, "electric_strip_light".to_string()),
                        (LivingSlot::Wall, "relay_globe".to_string()),
                        (LivingSlot::Books, "pointless_bookshelf".to_string()),
                        (LivingSlot::Bed, "sage_sofa_futon".to_string()),
                        (LivingSlot::Desk, "triple_crt_rack".to_string()),
                        (LivingSlot::Media, "retro_crt_tv".to_string()),
                        (LivingSlot::Pantry, "mini_fridge".to_string()),
                        (LivingSlot::Pet, "mojo_cushion".to_string()),
                    ],
                ),
            ] {
                let mut key = key(props, books);
                key.has_workbench = true;
                compose_living_rgba(&key)
                    .save(format!("{dir}/{name}.png"))
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}
