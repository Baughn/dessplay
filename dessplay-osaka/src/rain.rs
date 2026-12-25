//! Deterministic matrix-rain glyph substitution for Osaka's exit
//! dissolve and scrap animations (frozen copy of `dessplay_core::spoiler`'s
//! rain helpers so `dessplay-osaka` remains a pure leaf crate).

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a(state: u64, bytes: &[u8]) -> u64 {
    let mut h = state;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Stable FNV-1a seed from `(millis, domain, index)`.
pub(crate) fn seed(millis: u64, sender: &str, index: usize) -> u64 {
    let h = fnv1a(FNV_OFFSET, &millis.to_le_bytes());
    let h = fnv1a(h, sender.as_bytes());
    fnv1a(h, &(index as u64).to_le_bytes())
}

fn decide(seed: u64, tag: u8, generation: u32, index: usize) -> u64 {
    let h = fnv1a(seed, &[tag]);
    let h = fnv1a(h, &u64::from(generation).to_le_bytes());
    fnv1a(h, &(index as u64).to_le_bytes())
}

fn substitute(c: char, h: u64) -> char {
    if c.is_numeric() {
        char::from(b'0' + (h % 10) as u8)
    } else if c.is_uppercase() {
        char::from(b'A' + (h % 26) as u8)
    } else {
        char::from(b'a' + (h % 26) as u8)
    }
}

const BOX_RAIN: &[char] = &['─', '│', '┼', '├', '┤', '┬', '┴'];

fn is_box_drawing(c: char) -> bool {
    ('\u{2500}'..='\u{257F}').contains(&c)
}

fn is_content(c: char) -> bool {
    !c.is_whitespace() && !c.is_ascii_punctuation()
}

/// One cell of "matrix rain" noise: deterministic in all inputs,
/// always one cell wide, never whitespace.
pub(crate) fn rain_glyph(target: char, fallback: char, seed: u64, generation: u32) -> char {
    let h = decide(seed, 2, generation, 0);
    let source = if is_box_drawing(target) || is_content(target) {
        target
    } else {
        fallback
    };
    if is_box_drawing(source) {
        BOX_RAIN[(h % BOX_RAIN.len() as u64) as usize]
    } else if is_content(source) {
        substitute(source, h)
    } else {
        substitute('a', h)
    }
}
