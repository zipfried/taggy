use gpui_kit::{Hsla, rgb};

// Zed One Dark / Ableton neutral dark palette
pub const BG_BASE: u32 = 0x18191c;
pub const BG_SURFACE: u32 = 0x1e2025;
pub const BG_ELEVATED: u32 = 0x262930;
pub const BG_HOVER: u32 = 0x24272f;
pub const BG_SELECTED: u32 = 0x2b3445;
pub const BORDER: u32 = 0x2c2f36;
pub const ACCENT: u32 = 0xd98a3c;
pub const ACCENT_SUBTLE: u32 = 0x3b2c1d;
pub const TEXT_PRIMARY: u32 = 0xd8dce3;
pub const TEXT_SECONDARY: u32 = 0xa7aebc;
pub const TEXT_MUTED: u32 = 0x7b818f;
pub const DANGER: u32 = 0xd9534f;
pub const WARNING: u32 = 0xd99b3c;

pub const TOPBAR_H: f32 = 34.0;
pub const STATUSBAR_H: f32 = 22.0;
pub const ROW_H: f32 = 24.0;
pub const SIDEBAR_DEFAULT_W: f32 = 224.0;

pub const TAG_PALETTE: &[u32] = &[
    0xd98a3c, // amber
    0x5fa8d3, // steel blue
    0x7ab87f, // sage green
    0xc97b84, // dusty rose
    0xa98bd1, // muted violet
    0xd4b45e, // ochre
    0x6db5a7, // teal
    0x8b93a5, // slate
];

#[inline]
pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn parse_hex_color(hex: &str) -> Option<Hsla> {
    let trimmed = hex.trim().trim_start_matches('#');
    if trimmed.len() != 6 {
        return None;
    }
    let val = u32::from_str_radix(trimmed, 16).ok()?;
    Some(c(val))
}
