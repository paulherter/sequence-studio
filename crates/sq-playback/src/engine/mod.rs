//! The Program engine: a 1:1 port of the Windows `WinProgramEngine` (cache, wanted / shown frames, clock hold, warm-up,
//! scrub, play / pause / shuttle, loop) running on its own render thread. See crates/sq-playback/README.md and
//! docs/rust/render-playback-export-design.md section 2.

pub mod activity;
pub mod caption_plan;
pub mod caption_preview;
mod clock_hold;
pub mod content_rate;
pub mod core;
pub mod display_pacing;
mod first_visible;
pub mod frame_trace;
mod gyro_ahead;
mod gyro_gate;
pub mod handle;
mod hidden_layers;
pub mod key_strip;
pub mod lanes;
mod late_frames;
pub mod layer_rasters;
pub mod look_preview;
pub mod matte_look_ahead;
pub mod media_source;
pub mod memory_budget;
pub mod memory_guard;
pub mod on_glass;
mod played_through;
pub mod power_policy;
pub mod present_schedule;
pub mod preview_rate;
pub mod preview_size;
pub mod proxy_picture;
mod raster_ahead;
mod seek_coalesce;
pub mod slot_queue;
pub mod state;
pub mod stats;
pub mod system_watch;
pub mod text_stand_ins;
pub mod types;

pub use caption_preview::CaptionPreview;
pub use core::{ProgramEngine, playback_layer_detail};
pub use display_pacing::{
    DisplayTick, DisplayTiming, LOOP_PERIOD_PERCENT, LOOP_PERIOD_SATURATED_PERCENT, PresentSlots,
};
pub use handle::{Command, EngineDeps, ProgramHandle, RasterProvider, Shown, Status};
pub use lanes::{CancelToken, LanePool};
pub use layer_rasters::LayerRasters;
pub use look_preview::LookPreview;
pub use media_source::{DefaultOpener, MediaSource};
pub use present_schedule::PresentSchedule;
pub use state::{CompositorSlot, EngineState, Event, InvalidTransition};
pub use types::{Key, MediaRef, Picture, WantGate, Wanted};

#[cfg(test)]
mod present_schedule_check;
#[cfg(test)]
mod slot_cadence_check;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_layers;

#[cfg(test)]
mod tests_loop;

#[cfg(test)]
mod tests_media;

#[cfg(test)]
mod tests_m4;

#[cfg(test)]
mod tests_quality;

#[cfg(test)]
mod tests_raster_ahead;

#[cfg(test)]
mod tests_shutter;

#[cfg(test)]
mod tests_first_frame_stabilized;
#[cfg(test)]
mod tests_gyro;
#[cfg(test)]
mod tests_held_pictures;
#[cfg(test)]
mod tests_hidden;
#[cfg(test)]
mod tests_luts;
#[cfg(test)]
mod tests_open_files;
#[cfg(test)]
mod tests_play_start;
#[cfg(test)]
mod tests_proxy_relink;
#[cfg(test)]
mod tests_q10a;
#[cfg(test)]
mod tests_quit;
#[cfg(test)]
mod tests_scrub_jumps;
#[cfg(test)]
mod tests_scrub_settle;
#[cfg(test)]
mod tests_state;
#[cfg(test)]
mod title_frames_check;
// check-change T1: module-list additions from cadence/q10a/m2/m4 (pub mod, pub use PresentSchedule, cfg(test) lines); checked, no shadowing, no assertion.
// check-change Q10a-1: module-list additions from cadence/q10a/m2/m4 (pub mod, pub use PresentSchedule, cfg(test) lines); checked, no shadowing, no assertion.
// check-change M2: module-list additions from cadence/q10a/m2/m4 (pub mod, pub use PresentSchedule, cfg(test) lines); checked, no shadowing, no assertion.
// check-change M4: module-list additions from cadence/q10a/m2/m4 (pub mod, pub use PresentSchedule, cfg(test) lines); checked, no shadowing, no assertion.
// check-change T21-F1: module-list additions from cadence/q10a/m2/m4 (pub mod, pub use PresentSchedule, cfg(test) lines); checked, no shadowing, no assertion.
// check-change B34-2: module-list additions from cadence/q10a/m2/m4 (pub mod, pub use PresentSchedule, cfg(test) lines); checked, no shadowing, no assertion.
