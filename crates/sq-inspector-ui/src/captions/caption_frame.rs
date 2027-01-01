// SPDX-License-Identifier: GPL-3.0-or-later
//! Captions of a transcript cut for the sequence they are shown in: the lines are measured in the caption's own style, in the
//! box the monitor and the export draw it in, so what fits here is not wrapped again there.

use sq_core_model::SequenceFormat;
use sq_text::caption_layout::CaptionLayout;
use sq_text::caption_presets::CaptionPresetLibrary;
use sq_text::text_layout::TextLayout;
use sq_transcribe::caption_lines::LineRoom;
use sq_transcribe::caption_preset::CaptionPreset;
use sq_transcribe::caption_segmenter::{Caption, CaptionSegmenter};
use sq_transcribe::transcript::Transcript;

/// The captions of `transcript` for a sequence of `format` whose captions draw with the styles of `library`.
pub fn captions_in(
    transcript: &Transcript,
    preset: &CaptionPreset,
    format: &SequenceFormat,
    library: &CaptionPresetLibrary,
) -> Vec<Caption> {
    let canvas = format.layout_format();
    let box_ = CaptionLayout::box_(canvas.width as f64, canvas.height as f64, CaptionLayout::WIDTH_FRACTION);
    let mut style = library.style((!preset.style_ref.is_empty()).then_some(preset.style_ref.as_str()));
    style.second_line = None; // as `CaptionLayout::template` draws it
    let around = style.stroke.map_or(0.0, |s| s.reach()) + style.background.map_or(0.0, |b| b.padding.horizontal);
    let measure =
        |line: &str| TextLayout::layout(line, &style, None, None).lines.iter().map(|l| l.width).fold(0.0, f64::max);
    let room = LineRoom { width: box_.width - 2.0 * around, measure: &measure, upright: format.height > format.width };
    CaptionSegmenter::apply_timing(&CaptionSegmenter::segment_in(transcript, preset, &room), preset)
}
