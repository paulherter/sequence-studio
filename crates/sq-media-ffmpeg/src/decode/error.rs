use crate::shim::{DECODER_NOT_FOUND, ShimError};
use sq_media::media_error::MediaError;

/// `AVERROR(ENOENT)`, `AVERROR(EACCES)` and `AVERROR_INVALIDDATA` (not a media file): the file is not there, not readable
/// or not a container FFmpeg knows.
const UNREADABLE: [i32; 3] = [-2, -13, -1_094_995_529];

/// The neutral error for a failed shim call on `codec` ("" when none): a missing decoder, an unreadable file, or the
/// FFmpeg code. The text stays in `ShimError` (log it before converting).
pub fn media_error(e: &ShimError, codec: &str) -> MediaError {
    if e.code == DECODER_NOT_FOUND {
        MediaError::UnsupportedCodec(codec.to_string())
    } else if UNREADABLE.contains(&e.code) {
        MediaError::Unreadable
    } else {
        MediaError::DecodeFailed(e.code)
    }
}

/// The class of a hardware (D3D11VA, VA-API) decode error for the shared fallback policy (`sq_media::hw_fallback`), from
/// FFmpeg's `AVERROR` value. A truncated or unreadable file is no hardware failure.
pub fn hw_error_class(e: &MediaError) -> Option<sq_media::hw_fallback::HwErrorClass> {
    use sq_media::hw_fallback::HwErrorClass;
    /// `AVERROR_EXTERNAL` (a library or driver failed): the device or its session is gone. `AVERROR(EIO)` is not in the
    /// list: a damaged file reads as EIO too, and that is bad data of its GOP, not a lost device.
    const DEVICE: [i32; 1] = [-542_398_533];
    /// `AVERROR(ENOSYS)`: the driver has no decoder for this stream.
    const NO_DECODER: [i32; 2] = [-38, -78];
    match e {
        MediaError::DecodeFailed(code) if DEVICE.contains(code) => Some(HwErrorClass::DeviceLost),
        MediaError::DecodeFailed(code) if NO_DECODER.contains(code) => Some(HwErrorClass::Unsupported),
        MediaError::UnsupportedCodec(_) => Some(HwErrorClass::Unsupported),
        // `AVERROR_INVALIDDATA` and every other status of a packet.
        MediaError::DecodeFailed(_) => Some(HwErrorClass::BadData),
        MediaError::Truncated | MediaError::Unreadable => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_io_error_is_bad_data_and_only_a_driver_failure_is_a_lost_device() {
        use sq_media::hw_fallback::HwErrorClass;
        assert_eq!(hw_error_class(&MediaError::DecodeFailed(-5)), Some(HwErrorClass::BadData));
        assert_eq!(hw_error_class(&MediaError::DecodeFailed(-542_398_533)), Some(HwErrorClass::DeviceLost));
        assert_eq!(hw_error_class(&MediaError::DecodeFailed(-38)), Some(HwErrorClass::Unsupported));
        assert_eq!(hw_error_class(&MediaError::Truncated), None);
    }

    #[test]
    fn codes_map_to_the_neutral_errors() {
        let e = |code| ShimError { code, message: String::new() };
        assert_eq!(media_error(&e(DECODER_NOT_FOUND), "xyz"), MediaError::UnsupportedCodec("xyz".into()));
        assert_eq!(media_error(&e(-2), ""), MediaError::Unreadable);
        assert_eq!(media_error(&e(-5), ""), MediaError::DecodeFailed(-5));
        assert_eq!(media_error(&e(-1_094_995_529), ""), MediaError::Unreadable);
    }
}
