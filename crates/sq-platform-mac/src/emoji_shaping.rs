//! Apple Color Emoji sequences (ZWJ family, skin tone, flag, keycap) through CoreText: the font keeps its ligatures in
//! `morx`, which only CoreText reads. Installed into sq-text at startup ([`install`]).

use objc2_core_foundation::{CFAttributedString, CFDictionary, CFRange, CFString};
use objc2_core_text::{CTFont, CTLine, CTRun, kCTFontAttributeName};
use std::ptr::NonNull;

/// Hands the CoreText shaper to the text engine.
pub fn install_emoji_sequence_shaper() {
    sq_text::emoji_font::install_emoji_sequence_shaper(shape);
}

/// The glyph CoreText draws for the whole of `text` (one glyph in one run); `None` for several glyphs.
fn shape(text: &str) -> Option<u16> {
    // SAFETY: plain CoreText calls on objects created here and owned for the call; the run index is checked.
    unsafe {
        let font = CTFont::with_name(&CFString::from_str("Apple Color Emoji"), 20.0, std::ptr::null());
        let attrs = CFDictionary::from_slices(&[kCTFontAttributeName], &[&*font]);
        let string = CFAttributedString::new(None, Some(&CFString::from_str(text)), Some(attrs.as_opaque()))?;
        let runs = CTLine::with_attributed_string(&string).glyph_runs();
        if runs.len() != 1 {
            return None;
        }
        let run = runs.cast_unchecked::<CTRun>().get_unchecked(0);
        if run.glyph_count() != 1 {
            return None;
        }
        let mut glyph = 0u16;
        run.glyphs(CFRange { location: 0, length: 1 }, NonNull::from(&mut glyph));
        (glyph != 0).then_some(glyph)
    }
}

#[cfg(test)]
mod tests {
    use sq_text::glyph_raster::GlyphRasterFont;
    use sq_text::portable_fallback::PortableFallback;

    /// With the joiner the app installs, the titles' and captions' layout draws every joined emoji as one picture.
    #[test]
    fn joined_emoji_are_one_color_picture_in_the_text_layout() {
        super::install_emoji_sequence_shaper();
        let inter = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Packages/SQText/Sources/SQText/Resources/Fonts/Inter-VariableFont_opsz,wght.ttf");
        let primary = GlyphRasterFont::from_path(&inter).expect("the bundled Inter");
        let font = PortableFallback::system_bitmap_emoji().expect("Apple Color Emoji");
        let text_faces = PortableFallback::system_fonts();
        for (name, text) in [
            ("raised hand, skin tone", "\u{270B}\u{1F3FD}"),
            ("victory hand, skin tone", "\u{270C}\u{1F3FD}"),
            ("thumbs up, skin tone", "\u{1F44D}\u{1F3FB}"),
            ("flag of Germany", "\u{1F1E9}\u{1F1EA}"),
            ("heart on fire", "\u{2764}\u{FE0F}\u{200D}\u{1F525}"),
            ("heart on fire without the selector", "\u{2764}\u{200D}\u{1F525}"),
            ("family", "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"),
            ("keycap", "1\u{FE0F}\u{20E3}"),
        ] {
            let s: Vec<char> = text.chars().collect();
            let plan = PortableFallback::plan_with(&s, &primary, &text_faces, Some(&font));
            assert!(plan[0].0.emoji.is_some() && plan[0].0.glyph != 0, "{name} is not in color");
            assert!(!plan[0].1 && plan[1..].iter().all(|p| p.1), "{name} is not one picture");
            assert_ne!(plan[0].0.glyph, font.glyph_for(s[0]), "{name} shows only its first part");
        }
    }
}
