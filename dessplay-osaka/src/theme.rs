//! Frozen truecolor theme constants and RGB lookup used by Osaka's
//! graphics and dissolve overlay (parity-checked against
//! `dessplay::ui::theme` in `dessplay`'s integration tests).

use tuirealm::ratatui::style::Color;

/// App background used when the terminal advertises 24-bit color.
pub const TRUECOLOR_BACKGROUND: Color = Color::Rgb(13, 17, 23);

/// Default text color paired with [`TRUECOLOR_BACKGROUND`].
pub const TRUECOLOR_FOREGROUND: Color = Color::Rgb(230, 237, 243);

/// Muted text color paired with [`TRUECOLOR_BACKGROUND`].
pub const TRUECOLOR_MUTED_FOREGROUND: Color = Color::Rgb(139, 148, 158);

/// The RGB the dark truecolor theme paints `color` as (for pixels that
/// must match painted text, like the houseguest's redrawn borders).
pub fn truecolor_rgb(color: Color) -> [u8; 3] {
    match dark_foreground(color) {
        Color::Rgb(r, g, b) => [r, g, b],
        _ => [139, 148, 158],
    }
}

fn dark_foreground(color: Color) -> Color {
    match color {
        Color::Reset => TRUECOLOR_FOREGROUND,
        Color::Black => TRUECOLOR_MUTED_FOREGROUND,
        Color::Red => Color::Rgb(248, 81, 73),
        Color::Green => Color::Rgb(86, 211, 100),
        Color::Yellow => Color::Rgb(227, 179, 65),
        Color::Blue => Color::Rgb(88, 166, 255),
        Color::Magenta => Color::Rgb(219, 97, 162),
        Color::Cyan => Color::Rgb(86, 212, 221),
        Color::Gray => Color::Rgb(177, 186, 196),
        Color::DarkGray => TRUECOLOR_MUTED_FOREGROUND,
        Color::LightRed => Color::Rgb(255, 123, 114),
        Color::LightGreen => Color::Rgb(126, 231, 135),
        Color::LightYellow => Color::Rgb(242, 204, 96),
        Color::LightBlue => Color::Rgb(121, 192, 255),
        Color::LightMagenta => Color::Rgb(255, 128, 191),
        Color::LightCyan => Color::Rgb(165, 243, 252),
        Color::White => Color::Rgb(240, 246, 252),
        Color::Rgb(red, green, blue) => Color::Rgb(red, green, blue),
        Color::Indexed(208) => Color::Rgb(255, 166, 87),
        Color::Indexed(141) => Color::Rgb(188, 140, 255),
        Color::Indexed(index) => xterm_rgb(index),
    }
}

fn xterm_rgb(index: u8) -> Color {
    const ANSI: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (128, 0, 0),
        (0, 128, 0),
        (128, 128, 0),
        (0, 0, 128),
        (128, 0, 128),
        (0, 128, 128),
        (192, 192, 192),
        (128, 128, 128),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (0, 0, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    let (red, green, blue) = match index {
        0..=15 => ANSI[index as usize],
        16..=231 => {
            let offset = index - 16;
            let component = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
            (
                component(offset / 36),
                component((offset / 6) % 6),
                component(offset % 6),
            )
        }
        232..=255 => {
            let gray = 8 + (index - 232) * 10;
            (gray, gray, gray)
        }
    };
    Color::Rgb(red, green, blue)
}
