//! Pure, Win32-free visual tokens shared by the settings windows.
//!
//! The module deliberately contains no `windows` imports: the palette,
//! DPI helpers and theme-mode resolution can be reused by another desktop
//! front-end (or tested on any host) without pulling in the Win32 bindings.

/// A colour in sRGB, stored as red, green, blue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// Builds a colour from a `0xRRGGBB` literal.
    pub const fn hex(value: u32) -> Self {
        Self(
            ((value >> 16) & 0xFF) as u8,
            ((value >> 8) & 0xFF) as u8,
            (value & 0xFF) as u8,
        )
    }

    /// The `COLORREF` layout used by GDI: `0x00BBGGRR`.
    pub const fn colorref(self) -> u32 {
        ((self.2 as u32) << 16) | ((self.1 as u32) << 8) | self.0 as u32
    }

    /// Relative luminance (WCAG 2.1).
    #[allow(dead_code)]
    pub fn luminance(self) -> f32 {
        fn channel(value: u8) -> f32 {
            let value = value as f32 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.0) + 0.7152 * channel(self.1) + 0.0722 * channel(self.2)
    }

    /// WCAG contrast ratio against another colour, from 1.0 to 21.0.
    #[allow(dead_code)]
    pub fn contrast(self, other: Self) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        let (light, dark) = if a > b { (a, b) } else { (b, a) };
        (light + 0.05) / (dark + 0.05)
    }
}

/// One complete light or dark colour set.
///
/// The accents are the 牧龙 jade/cyan family; every other token stays a
/// neutral so the accent keeps meaning "selected" or "primary action".
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Window background behind the cards.
    pub canvas: Rgb,
    /// Persistent left navigation rail.
    pub sidebar: Rgb,
    /// Elevated card / field background.
    pub surface: Rgb,
    /// Slightly recessed surface (editable field, pressed button).
    pub surface_alt: Rgb,
    /// Hairline card border.
    pub border: Rgb,
    /// Stronger border for focused or outlined elements.
    pub border_strong: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    pub accent: Rgb,
    pub accent_hover: Rgb,
    /// Pale jade wash behind the selected navigation row.
    pub accent_soft: Rgb,
    /// Accent colour that is legible on `accent_soft`.
    pub accent_text: Rgb,
    pub danger: Rgb,
    pub danger_soft: Rgb,
}

/// Light Fluent-inspired palette with a warm neutral canvas.
pub const LIGHT: Palette = Palette {
    canvas: Rgb::hex(0xF2F5F4),
    sidebar: Rgb::hex(0xFAFCFB),
    surface: Rgb::hex(0xFFFFFF),
    surface_alt: Rgb::hex(0xF6F9F8),
    border: Rgb::hex(0xE1E8E5),
    border_strong: Rgb::hex(0xCBD8D3),
    text: Rgb::hex(0x17211F),
    text_muted: Rgb::hex(0x5F6F6A),
    accent: Rgb::hex(0x0E9C8B),
    accent_hover: Rgb::hex(0x0B8476),
    accent_soft: Rgb::hex(0xE2F3EF),
    accent_text: Rgb::hex(0x08645B),
    danger: Rgb::hex(0xC0463A),
    danger_soft: Rgb::hex(0xFBEDEA),
};

/// Dark palette: deep green-grey chrome, lifted card surfaces.
pub const DARK: Palette = Palette {
    canvas: Rgb::hex(0x141A19),
    sidebar: Rgb::hex(0x1A2221),
    surface: Rgb::hex(0x202927),
    surface_alt: Rgb::hex(0x1B2322),
    border: Rgb::hex(0x2F3B38),
    border_strong: Rgb::hex(0x40504B),
    text: Rgb::hex(0xEAF2F0),
    text_muted: Rgb::hex(0xA2B1AC),
    accent: Rgb::hex(0x3FC7B5),
    accent_hover: Rgb::hex(0x62D8C9),
    accent_soft: Rgb::hex(0x1D3935),
    accent_text: Rgb::hex(0x8BE6DA),
    danger: Rgb::hex(0xE08377),
    danger_soft: Rgb::hex(0x352321),
};

/// The user's appearance preference, persisted as a DWORD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ThemeMode {
    System = 0,
    Light = 1,
    Dark = 2,
}

impl ThemeMode {
    #[allow(dead_code)]
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// Unknown values safely fall back to following Windows.
    pub const fn from_setting(value: u32) -> Self {
        match value {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }

    pub const fn setting(self) -> u32 {
        self as u32
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }

    /// Cycles system → light → dark → system.
    pub const fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    /// Whether the resolved appearance is dark.
    pub const fn is_dark(self, system_is_dark: bool) -> bool {
        match self {
            Self::System => system_is_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    /// The palette for this preference and an observed Windows setting.
    #[allow(dead_code)]
    pub fn palette(self, system_is_dark: bool) -> &'static Palette {
        if self.is_dark(system_is_dark) {
            &DARK
        } else {
            &LIGHT
        }
    }

    /// Label for the navigation footer, e.g. `外观：跟随系统`.
    pub fn footer_label(self) -> String {
        format!("外观：{}", self.label())
    }
}

/// Scales the 96-DPI design grid to the window's display.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    scale: f32,
}

impl Metrics {
    /// `dpi / 96`, clamped so a bogus query cannot collapse the layout.
    pub fn from_dpi(dpi: u32) -> Self {
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        Self { scale: scale.clamp(0.75, 4.0) }
    }

    #[allow(dead_code)]
    pub const fn from_scale(scale: f32) -> Self {
        Self { scale }
    }

    pub const fn scale(self) -> f32 {
        self.scale
    }

    /// One design-grid value in physical pixels.
    pub fn px(self, value: i32) -> i32 {
        (value as f32 * self.scale).round() as i32
    }

    /// One design-grid size, never rounded down to zero.
    #[allow(dead_code)]
    pub fn size(self, value: i32) -> i32 {
        self.px(value).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorref_uses_the_gdi_byte_order() {
        let jade = Rgb::hex(0x0E9C8B);
        assert_eq!(jade, Rgb(0x0E, 0x9C, 0x8B));
        assert_eq!(jade.colorref(), 0x008B_9C_0E);
    }

    #[test]
    fn both_palettes_keep_body_text_and_accents_legible() {
        for palette in [LIGHT, DARK] {
            assert!(
                palette.text.contrast(palette.canvas) >= 7.0,
                "body text on canvas: {:.2}",
                palette.text.contrast(palette.canvas)
            );
            assert!(
                palette.text.contrast(palette.surface) >= 7.0,
                "body text on card: {:.2}",
                palette.text.contrast(palette.surface)
            );
            assert!(
                palette.text_muted.contrast(palette.surface) >= 4.5,
                "muted text on card: {:.2}",
                palette.text_muted.contrast(palette.surface)
            );
            assert!(
                palette.accent_text.contrast(palette.accent_soft) >= 4.5,
                "selected navigation text: {:.2}",
                palette.accent_text.contrast(palette.accent_soft)
            );
            assert!(palette.surface != palette.canvas, "cards need elevation");
            assert!(palette.border != palette.surface, "cards need a hairline");
        }
    }

    #[test]
    fn theme_mode_follows_system_or_forces_an_appearance() {
        assert!(ThemeMode::System.is_dark(true));
        assert!(!ThemeMode::System.is_dark(false));
        assert!(!ThemeMode::Light.is_dark(true));
        assert!(ThemeMode::Dark.is_dark(false));
        assert_eq!(ThemeMode::System.next(), ThemeMode::Light);
        assert_eq!(ThemeMode::Light.next(), ThemeMode::Dark);
        assert_eq!(ThemeMode::Dark.next(), ThemeMode::System);
        assert_eq!(ThemeMode::from_setting(99), ThemeMode::System);
        assert_eq!(ThemeMode::from_setting(2), ThemeMode::Dark);
        assert_eq!(ThemeMode::Dark.footer_label(), "外观：深色");
        assert_eq!(ThemeMode::Dark.palette(false).canvas, DARK.canvas);
    }

    #[test]
    fn metrics_round_dpi_values_without_collapsing() {
        let m = Metrics::from_dpi(120);
        assert_eq!(m.px(10), 13);
        assert_eq!(m.px(20), 25);
        assert_eq!(Metrics::from_dpi(0).px(20), 20);
        assert_eq!(Metrics::from_scale(0.0).size(1), 1);
    }
}
