//! Image sequences: one numbered still per frame.

use super::pipeline::pump;
use super::video::writer_error;
use crate::core::{CancelToken, ExportError, FrameSource, FrameStillFormat, FrameStillPixels, ImageSequenceNaming};
use sq_frame::sqframe::SQFramePixelFormat;
use sq_media_ffmpeg::decode::MemoryFrame;
use sq_media_ffmpeg::encode::{PixelLayout, StillCodec, write_still};
use std::path::{Path, PathBuf};

/// `folder` (created; its name is the file name stem) gets one numbered still per frame. Returns the files.
pub(super) fn write(
    video: &mut dyn FrameSource,
    format: FrameStillFormat,
    folder: &Path,
    start_number: i64,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(f64),
) -> Result<Vec<PathBuf>, ExportError> {
    std::fs::create_dir_all(folder).map_err(|e| ExportError::from_io(&e))?;
    let total = video.frame_count();
    let stem = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let names = ImageSequenceNaming::file_names(&stem, start_number, total as i64, format.file_extension());
    let mut files = Vec::with_capacity(total);
    let curve = curve();
    pump(video, cancel, |i, frame| {
        let wrong = || ExportError::WriterFailed(format!("image sequence frame {i} is not RGBA"));
        let m = frame.storage_as::<MemoryFrame>().ok_or_else(wrong)?;
        let file = folder.join(&names[i]);
        match frame.pixel_format {
            SQFramePixelFormat::Rgba16f => {
                write_one(&m.bytes, frame.width, frame.height, m.bytes_per_row, format, &file)?;
            }
            // The app's own renderer delivers finished 8-bit pictures.
            SQFramePixelFormat::Rgba8 => {
                let half = linear_halves(&m.bytes, m.bytes_per_row, &curve);
                write_one(&half, frame.width, frame.height, m.bytes_per_row * 2, format, &file)?;
            }
            _ => return Err(wrong()),
        }
        files.push(file);
        progress((i + 1) as f64 / total as f64);
        Ok(())
    })?;
    Ok(files)
}

/// The linear value of each BT.709 code as half bits; `FrameStillPixels::oetf` brings back exactly the code it came from.
fn curve() -> [u16; 256] {
    std::array::from_fn(|code| {
        let v = code as f32 / 255.0;
        let linear = if v < 0.081_242_86 { v / 4.5 } else { ((v + 0.099_296_83) / 1.099_296_8).powf(1.0 / 0.45) };
        if linear < 1.0 / 16384.0 {
            return (linear * 16_777_216.0).round() as u16; // subnormal: steps of 2^-24
        }
        ((linear.to_bits() + 0x1000 - (112 << 23)) >> 13) as u16
    })
}

/// Rows of 8-bit rgba as linear halves; the stride doubles. Alpha is coverage, no light: it goes over as it is.
fn linear_halves(rgba: &[u8], bytes_per_row: usize, curve: &[u16; 256]) -> Vec<u8> {
    let alpha: [u16; 256] = std::array::from_fn(|a| {
        if a == 0 { 0 } else { (((a as f32 / 255.0).to_bits() + 0x1000 - (112 << 23)) >> 13) as u16 }
    });
    debug_assert_eq!(bytes_per_row % 4, 0);
    rgba.iter()
        .enumerate()
        .flat_map(|(i, v)| if i % 4 == 3 { alpha[usize::from(*v)] } else { curve[usize::from(*v)] }.to_le_bytes())
        .collect()
}

/// One still from rgba halves (premultiplied linear) in `format`.
pub(super) fn write_one(
    half: &[u8],
    w: usize,
    h: usize,
    bytes_per_row: usize,
    format: FrameStillFormat,
    file: &Path,
) -> Result<(), ExportError> {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let img = FrameStillPixels::image(half, w, h, bytes_per_row, format)
        .ok_or_else(|| ExportError::WriterFailed(format!("still {name}: the frame is too small")))?;
    let (codec, layout, bytes, stride) = match format {
        FrameStillFormat::Png | FrameStillFormat::PngAlpha => (StillCodec::Png, PixelLayout::Rgba, img.bytes, w * 4),
        FrameStillFormat::Jpeg => (StillCodec::Mjpeg, PixelLayout::Rgba, img.bytes, w * 4),
        FrameStillFormat::Tiff16 | FrameStillFormat::Tiff16Alpha => {
            (StillCodec::Tiff, PixelLayout::Rgba64le, img.bytes, w * 8)
        }
        FrameStillFormat::Exr => {
            // The EXR encoder takes planar G, B, R, A floats.
            let n = w * h;
            let mut planes = vec![0u8; n * 16];
            for p in 0..n {
                for (plane, k) in [(0, 1), (1, 2), (2, 0), (3, 3)] {
                    let o = (p * 4 + k) * 2;
                    let v = FrameStillPixels::float(u16::from_le_bytes([img.bytes[o], img.bytes[o + 1]]));
                    planes[(plane * n + p) * 4..][..4].copy_from_slice(&v.to_le_bytes());
                }
            }
            (StillCodec::Exr, PixelLayout::Gbrapf32le, planes, w * 4)
        }
    };
    let _ = std::fs::remove_file(file);
    write_still(file, codec, &bytes, layout, stride as i32, w as i32, h as i32, img.has_alpha, 0.95)
        .map_err(writer_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_8_bit_code_comes_back_as_itself() {
        let rgba: Vec<u8> = (0..=255u8).flat_map(|v| [v, v, v, 255]).collect();
        let half = linear_halves(&rgba, 256 * 4, &curve());
        for format in [FrameStillFormat::Png, FrameStillFormat::PngAlpha] {
            let img = FrameStillPixels::image(&half, 256, 1, 256 * 8, format).unwrap();
            assert_eq!(img.bytes, rgba, "{format:?}");
        }
    }
}
