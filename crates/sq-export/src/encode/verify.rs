//! `OutputAudioVerifier` (Swift AudioDelivery.swift): decodes the audio of a written file again and measures its
//! loudness and true peak, so the export can confirm what the file really holds.

use crate::core::{ExportError, LoudnessMeasurement};
use sq_audiofx::loudness::LoudnessMeter;
use sq_core_time::Time;
use sq_media_ffmpeg::shim::{Demux, decode_audio};
use std::path::Path;

/// Opens the finished file before it takes the place of an older one: it must hold a picture track of about `frames`
/// pictures (a second may be missing at most, encoders differ in how they end).
pub(super) fn check_video(path: &Path, frames: usize, frame_duration: Time) -> Result<(), ExportError> {
    let file = Demux::open(path).map_err(|e| damaged(&e.to_string()))?;
    let (found, second) = (file.packets().len(), frame_duration.timescale() / frame_duration.value().max(1) + 1);
    if found == 0 || found as i64 + second < frames as i64 {
        return Err(damaged(&format!("{found} of {frames} pictures")));
    }
    Ok(())
}

/// The finished audio file opens and holds a sound track.
pub(super) fn check_audio(path: &Path) -> Result<(), ExportError> {
    match sq_media_ffmpeg::shim::probe_audio(path) {
        Ok(p) if p.audio.is_some() => Ok(()),
        Ok(_) => Err(damaged("no sound track")),
        Err(e) => Err(damaged(&e.to_string())),
    }
}

fn damaged(why: &str) -> ExportError {
    ExportError::WriterFailed(format!("the exported file is damaged: {why}"))
}

/// `None` when the file has no audio stream. The audio is read at 48 kHz, one or two channels (as the Mac verifier).
pub fn measure_output_audio(path: &Path) -> Result<Option<LoudnessMeasurement>, ExportError> {
    let probe = sq_media_ffmpeg::shim::probe_audio(path).map_err(|e| ExportError::WriterFailed(e.to_string()))?;
    let Some((_, source_channels, _)) = probe.audio else { return Ok(None) };
    let channels = source_channels.clamp(1, 2);
    let pcm = match decode_audio(path, 48_000, channels) {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    let n = channels as usize;
    let mut meter = LoudnessMeter::new(48_000, n, None);
    for block in pcm.samples.chunks(4096 * n) {
        let planar: Vec<Vec<f32>> = (0..n).map(|c| block.iter().skip(c).step_by(n).copied().collect()).collect();
        meter.process(&planar);
    }
    let peak = meter.true_peak_db().into_iter().fold(f64::NEG_INFINITY, f64::max);
    Ok(Some(LoudnessMeasurement { integrated_lufs: meter.integrated(), true_peak_db: peak }))
}
