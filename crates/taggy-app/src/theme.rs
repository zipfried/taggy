use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::theme::{ActiveTheme, Theme, ThemeMode};
use gpui_kit::{App, Hsla, Rgba, Window, px, rgb};

use crate::app_config::ThemePreference;

pub const UI_FONT_FAMILY: &str = "Taggy Sans";
pub const MONO_FONT_FAMILY: &str = "IBM Plex Mono";

const TAGGY_SANS_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/TaggySans-Regular.otf");
const TAGGY_SANS_MEDIUM: &[u8] = include_bytes!("../../../assets/fonts/TaggySans-Medium.otf");
const IBM_PLEX_MONO_REGULAR: &[u8] =
    include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.otf");

/// Registers Taggy's bundled CFF/OTF fonts (IBM Plex Sans + Source Han Sans SC subset
/// merged as "Taggy Sans", plus "IBM Plex Mono") into GPUI's text system.
pub fn register_bundled_fonts(cx: &mut App) {
    if let Err(err) = cx.text_system().add_fonts(vec![
        std::borrow::Cow::Borrowed(TAGGY_SANS_REGULAR),
        std::borrow::Cow::Borrowed(TAGGY_SANS_MEDIUM),
        std::borrow::Cow::Borrowed(IBM_PLEX_MONO_REGULAR),
    ]) {
        crate::logging::warn(format!("failed to register bundled fonts: {err}"));
    }
}

/// Runtime semantic color palette supporting both Dark (暗房石墨) and Light (温润纸白).
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_dark: bool,
    // Surfaces (L0 -> L3)
    pub canvas: Hsla,
    pub chrome: Hsla,
    pub control: Hsla,
    pub control_hover: Hsla,
    pub overlay: Hsla,
    // Borders
    pub border_hairline: Hsla,
    pub border_control: Hsla,
    // Selection & scrims
    pub selected: Hsla,
    pub overlay_scrim: Hsla,
    pub overlay_badge: Hsla,
    // Text
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    // Accents & semantic states
    pub accent: Hsla,
    pub accent_subtle: Hsla,
    pub info_subtle: Hsla,
    pub danger: Hsla,
    pub danger_subtle: Hsla,
    pub warning: Hsla,
    pub warning_subtle: Hsla,
}

impl ThemePalette {
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            canvas: c(0x131518),
            chrome: c(0x1b1e24),
            control: c(0x232730),
            control_hover: c(0x2b303b),
            overlay: c(0x262b35),
            border_hairline: c(0x2d323e),
            border_control: c(0x3e4556),
            selected: c(0x283244),
            overlay_scrim: rgba_f(0, 0, 0, 0.48),
            overlay_badge: rgba_f(0, 0, 0, 0.68),
            text_primary: c(0xe6e9ef),
            text_secondary: c(0xadb4c2),
            text_muted: c(0x8a93a6),
            accent: c(0xd98a3c),
            accent_subtle: rgba_f(217, 138, 60, 0.16),
            info_subtle: rgba_f(95, 168, 211, 0.16),
            danger: c(0xe86f6b),
            danger_subtle: rgba_f(232, 111, 107, 0.16),
            warning: c(0xe0a342),
            warning_subtle: rgba_f(224, 163, 66, 0.16),
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            canvas: c(0xf6f7f9),
            chrome: c(0xedeff2),
            control: c(0xffffff),
            control_hover: c(0xf2f4f7),
            overlay: c(0xffffff),
            border_hairline: c(0xdfe2e8),
            border_control: c(0xc8cdd8),
            selected: c(0xe4ecf7),
            overlay_scrim: rgba_f(23, 26, 32, 0.28),
            overlay_badge: rgba_f(23, 26, 32, 0.72),
            text_primary: c(0x171a20),
            text_secondary: c(0x4c5362),
            text_muted: c(0x697182),
            accent: c(0xc4721f),
            accent_subtle: rgba_f(196, 114, 31, 0.13),
            info_subtle: rgba_f(49, 120, 168, 0.13),
            danger: c(0xc93b37),
            danger_subtle: rgba_f(201, 59, 55, 0.12),
            warning: c(0xb87914),
            warning_subtle: rgba_f(184, 121, 20, 0.14),
        }
    }

    pub fn for_mode(is_dark: bool) -> Self {
        if is_dark { Self::dark() } else { Self::light() }
    }

    /// Adjust bright colors (especially amber/yellow) in light mode for legibility.
    pub fn tag_display_color(&self, color: Hsla) -> Hsla {
        if !self.is_dark && color.l > 0.56 {
            Hsla {
                l: (color.l - 0.18).max(0.32),
                s: (color.s + 0.08).min(0.85),
                ..color
            }
        } else {
            color
        }
    }

    /// Soft translucent tag pill background (14% dark / 12% light tint).
    pub fn tag_pill_bg(&self, color: Hsla) -> Hsla {
        let base = self.tag_display_color(color);
        Hsla {
            a: if self.is_dark { 0.14 } else { 0.12 },
            ..base
        }
    }
}

pub const TOPBAR_H: f32 = 38.0;
pub const STATUSBAR_H: f32 = 26.0;
pub const ROW_H: f32 = 28.0;
pub const SIDEBAR_DEFAULT_W: f32 = 216.0;
pub const SIDEBAR_MIN_W: f32 = 180.0;
pub const SIDEBAR_MAX_W: f32 = 360.0;
pub const DRAWER_DEFAULT_W: f32 = 296.0;
pub const DRAWER_MIN_W: f32 = 240.0;
pub const DRAWER_MAX_W: f32 = 520.0;
pub const BREAKPOINT_THREE_PANE: f32 = 1040.0;
pub const BREAKPOINT_TWO_PANE: f32 = 800.0;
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

#[inline]
pub fn rgba_f(r: u8, g: u8, b: u8, a: f32) -> Hsla {
    Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
    .into()
}

/// Returns the active runtime palette synced with `gpui_kit`'s current `ThemeMode`.
#[inline]
pub fn palette(cx: &App) -> ThemePalette {
    ThemePalette::for_mode(cx.theme().mode.is_dark())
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

/// Applies the user's `ThemePreference` (`System`, `Dark`, `Light`) to `gpui_kit`
/// and aligns component tokens with Taggy's palette.
pub fn apply_theme_preference(pref: ThemePreference, window: Option<&mut Window>, cx: &mut App) {
    match pref {
        ThemePreference::System => Theme::sync_system_appearance(window, cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, window, cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, window, cx),
    }
    Theme::set_scrollbar_mode(ScrollbarMode::Scrolling, cx);
    apply_gpui_theme(cx);
}

/// Aligns `gpui_kit` component tokens (tooltips, titlebar, scrollbars, inputs, etc.)
/// with Taggy's active Dark or Light palette.
pub fn apply_gpui_theme(cx: &mut App) {
    let p = palette(cx);
    let thumb = if p.is_dark {
        rgba_f(173, 180, 194, 0.28)
    } else {
        rgba_f(76, 83, 98, 0.26)
    };
    let thumb_hover = if p.is_dark {
        rgba_f(173, 180, 194, 0.46)
    } else {
        rgba_f(76, 83, 98, 0.42)
    };
    Theme::update(cx, |theme| {
        theme.font_family = UI_FONT_FAMILY.into();
        theme.mono_font_family = MONO_FONT_FAMILY.into();
        theme.scrollbar_mode = ScrollbarMode::Scrolling;
        theme.colors.background = p.canvas;
        theme.colors.foreground = p.text_primary;
        theme.colors.title_bar = p.chrome;
        theme.colors.title_bar_border = p.border_hairline;
        theme.colors.popover = p.overlay;
        theme.colors.popover_foreground = p.text_primary;
        theme.colors.border = p.border_control;
        theme.colors.muted = p.chrome;
        theme.colors.muted_foreground = p.text_muted;
        theme.colors.accent = p.accent_subtle;
        theme.colors.accent_foreground = p.text_primary;
        theme.colors.primary = p.accent;
        theme.colors.primary_foreground = if p.is_dark { p.canvas } else { c(0xffffff) };
        theme.colors.secondary = p.control;
        theme.colors.secondary_foreground = p.text_secondary;
        theme.colors.secondary_hover = p.control_hover;
        theme.colors.secondary_active = p.selected;
        theme.colors.danger = p.danger;
        theme.colors.danger_foreground = c(0xffffff);
        theme.colors.danger_active = p.danger;
        theme.colors.warning = p.warning;
        theme.colors.input = p.border_control;
        theme.colors.ring = p.accent;
        theme.colors.scrollbar = Hsla::transparent_black();
        theme.colors.scrollbar_thumb = thumb;
        theme.colors.scrollbar_thumb_hover = thumb_hover;
        theme.radius = px(4.0);
    });
}
