// SPDX-License-Identifier: GPL-3.0-or-later
//! The caption file beside an exported video, written by the formats of `subtitles`.

use super::{IttWriter, RangeSelection, SrtCue, SrtWriter, VttWriter};
use crate::core::queue::{self, SidecarWriting};
use crate::core::settings::{self, CaptionMode};
use crate::core::staging::StagedOutput;
use std::path::Path;

/// Writes SRT, VTT and ITT files.
pub struct CaptionFiles;

impl SidecarWriting for CaptionFiles {
    fn write(
        &self,
        mode: CaptionMode,
        cues: &[queue::SrtCue],
        range: &settings::RangeSelection,
        to: &Path,
    ) -> Result<(), String> {
        let cues: Vec<SrtCue> = cues.iter().map(|c| SrtCue { lines: c.lines.clone(), range: c.range }).collect();
        let range = match *range {
            settings::RangeSelection::EntireSequence => RangeSelection::EntireSequence,
            settings::RangeSelection::InOut(r) => RangeSelection::InOut(r),
        };
        let text = match mode {
            CaptionMode::SidecarSrt => SrtWriter::render(&cues, range),
            CaptionMode::SidecarVtt => VttWriter::render(&cues, range),
            CaptionMode::SidecarItt => IttWriter::render(&cues, "und", range), // the project stores no language
            CaptionMode::None | CaptionMode::BurnIn => return Ok(()),
        };
        let staged = StagedOutput::new(to).map_err(|e| e.to_string())?;
        std::fs::write(staged.path(), text).map_err(|e| e.to_string())?;
        staged.commit().map(|_| ()).map_err(|e| e.to_string())
    }
}
