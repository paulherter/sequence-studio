//! Real present timestamps of the window's CAMetalLayer: when each drawable reached the glass (`MTLDrawable.presentedTime`).
//! wgpu acquires and presents the drawables itself and gives no handle to them, so `nextDrawable` of the window's layer is
//! wrapped once: each drawable it returns gets a presented handler, which reports `(sequence number, time)`. The sequence
//! number counts the layer's acquisitions, so the window can tell which present a time belongs to.
//!
//! Scheduled presents: wgpu presents through `-[MTLCommandBuffer presentDrawable:]` and gives no way to say when. The window
//! names the earliest time of its next present ([`set_present_not_before`]); the wrapped `presentDrawable:` of the
//! command-buffer class then calls `presentDrawable:atTime:` instead, so the system shows the drawable at the vsync of its
//! slot and not at the first one it is ready for.

use block2::RcBlock;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{msg_send, sel};
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[repr(C)]
struct MachTimebase {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut MachTimebase) -> c_int;
    fn mach_absolute_time() -> u64;
}

type PresentDrawable = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);

/// Mach seconds (`f64` bits) the next present must not show before; 0: none. Taken by the next `presentDrawable:`.
static NOT_BEFORE: AtomicU64 = AtomicU64::new(0);
/// `SQ_PRESENT_SCHEDULE=1`: the slot-model schedule may set a time ([`set_present_not_before`]).
static SCHEDULE_OPT_IN: AtomicBool = AtomicBool::new(false);
static PRESENT_ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

type NextDrawable = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject;

/// The wrapped layer's address (0: none) and the method this wrapper replaced.
static LAYER: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

struct Hooks {
    acquired: Box<dyn Fn() -> u64 + Send + Sync>,
    presented: Arc<dyn Fn(u64, Instant) + Send + Sync>,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();
/// Keeps the wrapped layer alive (see `install_glass_clock`).
struct KeptLayer(#[allow(dead_code)] objc2::rc::Retained<AnyObject>);
// SAFETY: only held, never messaged, from any thread.
unsafe impl Send for KeptLayer {}
static KEPT: std::sync::Mutex<Option<KeptLayer>> = std::sync::Mutex::new(None);
static FIRST_REPORTED: AtomicBool = AtomicBool::new(false);

/// `presentedTime` (seconds of the mach clock) as an `Instant`.
pub(crate) fn instant_of(media_secs: f64) -> Option<Instant> {
    let mut base = MachTimebase { numer: 0, denom: 0 };
    // SAFETY: plain mach calls.
    let ticks = unsafe {
        mach_timebase_info(&mut base);
        mach_absolute_time()
    };
    if base.denom == 0 {
        return None;
    }
    let now_secs = ticks as f64 * f64::from(base.numer) / f64::from(base.denom) / 1e9;
    let now = Instant::now();
    let delta = media_secs - now_secs;
    if delta >= 0.0 {
        now.checked_add(Duration::from_secs_f64(delta))
    } else {
        now.checked_sub(Duration::from_secs_f64(-delta))
    }
}

/// An `Instant` as seconds of the mach clock (the inverse of [`instant_of`]).
fn media_secs_of(at: Instant) -> Option<f64> {
    let mut base = MachTimebase { numer: 0, denom: 0 };
    // SAFETY: plain mach calls.
    let ticks = unsafe {
        mach_timebase_info(&mut base);
        mach_absolute_time()
    };
    if base.denom == 0 {
        return None;
    }
    let now_secs = ticks as f64 * f64::from(base.numer) / f64::from(base.denom) / 1e9;
    let now = Instant::now();
    let delta = if at >= now { at.duration_since(now).as_secs_f64() } else { -now.duration_since(at).as_secs_f64() };
    Some(now_secs + delta)
}

/// The next present of the window shows no earlier than `at` (`None`: at once). Set right before the window's present;
/// the present takes it, so it never reaches another present. A no-op until the glass clock is installed.
pub fn set_present_not_before(at: Option<Instant>) {
    if at.is_some() && !SCHEDULE_OPT_IN.load(Ordering::Relaxed) {
        return;
    }
    set_present_at(at);
}

/// The next present of the window shows at the first vsync from `at` on (`None`: at once): the present of a display
/// link's tick, made for the tick's target time. Taken by the next present like [`set_present_not_before`].
pub fn set_present_at(at: Option<Instant>) {
    let bits = at.and_then(media_secs_of).map_or(0, f64::to_bits);
    NOT_BEFORE.store(bits, Ordering::Release);
}

unsafe extern "C-unwind" fn present_drawable(this: *mut AnyObject, cmd: Sel, drawable: *mut AnyObject) {
    let at = NOT_BEFORE.swap(0, Ordering::AcqRel);
    if at != 0 {
        // SAFETY: `this` is the command buffer being asked to present `drawable`; `presentDrawable:atTime:` is part of the
        // same protocol (the time is the mach media time in seconds).
        unsafe {
            let _: () = msg_send![this, presentDrawable: drawable, atTime: f64::from_bits(at)];
        }
        return;
    }
    let original = PRESENT_ORIGINAL.load(Ordering::Acquire);
    if !original.is_null() {
        // SAFETY: `original` is the `Imp` of this class's `presentDrawable:` stored by the install, called with its signature.
        unsafe { std::mem::transmute::<*mut c_void, PresentDrawable>(original)(this, cmd, drawable) };
    }
}

/// Wraps `presentDrawable:` of the command-buffer class of the layer's device (the class wgpu's presents use).
fn install_scheduled_present(layer: *mut AnyObject) -> bool {
    // SAFETY: getters and factory calls on the live layer and its device; the empty command buffer is committed at once.
    let class = unsafe {
        let device: *mut AnyObject = msg_send![layer, device];
        if device.is_null() {
            return false;
        }
        let queue: *mut AnyObject = msg_send![device, newCommandQueue];
        if queue.is_null() {
            return false;
        }
        let buffer: *mut AnyObject = msg_send![queue, commandBuffer];
        if buffer.is_null() {
            return false;
        }
        let class = (*buffer).class();
        let _: () = msg_send![buffer, commit];
        class
    };
    let Some(method) = class.instance_method(sel!(presentDrawable:)) else { return false };
    PRESENT_ORIGINAL.store(method.implementation() as *mut c_void, Ordering::Release);
    let wrapper: PresentDrawable = present_drawable;
    // SAFETY: the wrapper has the signature of `-[MTLCommandBuffer presentDrawable:]` and calls the replaced method.
    unsafe { method.set_implementation(std::mem::transmute::<PresentDrawable, Imp>(wrapper)) };
    true
}

unsafe extern "C-unwind" fn next_drawable(this: *mut AnyObject, cmd: Sel) -> *mut AnyObject {
    let original = ORIGINAL.load(Ordering::Acquire);
    if original.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `original` is the `Imp` of `-[CAMetalLayer nextDrawable]` stored by `install`, called with its own signature.
    let drawable = unsafe { std::mem::transmute::<*mut c_void, NextDrawable>(original)(this, cmd) };
    if !drawable.is_null()
        && this as usize == LAYER.load(Ordering::Acquire)
        && let Some(hooks) = HOOKS.get()
    {
        let seq = (hooks.acquired)();
        let report = Arc::clone(&hooks.presented);
        let block = RcBlock::new(move |d: *mut AnyObject| {
            // SAFETY: `d` is the presented drawable the system passes to its handler; `presentedTime` is a getter (0: it was
            // never shown).
            let secs: f64 = unsafe { msg_send![d, presentedTime] };
            if secs > 0.0
                && let Some(at) = instant_of(secs)
            {
                if !FIRST_REPORTED.swap(true, Ordering::Relaxed) {
                    sq_os::errln!("glass clock: first presented time received (drawable {seq})");
                }
                report(seq, at);
            }
        });
        // SAFETY: `drawable` is the live `id<CAMetalDrawable>` just returned; the handler block is copied by the call.
        unsafe {
            let _: () = msg_send![drawable, addPresentedHandler: &*block];
        }
    }
    drawable
}

/// The first CAMetalLayer in the tree below (or at) `layer`, or null.
fn find_metal_layer(layer: *mut AnyObject, depth: u32) -> *mut AnyObject {
    if layer.is_null() || depth > 6 {
        return std::ptr::null_mut();
    }
    // SAFETY: getters on live layers of the window's layer tree (main thread, called from the window loop); `sublayers` is
    // nil or an NSArray whose elements are layers.
    unsafe {
        let metal: bool = msg_send![layer, isKindOfClass: objc2::class!(CAMetalLayer)];
        if metal {
            return layer;
        }
        let subs: *mut AnyObject = msg_send![layer, sublayers];
        if subs.is_null() {
            return std::ptr::null_mut();
        }
        let count: usize = msg_send![subs, count];
        for i in 0..count {
            let child: *mut AnyObject = msg_send![subs, objectAtIndex: i];
            let found = find_metal_layer(child, depth + 1);
            if !found.is_null() {
                return found;
            }
        }
    }
    std::ptr::null_mut()
}

/// Reports when each drawable of the layer of `ns_view` (the window's view) reaches the glass: `acquired()` gives the
/// sequence number of a new drawable, `presented(seq, at)` is called on a system thread with its glass time. Call after the
/// first frame was presented (the view's layer exists then). `true`: installed.
pub fn install_glass_clock(
    ns_view: *mut c_void,
    acquired: impl Fn() -> u64 + Send + Sync + 'static,
    presented: impl Fn(u64, Instant) + Send + Sync + 'static,
) -> bool {
    if ns_view.is_null() || HOOKS.get().is_some() {
        return false;
    }
    // SAFETY: `ns_view` is the window's live NSView (the caller holds the window); `layer` is a getter.
    let root: *mut AnyObject = unsafe { msg_send![ns_view as *mut AnyObject, layer] };
    // wgpu hosts its CAMetalLayer as a sublayer of the view's own layer, so the layer tree is searched.
    let layer = find_metal_layer(root, 0);
    if layer.is_null() {
        sq_os::errln!("glass clock: no CAMetalLayer found under the window view's layer");
        return false;
    }
    if HOOKS.set(Hooks { acquired: Box::new(acquired), presented: Arc::new(presented) }).is_err() {
        return false;
    }
    // The layer stays retained for the life of the process, so its address is never reused by another object.
    // SAFETY: `layer` is a live object (found in the view's layer tree above).
    let Some(kept) = (unsafe { objc2::rc::Retained::retain(layer) }) else { return false };
    *KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(KeptLayer(kept));
    let Some(method) = objc2::class!(CAMetalLayer).instance_method(sel!(nextDrawable)) else {
        return false;
    };
    // The replaced method is stored before the swap: a `nextDrawable` in between must find it.
    ORIGINAL.store(method.implementation() as *mut c_void, Ordering::Release);
    LAYER.store(layer as usize, Ordering::Release);
    let wrapper: NextDrawable = next_drawable;
    // SAFETY: the wrapper has the signature of `-[CAMetalLayer nextDrawable]` and calls the replaced method.
    unsafe { method.set_implementation(std::mem::transmute::<NextDrawable, Imp>(wrapper)) };
    sq_os::errln!("glass clock: installed on the window's CAMetalLayer");
    // The wrapped present passes through unless a time was set: the content link's presents name their target, the
    // slot-model schedule stays opt-in (SQ_PRESENT_SCHEDULE=1; measured worse on Dreh, notes/proof/b2-schedule-2811).
    SCHEDULE_OPT_IN.store(std::env::var("SQ_PRESENT_SCHEDULE").is_ok_and(|v| v == "1"), Ordering::Relaxed);
    if install_scheduled_present(layer) {
        sq_os::errln!("timed presents: installed (presentDrawable:atTime:)");
    } else {
        sq_os::errln!("timed presents: not installed");
    }
    true
}
