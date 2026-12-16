//! Conservative foreground full-screen protection.
//!
//! Only the shell's own notification state is consulted: an exclusive
//! Direct3D full-screen app reports `QUNS_RUNNING_D3D_FULL_SCREEN`. Nothing is
//! hooked, injected or created here — no graphics device, no global input
//! hook, no DPI or focus change — so a windowed game, a borderless window and
//! an ordinary desktop never suppress the IME UI.
//!
//! The answer is cached briefly: probing happens on the popup timers, never per
//! key stroke or paint, and a game starting or closing is noticed within
//! [`CACHE`].
//!
//! `wubi-ai.exe` watches browser selections with the same policy, so this file
//! is included by both binaries (like `ai_panel.rs`).

use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::Win32::UI::Shell::SHQueryUserNotificationState;

/// Long enough to stay out of any busy loop, short enough to recover right
/// after a game exits.
const CACHE: Duration = Duration::from_millis(700);
/// `QUNS_RUNNING_D3D_FULL_SCREEN`.
const D3D_FULL_SCREEN: u32 = 3;

/// Only exclusive Direct3D full screen suppresses; an unknown answer does not.
fn suppresses(state: Option<u32>) -> bool {
    state == Some(D3D_FULL_SCREEN)
}

struct Cached {
    at: Option<Instant>,
    value: bool,
}

impl Cached {
    /// The cached answer while it is fresh, otherwise one query.
    fn get(&mut self, now: Instant, ttl: Duration, query: impl FnOnce() -> bool) -> bool {
        if let Some(at) = self.at {
            if now.saturating_duration_since(at) < ttl {
                return self.value;
            }
        }
        let value = query();
        self.at = Some(now);
        self.value = value;
        value
    }
}

thread_local! {
    static STATE: RefCell<Cached> = const { RefCell::new(Cached { at: None, value: false }) };
}

fn query() -> Option<u32> {
    unsafe {
        SHQueryUserNotificationState()
            .ok()
            .map(|state| state.0 as u32)
    }
}

/// True while the foreground app is an exclusive Direct3D full-screen app.
/// Non-essential popups (status bar, selection button) stay hidden then, and
/// come back on their own once the app is windowed or closed.
pub fn suppress() -> bool {
    // Tests pin the shell's answer instead of probing it; nothing is compiled
    // into the shipped binaries.
    #[cfg(test)]
    {
        if let Some(simulated) = SIMULATED.with_borrow(|state| *state) {
            return simulated;
        }
    }
    STATE.with_borrow_mut(|cache| cache.get(Instant::now(), CACHE, || suppresses(query())))
}

#[cfg(test)]
thread_local! {
    /// Stand-in for the shell's answer; `None` means "ask the shell".
    static SIMULATED: RefCell<Option<bool>> = const { RefCell::new(None) };
}

/// Pins [`suppress()`] to a simulated game for as long as it lives: `true`
/// while the exclusive Direct3D full-screen game runs, `false` once it is
/// windowed or closed. Dropping restores the real shell query.
#[cfg(test)]
pub(crate) struct SimulatedFullScreen;

#[cfg(test)]
impl SimulatedFullScreen {
    pub(crate) fn new(fullscreen: bool) -> Self {
        SIMULATED.with_borrow_mut(|state| *state = Some(fullscreen));
        Self
    }
}

#[cfg(test)]
impl Drop for SimulatedFullScreen {
    fn drop(&mut self) {
        SIMULATED.with_borrow_mut(|state| *state = None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exclusive_d3d_full_screen_is_suppressed() {
        // QUNS_NOT_PRESENT, BUSY, PRESENTATION_MODE, ACCEPTS_NOTIFICATIONS,
        // QUIET_TIME, APP and anything newer stay normal.
        for state in [1, 2, 4, 5, 6, 7, 8, 99] {
            assert!(!suppresses(Some(state)), "state {state}");
        }
        assert!(suppresses(Some(3)));
        // A failed query must never hide the IME UI.
        assert!(!suppresses(None));
    }

    #[test]
    fn repeated_checks_reuse_one_answer_until_the_cache_expires() {
        let start = Instant::now();
        let mut cache = Cached { at: None, value: false };
        let mut calls = 0;
        for tick in 0..20 {
            let now = start + Duration::from_millis(tick * 25);
            assert!(cache.get(now, CACHE, || {
                calls += 1;
                true
            }));
        }
        assert_eq!(calls, 1, "probing must not call the shell every tick");
        assert!(cache.get(start + CACHE, CACHE, || {
            calls += 1;
            true
        }));
        assert_eq!(calls, 2);
        // Leaving the game restores the popups on the next tick.
        assert!(!cache.get(start + CACHE * 2, CACHE, || {
            calls += 1;
            false
        }));
        assert_eq!(calls, 3);
    }

    /// Regression: a simulated exclusive full-screen game pins `suppress()` to
    /// exactly what the shell reports for `QUNS_RUNNING_D3D_FULL_SCREEN`, and
    /// leaving the game clears it without a real game or a shell probe.
    #[test]
    fn simulated_full_screen_suppresses_until_the_game_closes() {
        {
            let _game = SimulatedFullScreen::new(true);
            assert_eq!(suppress(), suppresses(Some(D3D_FULL_SCREEN)));
            assert!(suppress());
        }
        {
            let _windowed = SimulatedFullScreen::new(false);
            assert!(!suppress(), "a windowed game must restore the popups");
        }
        // The pin lasts exactly as long as its guard: the next probe is real.
        assert!(SIMULATED.with_borrow(|state| state.is_none()));
    }
}
