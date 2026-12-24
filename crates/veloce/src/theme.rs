//! Native macOS Liquid Glass visual language modeled on VeloDB and Portus.
//!
//! Uses Portus's Graphite (dark) and Paper (light) palettes with continuous
//! translucency and legibility curves so floating glass islands, capsules, and
//! typography remain crisp over bright or dark desktop backdrops alike.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

use gpui::{BoxShadow, Hsla, WindowAppearance, hsla, point, px, rgb, transparent_black};

use crate::settings::{DEFAULT_WINDOW_OPACITY, ThemePref};

/// What the operating system currently asks for.
static OS_DARK: AtomicBool = AtomicBool::new(true);
/// The user's choice in Settings: 0 follow the system, 1 light, 2 dark.
static THEME_PREF: AtomicU8 = AtomicU8::new(0);
/// Whether macOS Liquid Glass vibrancy is enabled.
static VIBRANCY: AtomicBool = AtomicBool::new(true);
/// Target window opacity in 50..=100 when vibrancy is enabled.
static WINDOW_OPACITY: AtomicU8 = AtomicU8::new(DEFAULT_WINDOW_OPACITY);
/// List row height in whole pixels (Settings → density).
static ROW_HEIGHT_PX: AtomicU32 = AtomicU32::new(28);

/// Adopt the OS appearance. Returns `true` if the palette in use changed.
pub fn set_appearance(appearance: WindowAppearance) -> bool {
    let before = is_dark();
    OS_DARK.store(is_dark_appearance(appearance), Ordering::Relaxed);
    is_dark() != before
}

/// Adopt the user's theme choice. Returns `true` if the palette in use changed.
pub fn set_preference(pref: ThemePref) -> bool {
    let before = is_dark();
    let code = match pref {
        ThemePref::System => 0,
        ThemePref::Light => 1,
        ThemePref::Dark => 2,
    };
    THEME_PREF.store(code, Ordering::Relaxed);
    is_dark() != before
}

pub fn set_vibrancy(enabled: bool) {
    VIBRANCY.store(enabled, Ordering::Relaxed);
}

pub fn set_window_opacity(opacity: u8) {
    WINDOW_OPACITY.store(opacity.clamp(50, 100), Ordering::Relaxed);
}

pub fn effective_opacity() -> u8 {
    if VIBRANCY.load(Ordering::Relaxed) {
        WINDOW_OPACITY.load(Ordering::Relaxed).clamp(50, 100)
    } else {
        100
    }
}

/// The preference and the OS setting decide which palette is active.
pub fn effective_dark(pref: ThemePref, os_dark: bool) -> bool {
    match pref {
        ThemePref::System => os_dark,
        ThemePref::Light => false,
        ThemePref::Dark => true,
    }
}

/// Whether the dark palette is active.
pub fn is_dark() -> bool {
    let pref = match THEME_PREF.load(Ordering::Relaxed) {
        1 => ThemePref::Light,
        2 => ThemePref::Dark,
        _ => ThemePref::System,
    };
    effective_dark(pref, OS_DARK.load(Ordering::Relaxed))
}

pub fn set_row_height(pixels: f32) {
    ROW_HEIGHT_PX.store(pixels.max(1.0) as u32, Ordering::Relaxed);
}

/// Height of one list row. Fixed per density because the list is virtualized.
pub fn row_height() -> f32 {
    ROW_HEIGHT_PX.load(Ordering::Relaxed) as f32
}

/// Pure mapping from the OS appearance to "use the dark palette".
pub fn is_dark_appearance(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

// ---- Color math (shared curve with VeloDB & Portus) -------------------------

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.03928 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(hex: u32) -> f32 {
    let r = srgb_to_linear(((hex >> 16) & 0xff) as f32 / 255.0);
    let g = srgb_to_linear(((hex >> 8) & 0xff) as f32 / 255.0);
    let b = srgb_to_linear((hex & 0xff) as f32 / 255.0);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn mix_rgb(base: u32, target: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let blend = |shift: u32| -> u32 {
        let a = ((base >> shift) & 0xff) as f32;
        let b = ((target >> shift) & 0xff) as f32;
        (a + (b - a) * t).round().clamp(0.0, 255.0) as u32
    };
    (blend(16) << 16) | (blend(8) << 8) | blend(0)
}

fn translucency_factor(opacity: u8) -> f32 {
    f32::from(100u8.saturating_sub(opacity.clamp(50, 100))) / 50.0
}

fn lift_dark_text(hex: u32, translucency: f32, target_luminance: f32) -> u32 {
    if translucency <= 0.0 {
        return hex;
    }
    const CRISP_WHITE: u32 = 0xf8fafc;
    let cur = relative_luminance(hex);
    let amount = if cur >= target_luminance {
        0.10 * translucency
    } else {
        let needed = ((target_luminance - cur) / (0.94 - cur).max(0.01)).clamp(0.0, 1.0);
        (needed.powf(0.75) * translucency)
            .max(0.14 * translucency)
            .min(0.72)
    };
    mix_rgb(hex, CRISP_WHITE, amount)
}

fn rgb_alpha(hex: u32, alpha: f32) -> Hsla {
    let mut c: Hsla = rgb(hex).into();
    c.a = alpha;
    c
}

pub fn with_alpha(mut c: Hsla, alpha: f32) -> Hsla {
    c.a = alpha;
    c
}

/// Complete resolved snapshot of the Liquid Glass palette for a given `(dark, opacity)`.
#[derive(Clone, Copy, Debug)]
pub struct Tokens {
    pub is_dark: bool,
    pub opacity: u8,
    pub chrome_bg: Hsla,
    #[cfg(test)]
    pub sidebar_bg: Hsla,
    pub panel_bg: Hsla,
    pub surface_1: Hsla,
    pub surface_2: Hsla,
    pub surface_3: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text_1: Hsla,
    pub text_2: Hsla,
    pub text_3: Hsla,
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub accent_border: Hsla,
    pub green: Hsla,
    pub amber: Hsla,
    pub red: Hsla,
    pub red_soft: Hsla,
    pub blue: Hsla,
    pub purple: Hsla,
    pub row_hover: Hsla,
    pub row_selected: Hsla,
    pub row_selected_inactive: Hsla,
    pub zebra_row: Hsla,
}

impl Tokens {
    pub fn compute(dark: bool, opacity: u8) -> Self {
        let eff_opacity = opacity.clamp(50, 100);
        let glass = eff_opacity < 100;
        let s = f32::from(eff_opacity - 50) / 50.0;

        if dark {
            // Portus Graphite dark palette — crisp neutral macOS dark glass
            const PANEL: u32 = 0x1c1d21;
            const CHROME: u32 = 0x1a1b1f;

            let tl = translucency_factor(eff_opacity);
            let fg1 = if glass {
                lift_dark_text(0xebebef, tl, 0.80)
            } else {
                0xebebef
            };
            let fg2 = if glass {
                lift_dark_text(0x9c9ea6, tl, 0.56)
            } else {
                0x9c9ea6
            };
            let fg3 = if glass {
                lift_dark_text(0x6e717c, tl, 0.38)
            } else {
                0x6e717c
            };

            #[cfg(test)]
            let island_a = if glass { 0.60 + s * 0.40 } else { 1.0 };
            let content_a = if glass { 0.66 + s * 0.34 } else { 1.0 };
            let panel_a = if glass { 0.94 } else { 1.0 };

            Self {
                is_dark: true,
                opacity: eff_opacity,
                chrome_bg: rgb_alpha(CHROME, content_a),
                #[cfg(test)]
                sidebar_bg: rgb_alpha(PANEL, island_a),
                panel_bg: rgb_alpha(PANEL, panel_a),
                surface_1: hsla(0.0, 0.0, 1.0, 0.045),
                surface_2: hsla(0.0, 0.0, 1.0, 0.08),
                surface_3: hsla(0.0, 0.0, 1.0, 0.13),
                border: hsla(0.0, 0.0, 1.0, 0.08),
                border_strong: hsla(0.0, 0.0, 1.0, 0.145),
                text_1: rgb(fg1).into(),
                text_2: rgb(fg2).into(),
                text_3: rgb(fg3).into(),
                accent: rgb(0x0a84ff).into(),
                accent_soft: rgb_alpha(0x0a84ff, 0.17),
                accent_border: rgb_alpha(0x0a84ff, 0.42),
                green: rgb(0x30d158).into(),
                amber: rgb(0xff9f0a).into(),
                red: rgb(0xff453a).into(),
                red_soft: rgb_alpha(0xff453a, 0.15),
                blue: rgb(0x0a84ff).into(),
                purple: rgb(0xbf5af2).into(),
                row_hover: hsla(0.0, 0.0, 1.0, 0.05),
                row_selected: rgb(0x0a84ff).into(),
                row_selected_inactive: hsla(0.0, 0.0, 1.0, 0.12),
                zebra_row: hsla(0.0, 0.0, 1.0, 0.018),
            }
        } else {
            // Portus Paper light palette — luminous frosted macOS glass
            const BG: u32 = 0xffffff;
            #[cfg(test)]
            const PANEL: u32 = 0xf4f5f8;
            const CHROME: u32 = 0xf5f6fa;

            #[cfg(test)]
            let island_a = if glass { 0.62 + s * 0.38 } else { 1.0 };
            let content_a = if glass { 0.68 + s * 0.32 } else { 1.0 };
            let panel_a = if glass { 0.95 } else { 1.0 };

            Self {
                is_dark: false,
                opacity: eff_opacity,
                chrome_bg: rgb_alpha(CHROME, content_a),
                #[cfg(test)]
                sidebar_bg: rgb_alpha(PANEL, island_a),
                panel_bg: rgb_alpha(BG, panel_a),
                surface_1: hsla(0.0, 0.0, 0.0, 0.032),
                surface_2: hsla(0.0, 0.0, 0.0, 0.058),
                surface_3: hsla(0.0, 0.0, 0.0, 0.095),
                border: hsla(0.0, 0.0, 0.0, 0.085),
                border_strong: hsla(0.0, 0.0, 0.0, 0.14),
                text_1: rgb(0x1d1f24).into(),
                text_2: rgb(0x4b505c).into(),
                text_3: rgb(0x767c8a).into(),
                accent: rgb(0x007aff).into(),
                accent_soft: rgb_alpha(0x007aff, 0.12),
                accent_border: rgb_alpha(0x007aff, 0.34),
                green: rgb(0x248a3d).into(),
                amber: rgb(0xb25000).into(),
                red: rgb(0xd70015).into(),
                red_soft: rgb_alpha(0xd70015, 0.10),
                blue: rgb(0x007aff).into(),
                purple: rgb(0x8944ab).into(),
                row_hover: hsla(0.0, 0.0, 0.0, 0.036),
                row_selected: rgb(0x007aff).into(),
                row_selected_inactive: hsla(0.0, 0.0, 0.0, 0.095),
                zebra_row: hsla(0.0, 0.0, 0.0, 0.018),
            }
        }
    }

    pub fn is_glass(&self) -> bool {
        self.opacity < 100
    }

    pub fn root_bg(&self) -> Hsla {
        if self.is_glass() {
            transparent_black()
        } else {
            self.chrome_bg
        }
    }

    /// Floating Liquid Glass island surface (sidebar, settings nav rail).
    pub fn glass_island_bg(&self) -> Hsla {
        if self.is_dark {
            if self.is_glass() {
                hsla(0.0, 0.0, 1.0, 0.055)
            } else {
                rgb(0x1f2025).into()
            }
        } else if self.is_glass() {
            hsla(0.0, 0.0, 1.0, 0.56)
        } else {
            rgb(0xf4f5f8).into()
        }
    }

    /// Main file pane & inspector card layered inside `chrome_bg`.
    pub fn workspace_card_bg(&self) -> Hsla {
        if self.is_dark {
            if self.is_glass() {
                hsla(222.0 / 360.0, 0.16, 0.08, 0.38)
            } else {
                rgb(0x141518).into()
            }
        } else if self.is_glass() {
            hsla(0.0, 0.0, 1.0, 0.66)
        } else {
            rgb(0xffffff).into()
        }
    }

    /// Translucent settings canvas that tracks opacity live.
    pub fn settings_canvas_bg(&self) -> Hsla {
        if !self.is_glass() {
            return if self.is_dark {
                rgb(0x16171b).into()
            } else {
                rgb(0xf5f6fa).into()
            };
        }
        let s = f32::from(self.opacity.clamp(50, 100) - 50) / 50.0;
        if self.is_dark {
            rgb_alpha(0x18191d, 0.68 + s * 0.32)
        } else {
            rgb_alpha(0xffffff, 0.54 + s * 0.46)
        }
    }

    /// Translucent glass capsule container (toolbar groups, tab rail, segmented controls).
    pub fn glass_capsule_bg(&self) -> Hsla {
        if self.is_dark {
            hsla(0.0, 0.0, 1.0, 0.07)
        } else {
            hsla(0.0, 0.0, 1.0, 0.64)
        }
    }

    /// Hover fill inside a glass capsule or floating island.
    pub fn glass_hover_pill(&self) -> Hsla {
        if self.is_dark {
            hsla(0.0, 0.0, 1.0, 0.115)
        } else {
            hsla(0.0, 0.0, 1.0, 0.82)
        }
    }

    /// Active/selected pill fill inside a glass capsule or floating island.
    pub fn glass_active_pill(&self) -> Hsla {
        if self.is_dark {
            hsla(0.0, 0.0, 1.0, 0.16)
        } else {
            hsla(0.0, 0.0, 1.0, 0.96)
        }
    }

    /// Subtle specular glass rim border.
    pub fn glass_rim(&self) -> Hsla {
        if self.is_dark {
            hsla(0.0, 0.0, 1.0, 0.13)
        } else {
            hsla(0.0, 0.0, 0.0, 0.075)
        }
    }

    /// Stronger specular rim for active pills, popovers, and modal cards.
    pub fn glass_rim_strong(&self) -> Hsla {
        if self.is_dark {
            hsla(0.0, 0.0, 1.0, 0.22)
        } else {
            hsla(0.0, 0.0, 0.0, 0.12)
        }
    }

    pub fn popover_bg(&self) -> Hsla {
        self.panel_bg
    }

    pub fn overlay_backdrop(&self) -> Hsla {
        if self.is_glass() {
            hsla(0.0, 0.0, 0.0, if self.is_dark { 0.34 } else { 0.14 })
        } else {
            hsla(0.0, 0.0, 0.0, if self.is_dark { 0.54 } else { 0.26 })
        }
    }
}

pub fn tokens() -> Tokens {
    Tokens::compute(is_dark(), effective_opacity())
}

// ---- Elevation shadows (two-tier Apple HIG glass shadows) -------------------

pub fn island_shadow() -> Vec<BoxShadow> {
    let dark = is_dark();
    vec![
        BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if dark { 0.22 } else { 0.055 }),
            offset: point(px(0.0), px(4.0)),
            blur_radius: px(16.0),
            spread_radius: px(-2.0),
        },
        BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if dark { 0.14 } else { 0.03 }),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(3.0),
            spread_radius: px(0.0),
        },
    ]
}

pub fn glass_shadow() -> Vec<BoxShadow> {
    let dark = is_dark();
    vec![
        BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if dark { 0.36 } else { 0.10 }),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(24.0),
            spread_radius: px(-4.0),
        },
        BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if dark { 0.20 } else { 0.05 }),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(4.0),
            spread_radius: px(0.0),
        },
    ]
}

pub fn modal_shadow() -> Vec<BoxShadow> {
    let dark = is_dark();
    vec![
        BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if dark { 0.56 } else { 0.20 }),
            offset: point(px(0.0), px(22.0)),
            blur_radius: px(56.0),
            spread_radius: px(-8.0),
        },
        BoxShadow {
            color: hsla(0.0, 0.0, 0.0, if dark { 0.32 } else { 0.08 }),
            offset: point(px(0.0), px(6.0)),
            blur_radius: px(16.0),
            spread_radius: px(-2.0),
        },
    ]
}

pub fn control_shadow() -> Vec<BoxShadow> {
    let dark = is_dark();
    vec![BoxShadow {
        color: hsla(0.0, 0.0, 0.0, if dark { 0.22 } else { 0.07 }),
        offset: point(px(0.0), px(1.0)),
        blur_radius: px(2.5),
        spread_radius: px(0.0),
    }]
}

// ---- Direct token accessors -------------------------------------------------

pub fn root_bg() -> Hsla {
    tokens().root_bg()
}

pub fn chrome_bg() -> Hsla {
    tokens().chrome_bg
}

pub fn glass_island_bg() -> Hsla {
    tokens().glass_island_bg()
}

pub fn workspace_card_bg() -> Hsla {
    tokens().workspace_card_bg()
}

pub fn settings_canvas_bg() -> Hsla {
    tokens().settings_canvas_bg()
}

pub fn glass_capsule_bg() -> Hsla {
    tokens().glass_capsule_bg()
}

pub fn glass_hover_pill() -> Hsla {
    tokens().glass_hover_pill()
}

pub fn glass_active_pill() -> Hsla {
    tokens().glass_active_pill()
}

pub fn glass_rim() -> Hsla {
    tokens().glass_rim()
}

pub fn glass_rim_strong() -> Hsla {
    tokens().glass_rim_strong()
}

pub fn popover_bg() -> Hsla {
    tokens().popover_bg()
}

pub fn overlay_backdrop() -> Hsla {
    tokens().overlay_backdrop()
}

pub fn surface_1() -> Hsla {
    tokens().surface_1
}

pub fn surface_2() -> Hsla {
    tokens().surface_2
}

pub fn surface_3() -> Hsla {
    tokens().surface_3
}

pub fn hairline() -> Hsla {
    tokens().border
}

pub fn hairline_strong() -> Hsla {
    tokens().border_strong
}

pub fn bg_raised() -> Hsla {
    tokens().glass_capsule_bg()
}

pub fn bg_hover() -> Hsla {
    tokens().glass_hover_pill()
}

pub fn bg_selected() -> Hsla {
    tokens().row_selected
}

pub fn bg_selected_inactive() -> Hsla {
    tokens().row_selected_inactive
}

pub fn row_hover() -> Hsla {
    tokens().row_hover
}

pub fn zebra_row() -> Hsla {
    tokens().zebra_row
}

/// Finder-style neutral translucent fill for rubber-band marquee selection.
pub fn marquee_fill() -> Hsla {
    if is_dark() {
        hsla(0.0, 0.0, 1.0, 0.10)
    } else {
        hsla(0.0, 0.0, 0.0, 0.075)
    }
}

/// Crisp 1px hairline border for rubber-band marquee selection.
pub fn marquee_border() -> Hsla {
    if is_dark() {
        hsla(0.0, 0.0, 1.0, 0.32)
    } else {
        hsla(0.0, 0.0, 0.0, 0.28)
    }
}

pub fn border() -> Hsla {
    tokens().border_strong
}

pub fn border_soft() -> Hsla {
    tokens().border
}

pub fn text() -> Hsla {
    tokens().text_1
}

pub fn text_muted() -> Hsla {
    tokens().text_2
}

pub fn text_faint() -> Hsla {
    tokens().text_3
}

pub fn accent() -> Hsla {
    tokens().accent
}

pub fn accent_soft() -> Hsla {
    tokens().accent_soft
}

pub fn accent_dim() -> Hsla {
    tokens().accent_border
}

pub fn green() -> Hsla {
    tokens().green
}

pub fn amber() -> Hsla {
    tokens().amber
}

pub fn red() -> Hsla {
    tokens().red
}

pub fn red_soft() -> Hsla {
    tokens().red_soft
}

pub fn blue() -> Hsla {
    tokens().blue
}

pub fn purple() -> Hsla {
    tokens().purple
}

pub const STATUS_HEIGHT: f32 = 26.0;

#[cfg(target_os = "macos")]
pub const MONO_FAMILY: &str = "SF Mono";
#[cfg(not(target_os = "macos"))]
pub const MONO_FAMILY: &str = "Menlo";

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Rgba;

    fn hsla_to_hex(c: Hsla) -> u32 {
        let rgba: Rgba = c.into();
        let r = (rgba.r * 255.0).round().clamp(0.0, 255.0) as u32;
        let g = (rgba.g * 255.0).round().clamp(0.0, 255.0) as u32;
        let b = (rgba.b * 255.0).round().clamp(0.0, 255.0) as u32;
        (r << 16) | (g << 8) | b
    }

    fn contrast_ratio(a: u32, b: u32) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn the_theme_preference_overrides_or_follows_the_system() {
        for os_dark in [true, false] {
            assert_eq!(effective_dark(ThemePref::System, os_dark), os_dark);
            assert!(effective_dark(ThemePref::Dark, os_dark));
            assert!(!effective_dark(ThemePref::Light, os_dark));
        }
    }

    #[test]
    fn row_heights_are_stored_as_whole_pixels() {
        set_row_height(34.0);
        assert_eq!(row_height(), 34.0);
        set_row_height(28.0);
        assert_eq!(row_height(), 28.0);
    }

    #[test]
    fn only_dark_appearances_pick_the_dark_palette() {
        assert!(is_dark_appearance(WindowAppearance::Dark));
        assert!(is_dark_appearance(WindowAppearance::VibrantDark));
        assert!(!is_dark_appearance(WindowAppearance::Light));
        assert!(!is_dark_appearance(WindowAppearance::VibrantLight));
    }

    #[test]
    fn glass_and_opaque_modes_behave_smoothly() {
        let dark_opaque = Tokens::compute(true, 100);
        assert!(!dark_opaque.is_glass());
        assert!((dark_opaque.chrome_bg.a - 1.0).abs() < f32::EPSILON);
        assert!((dark_opaque.root_bg().a - 1.0).abs() < f32::EPSILON);

        let dark_glass = Tokens::compute(true, 86);
        assert!(dark_glass.is_glass());
        assert_eq!(dark_glass.root_bg().a, 0.0);
        assert!(dark_glass.sidebar_bg.a < dark_glass.chrome_bg.a);
        assert!(dark_glass.chrome_bg.a < 1.0);

        let light_glass = Tokens::compute(false, 86);
        assert!(light_glass.is_glass());
        assert_eq!(light_glass.root_bg().a, 0.0);
        assert!(light_glass.glass_island_bg().a > 0.4);
    }

    #[test]
    fn dark_glass_text_remains_legible_at_min_opacity_over_bright_backdrop() {
        let bright_hud_backdrop = mix_rgb(0xffffff, 0x282828, 0.40);
        let t = Tokens::compute(true, 50);

        let eff_chrome = mix_rgb(bright_hud_backdrop, hsla_to_hex(t.chrome_bg), t.chrome_bg.a);
        let eff_island = mix_rgb(
            bright_hud_backdrop,
            hsla_to_hex(t.sidebar_bg),
            t.sidebar_bg.a,
        );

        assert!(contrast_ratio(hsla_to_hex(t.text_1), eff_chrome) >= 6.0);
        assert!(contrast_ratio(hsla_to_hex(t.text_2), eff_chrome) >= 4.5);
        assert!(contrast_ratio(hsla_to_hex(t.text_3), eff_chrome) >= 3.0);
        assert!(contrast_ratio(hsla_to_hex(t.text_2), eff_island) >= 3.5);
    }

    #[test]
    fn light_glass_remains_luminous_over_dark_backdrop() {
        let dark_window_behind = 0x18191d;
        let t = Tokens::compute(false, 70);
        let eff_base = mix_rgb(dark_window_behind, hsla_to_hex(t.chrome_bg), t.chrome_bg.a);
        let eff_island = mix_rgb(
            eff_base,
            hsla_to_hex(t.glass_island_bg()),
            t.glass_island_bg().a,
        );

        assert!(relative_luminance(eff_base) >= 0.50);
        assert!(relative_luminance(eff_island) >= 0.70);
        assert!(contrast_ratio(hsla_to_hex(t.text_1), eff_island) >= 9.0);
        assert!(contrast_ratio(hsla_to_hex(t.text_2), eff_island) >= 4.5);
    }
}
