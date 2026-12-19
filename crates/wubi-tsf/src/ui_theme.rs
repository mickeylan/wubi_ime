//! Appearance bridge for the non-activating popups.
//!
//! The palette itself lives in `wubi-settings` (`theme.rs`); this module only
//! maps the appearance stored by the settings app (`SettingsTheme`) and
//! Windows' own app theme onto it. The answer is cached, and the registry is
//! read at most once per [`REFRESH_INTERVAL`], so no key or paint path reads
//! the registry repeatedly.
//!
//! `wubi-ai.exe` shows the shared result panel too, so this file is included
//! by both binaries (like `ai_panel.rs`).

#[allow(dead_code)]
#[path = "../../wubi-settings/src/theme.rs"]
mod theme;

use std::cell::Cell;
use std::ffi::c_void;
use std::time::{Duration, Instant};
use theme::{ThemeMode, LIGHT};
use theme::DARK as DARK_PALETTE;
pub use theme::Palette;
use windows::core::HSTRING;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

/// Value the settings app writes for its appearance choice.
pub(crate) const THEME_VALUE: &str = "SettingsTheme";
const SETTINGS_KEY: &str = r"Software\WubiIME\Settings";
const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const PERSONALIZE_VALUE: &str = "AppsUseLightTheme";
/// While the user keeps changing selections, popups still pick up a theme
/// change within this interval; otherwise the registry is untouched.
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

thread_local! {
    static DARK_MODE: Cell<bool> = const { Cell::new(false) };
    static READ_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn read_dword(key: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value)
}

/// Resolves the saved choice against Windows' app theme. A missing value
/// means "follow system" and an unreadable theme means light, matching the
/// settings app.
fn resolves_dark(setting: Option<u32>, apps_use_light: Option<u32>) -> bool {
    ThemeMode::from_setting(setting.unwrap_or(0))
        .is_dark(apps_use_light.is_some_and(|value| value == 0))
}

/// The palette for a resolved appearance.
pub fn palette_for(dark: bool) -> &'static Palette {
    if dark {
        &DARK_PALETTE
    } else {
        &LIGHT
    }
}

pub fn is_dark() -> bool {
    DARK_MODE.with(Cell::get)
}

/// The palette currently in use; never touches the registry itself.
#[allow(dead_code)]
pub fn palette() -> &'static Palette {
    palette_for(is_dark())
}

/// Re-reads the saved appearance. Call on activation and whenever the thread
/// gains the focus, i.e. after the user leaves the settings app.
pub fn refresh() {
    DARK_MODE.with(|slot| {
        slot.set(resolves_dark(
            read_dword(SETTINGS_KEY, THEME_VALUE),
            read_dword(PERSONALIZE_KEY, PERSONALIZE_VALUE),
        ))
    });
    READ_AT.with(|slot| slot.set(Some(Instant::now())));
}

/// Refreshes at most once per [`REFRESH_INTERVAL`]; used when a popup is
/// shown, which is not a per-key or per-paint path.
pub fn refresh_if_stale() {
    let now = Instant::now();
    let stale = READ_AT.with(|slot| {
        slot.get()
            .is_none_or(|at| now.saturating_duration_since(at) >= REFRESH_INTERVAL)
    });
    if stale {
        refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_choice_wins_and_system_follows_windows() {
        assert!(!resolves_dark(Some(1), Some(0)), "forced light stays light");
        assert!(resolves_dark(Some(2), Some(1)), "forced dark stays dark");
        assert!(!resolves_dark(Some(0), Some(1)));
        assert!(resolves_dark(Some(0), Some(0)));
        // Unknown setting and unreadable system theme fall back to light.
        assert!(!resolves_dark(Some(9), Some(1)));
        assert!(!resolves_dark(None, None));
        assert!(!resolves_dark(None, Some(1)));
        assert!(resolves_dark(None, Some(0)));
    }

    #[test]
    fn palettes_are_the_shared_jade_sets() {
        let light = palette_for(false);
        let dark = palette_for(true);
        for (actual, expected) in [(light, &LIGHT), (dark, &DARK_PALETTE)] {
            assert_eq!(actual.canvas, expected.canvas);
            assert_eq!(actual.surface, expected.surface);
            assert_eq!(actual.text, expected.text);
            assert_eq!(actual.accent, expected.accent);
        }
        assert_eq!(
            (palette().canvas, palette().accent),
            (palette_for(is_dark()).canvas, palette_for(is_dark()).accent)
        );
        // The popups use the same accent as the settings chrome.
        assert_ne!(light.accent, dark.accent);
    }
}
