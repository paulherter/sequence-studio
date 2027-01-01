//! The window's display link at the content rate: the ask. While playing, the window asks the system for the rate the
//! picture changes at (`CADisplayLink.preferredFrameRateRange`; the decision is `sq_playback::engine::content_rate`), so
//! a ProMotion panel may follow it. The link's ticks are reported, but the window does not rely on them: a view's link is
//! silent while its window is covered (measured: 0 callbacks in 30 s, notes/proof/b4b3-content-link-2811), so the draws
//! start on the CVDisplayLink's refreshes (`system_watch::DisplayLink`). The old Swift app drew on a `CAMetalDisplayLink`
//! of the picture's own layer; wgpu owns the layer's drawables here.

use crate::glass::instant_of;
use objc2::encode::{Encode, Encoding};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::Instant;

/// `CAFrameRateRange`.
#[repr(C)]
#[derive(Clone, Copy)]
struct FrameRateRange {
    minimum: f32,
    maximum: f32,
    preferred: f32,
}

// SAFETY: the layout and encoding of QuartzCore's `CAFrameRateRange` (three floats).
unsafe impl Encode for FrameRateRange {
    const ENCODING: Encoding = Encoding::Struct("CAFrameRateRange", &[f32::ENCODING, f32::ENCODING, f32::ENCODING]);
}

type OnTick = Box<dyn Fn(Instant, Instant) + Send + Sync>;
/// One link per process (the main window's): its tick handler.
static ON_TICK: OnceLock<OnTick> = OnceLock::new();

extern "C-unwind" fn tick(_this: &AnyObject, _cmd: Sel, link: *mut AnyObject) {
    if link.is_null() {
        return;
    }
    // SAFETY: `link` is the live CADisplayLink calling its target; both are getters (seconds of the mach clock).
    let (at, target): (f64, f64) = unsafe { (msg_send![link, timestamp], msg_send![link, targetTimestamp]) };
    if let (Some(on_tick), Some(at), Some(target)) = (ON_TICK.get(), instant_of(at), instant_of(target)) {
        on_tick(at, target);
    }
}

fn target_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"SQContentLinkTarget", class!(NSObject))?;
        // SAFETY: the method takes the link (an object) and returns nothing, as `tick` is declared.
        unsafe { builder.add_method(sel!(tick:), tick as extern "C-unwind" fn(_, _, _)) };
        Some(builder.register())
    })
}

/// A paused `CADisplayLink` of the window's view on the main run loop. Main thread only.
pub struct ContentLink {
    link: Retained<AnyObject>,
    _target: Retained<AnyObject>,
}

// SAFETY: created, messaged and dropped on the main thread only (it lives in the window loop's state).
unsafe impl Send for ContentLink {}

impl ContentLink {
    /// A link for the display of `ns_view` (the window's `NSView`), paused. Each tick calls `on_tick(at, target)` on the
    /// main thread: the vsync the tick ran at and the time its frame reaches the glass. `None`: the system has no view
    /// links (before macOS 14) or a link already exists.
    pub fn start(
        ns_view: *mut c_void,
        on_tick: impl Fn(Instant, Instant) + Send + Sync + 'static,
    ) -> Option<ContentLink> {
        if ns_view.is_null() {
            return None;
        }
        let view = ns_view as *mut AnyObject;
        // SAFETY: `view` is the window's live NSView (the caller holds the window); the selector is checked first.
        let has: bool = unsafe { msg_send![view, respondsToSelector: sel!(displayLinkWithTarget:selector:)] };
        if !has || ON_TICK.set(Box::new(on_tick)).is_err() {
            return None;
        }
        let class = target_class()?;
        // SAFETY: plain object creation; `new` returns an owned object. The link retains its target; it is added to the
        // main run loop in the common modes (it also ticks during menu tracking and live resize) and starts paused.
        unsafe {
            let target: *mut AnyObject = msg_send![class, new];
            let target = Retained::from_raw(target)?;
            let link: *mut AnyObject = msg_send![view, displayLinkWithTarget: &*target, selector: sel!(tick:)];
            let link = Retained::retain(link)?;
            let _: () = msg_send![&*link, setPaused: true];
            let run_loop: *mut AnyObject = msg_send![class!(NSRunLoop), mainRunLoop];
            let mode: *mut AnyObject =
                msg_send![class!(NSString), stringWithUTF8String: c"kCFRunLoopCommonModes".as_ptr()];
            if run_loop.is_null() || mode.is_null() {
                return None;
            }
            let _: () = msg_send![&*link, addToRunLoop: run_loop, forMode: mode];
            Some(ContentLink { link, _target: target })
        }
    }

    /// Runs the link in the frame rate range `(minimum, maximum, preferred)` Hz, or pauses it (`None`).
    pub fn set_rate(&self, range: Option<(f32, f32, f32)>) {
        // SAFETY: setters of the live link, main thread.
        unsafe {
            match range {
                Some((minimum, maximum, preferred)) => {
                    let r = FrameRateRange { minimum, maximum, preferred };
                    let _: () = msg_send![&*self.link, setPreferredFrameRateRange: r];
                    let _: () = msg_send![&*self.link, setPaused: false];
                }
                None => {
                    let _: () = msg_send![&*self.link, setPaused: true];
                }
            }
        }
    }
}

impl Drop for ContentLink {
    fn drop(&mut self) {
        // SAFETY: removes the link from its run loop and releases its target.
        unsafe {
            let _: () = msg_send![&*self.link, invalidate];
        }
    }
}
