use gpui_kit::component::theme::Theme;
use gpui_kit::{App, Hsla, px, rgb};

// Zed One Dark / Ableton neutral dark palette
pub const BG_BASE: u32 = 0x18191c;
pub const BG_SURFACE: u32 = 0x1e2025;
pub const BG_ELEVATED: u32 = 0x262930;
pub const BG_HOVER: u32 = 0x2a2e37;
pub const BG_ELEVATED_HOVER: u32 = 0x30343e;
pub const BG_SELECTED: u32 = 0x2b3445;
pub const BG_DANGER_SUBTLE: u32 = 0x3a2325;
pub const BG_INFO_SUBTLE: u32 = 0x28323e;
pub const BORDER: u32 = 0x2c2f36;
pub const BORDER_STRONG: u32 = 0x3a3e48;
pub const OVERLAY_SCRIM: u32 = 0x00000066;
pub const OVERLAY_BADGE: u32 = 0x000000aa;
pub const ACCENT: u32 = 0xd98a3c;
pub const ACCENT_SUBTLE: u32 = 0x3b2c1d;
pub const TEXT_PRIMARY: u32 = 0xd8dce3;
pub const TEXT_SECONDARY: u32 = 0xa7aebc;
pub const TEXT_MUTED: u32 = 0x9097a6;
pub const TEXT_SUBTLE: u32 = 0x767d8d;
pub const DANGER: u32 = 0xe66a66;
pub const WARNING: u32 = 0xd99b3c;

pub const TOPBAR_H: f32 = 34.0;
pub const STATUSBAR_H: f32 = 22.0;
pub const ROW_H: f32 = 24.0;
pub const SIDEBAR_DEFAULT_W: f32 = 224.0;
pub const SIDEBAR_MIN_W: f32 = 160.0;
pub const SIDEBAR_MAX_W: f32 = 420.0;
pub const DRAWER_DEFAULT_W: f32 = 280.0;
pub const DRAWER_MIN_W: f32 = 220.0;
pub const DRAWER_MAX_W: f32 = 560.0;
pub const GRID_CELL_W: f32 = 160.0;
pub const GRID_CELL_MIN_W: f32 = 120.0;
pub const GRID_CELL_MAX_W: f32 = 256.0;
pub const GRID_ZOOM_STEP: f32 = 24.0;
pub const GRID_GAP: f32 = 8.0;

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

pub fn tag_color_for(color: Option<&str>, fallback_idx: usize) -> Hsla {
    color
        .and_then(parse_hex_color)
        .unwrap_or_else(|| c(TAG_PALETTE[fallback_idx % TAG_PALETTE.len()]))
}

/// Aligns `gpui_kit` component tokens (tooltips, borders, inputs, etc.) with
/// Taggy's Zed One Dark palette. Call after `Theme::change(ThemeMode::Dark, ...)`.
pub fn apply_gpui_theme(cx: &mut App) {
    Theme::update(cx, |theme| {
        theme.colors.background = c(BG_BASE);
        theme.colors.foreground = c(TEXT_PRIMARY);
        theme.colors.popover = c(BG_ELEVATED);
        theme.colors.popover_foreground = c(TEXT_PRIMARY);
        theme.colors.border = c(BORDER_STRONG);
        theme.colors.muted = c(BG_SURFACE);
        theme.colors.muted_foreground = c(TEXT_MUTED);
        theme.colors.accent = c(ACCENT_SUBTLE);
        theme.colors.accent_foreground = c(TEXT_PRIMARY);
        theme.colors.primary = c(ACCENT);
        theme.colors.primary_foreground = c(BG_BASE);
        theme.colors.secondary = c(BG_ELEVATED);
        theme.colors.secondary_foreground = c(TEXT_SECONDARY);
        theme.colors.danger = c(DANGER);
        theme.colors.warning = c(WARNING);
        theme.colors.input = c(BORDER_STRONG);
        theme.colors.ring = c(ACCENT);
        theme.radius = px(4.0);
    });
}
