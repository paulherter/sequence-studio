// SPDX-License-Identifier: GPL-3.0-or-later
//! One present per picture while playing. The shared core decides the rate (`sq_playback::engine::content_rate`); the
//! platform asks the display for it and the window draws once per picture, for a named glass time, instead of once per
//! panel refresh (where every turn longer than a refresh moves a frame by one refresh).
//! Mac: the ask is a `CADisplayLink` frame rate range on the window's view (`sq_platform_mac::ContentLink`); the times
//! come from the display's refresh callback (`display_refresh`, a CVDisplayLink), because the view's link is silent while
//! the window is covered and its rate is a wish. shortcut: Windows and Linux have no refresh feed here and keep the timer;
//! feed `display_refresh` from DXGI frame statistics / Wayland frame callbacks and map the ask to a VRR hint.
//! `SQ_CONTENT_LINK=0` turns it off (A/B).

use sq_playback::engine::content_rate::DisplayRate;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};

/// Microseconds between two pictures while a content rate is applied (0: none).
static WANT_US: AtomicI64 = AtomicI64::new(0);
/// The glass time of the refresh the newest draw was started on, and the slot that draw presents for.
static LAST_TARGET_US: AtomicI64 = AtomicI64::new(i64::MIN);
static SLOT_US: AtomicI64 = AtomicI64::new(0);
static PENDING: AtomicBool = AtomicBool::new(false);
/// Refreshes seen and refreshes that started a draw since the rate was applied (the report of a play).
static REFRESHES: AtomicI64 = AtomicI64::new(0);
static STARTED: AtomicI64 = AtomicI64::new(0);
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// The display refreshes: the frame prepared now reaches the glass at `target_us` (the display timing's epoch), the panel
/// refreshes every `interval_us`. Any thread. While a content rate is applied, every refresh one content interval after
/// the last starts a draw: its frame shows one content interval after this refresh's vsync, so the turn has a whole frame
/// of time and every frame is held the same number of refreshes.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn display_refresh(target_us: i64, interval_us: i64) {
    let content = WANT_US.load(Ordering::Acquire);
    if content <= 0 || interval_us <= 0 {
        return;
    }
    REFRESHES.fetch_add(1, Ordering::Relaxed);
    let last = LAST_TARGET_US.load(Ordering::Relaxed);
    let slack = interval_us.min(content) / 2;
    if last != i64::MIN && target_us >= last && target_us - last < content - slack {
        return;
    }
    LAST_TARGET_US.store(target_us, Ordering::Relaxed);
    SLOT_US.store((target_us - interval_us + content).max(target_us), Ordering::Relaxed);
    STARTED.fetch_add(1, Ordering::Relaxed);
    PENDING.store(true, Ordering::Release);
    if let Some(wake) = WAKE.get() {
        wake();
    }
}

/// `slot_us` moved onto the vsync grid the glass really shows (`glass_us` is a recent present timestamp): the refresh
/// callback's times and the glass may differ by a constant, and a present is timed half a refresh before its slot.
fn on_glass_grid(slot_us: i64, glass_us: Option<i64>, refresh_us: i64) -> i64 {
    match glass_us {
        Some(g) if refresh_us > 0 => g + (slot_us - g + refresh_us / 2).div_euclid(refresh_us) * refresh_us,
        _ => slot_us,
    }
}

pub struct ContentPacing {
    enabled: bool,
    applied: DisplayRate,
    applied_at: Instant,
    last_tick: Option<Instant>,
    drawn: i64,
    tried: bool,
    #[cfg(target_os = "macos")]
    link: Option<sq_platform_mac::ContentLink>,
}

impl Default for ContentPacing {
    fn default() -> ContentPacing {
        ContentPacing {
            enabled: cfg!(target_os = "macos") && !std::env::var("SQ_CONTENT_LINK").is_ok_and(|v| v == "0"),
            applied: DisplayRate::Interactive,
            applied_at: Instant::now(),
            last_tick: None,
            drawn: 0,
            tried: false,
            #[cfg(target_os = "macos")]
            link: None,
        }
    }
}

impl ContentPacing {
    /// Applies the rate the core asks for (every loop turn; a change reaches the display once). `wake` wakes the window
    /// loop from the refresh callback.
    pub fn request(
        &mut self,
        window: &winit::window::Window,
        rate: DisplayRate,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        if !self.enabled || (rate == self.applied && self.tried) {
            return;
        }
        if !self.tried {
            if rate == DisplayRate::Interactive {
                return;
            }
            self.tried = true;
            let _ = WAKE.set(Box::new(wake));
            self.start(window);
        }
        if self.applied != DisplayRate::Interactive {
            // One line per play: what the display gave.
            sq_os::errln!(
                "content rate: {} refreshes in {:.1} s, {} draws started, {} drawn",
                REFRESHES.load(Ordering::Relaxed),
                self.applied_at.elapsed().as_secs_f64(),
                STARTED.load(Ordering::Relaxed),
                self.drawn
            );
        }
        WANT_US.store(0, Ordering::Release);
        PENDING.store(false, Ordering::Release);
        REFRESHES.store(0, Ordering::Relaxed);
        STARTED.store(0, Ordering::Relaxed);
        LAST_TARGET_US.store(i64::MIN, Ordering::Relaxed);
        self.drawn = 0;
        self.applied = rate;
        self.applied_at = Instant::now();
        self.last_tick = None;
        WANT_US.store(rate.content_interval_us().unwrap_or(0), Ordering::Release);
        #[cfg(target_os = "macos")]
        if let Some(link) = &self.link {
            link.set_rate(match rate {
                DisplayRate::Content(r) => Some((r.minimum, r.maximum, r.preferred)),
                DisplayRate::Interactive => None,
            });
        }
        sq_os::errln!("content rate: {rate:?}");
    }

    #[cfg(target_os = "macos")]
    fn start(&mut self, window: &winit::window::Window) {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = window.window_handle() else { return };
        let RawWindowHandle::AppKit(h) = handle.as_raw() else { return };
        // The view's link only carries the ask (its ticks stop while the window is covered).
        self.link = sq_platform_mac::ContentLink::start(h.ns_view.as_ptr().cast(), |_, _| {});
        if self.link.is_none() {
            sq_os::errln!("content rate: the display cannot be asked (no view link)");
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn start(&mut self, _window: &winit::window::Window) {}

    /// Microseconds between two pictures while a content rate is applied.
    fn content_us(&self) -> Option<i64> {
        if self.enabled { self.applied.content_interval_us() } else { None }
    }

    /// Whether the refresh callback paces the presents now: a content rate is applied and refreshes arrive (a display
    /// that went silent gives the presents back to the timer).
    pub fn drives(&self, now: Instant) -> bool {
        let Some(content) = self.content_us() else { return false };
        let patience = Duration::from_micros(u64::try_from(content).unwrap_or(0) * 4).max(Duration::from_millis(150));
        now.saturating_duration_since(self.last_tick.unwrap_or(self.applied_at)) <= patience
    }

    /// How long the loop sleeps at most while it waits for the next draw's refresh.
    pub fn watchdog(&self) -> Duration {
        Duration::from_micros(u64::try_from(self.content_us().unwrap_or(33_333)).unwrap_or(33_333) * 2)
    }

    /// The draw this turn makes, once: the glass time of its frame (on the grid of `glass_us`, a recent present
    /// timestamp; the panel refreshes every `refresh_us`) and the interval to the next (us, the display timing's epoch).
    pub fn take_tick(&mut self, now: Instant, glass_us: Option<i64>, refresh_us: i64) -> Option<(i64, i64)> {
        let content = self.content_us()?;
        if !PENDING.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.last_tick = Some(now);
        self.drawn += 1;
        Some((on_glass_grid(SLOT_US.load(Ordering::Relaxed), glass_us, refresh_us), content))
    }
}

#[cfg(test)]
mod tests {
    use super::on_glass_grid;

    #[test]
    fn a_slot_moves_to_the_nearest_vsync_of_the_glass_grid() {
        // The glass grid is 3 ms after the callback's: the slot follows it, forward or back, whole refreshes from a glass time.
        assert_eq!(on_glass_grid(100_000, Some(53_003), 8_333), 53_003 + 6 * 8_333);
        assert_eq!(on_glass_grid(100_000, Some(100_004 - 12 * 8_333), 8_333), 100_004);
        assert_eq!(on_glass_grid(100_000, None, 8_333), 100_000);
    }
}
