// SPDX-License-Identifier: GPL-3.0-or-later
//! Playing preview only: the size a layer's stabilization, grade and effect chain run at. As many texels as the layer covers
//! canvas pixels, a little more, in fixed steps so that a zoom reuses its textures. Paused pictures and the export never
//! come here (`RenderOptions::preview`).

use sq_core_model::ClipTransform;

/// Texels per canvas pixel at least, for a layer shown at more than half its size.
pub const MARGIN: f64 = 1.1;
/// The same for an effect chain at any size: its buffer is resampled once more when it is drawn.
pub const CHAIN_MARGIN: f64 = 1.5;
/// Steps per halving: neighbors differ by 9 %, so a layer gets at most 1.2 texels per canvas pixel and axis.
const STEPS: f64 = 8.0;
/// A step above this saves too little for a second resampling.
const LARGEST: f64 = 0.9;
/// Below this side a picture is worked on whole.
const SMALLEST_SIDE: i64 = 64;

/// The working size (in texels of a `texture`-sized picture) of a layer drawn with `transforms` (one, or the copies of a
/// shutter: the largest decides). `None` = the texture's own size: shown nearly that large or larger, tilted, or unknown. The
/// layer is shown at `scale` canvas px per native px, its texture holds `texture / native` texels per native px. A layer shown
/// at half its size or less gets exactly the size it is shown at while that stands still, and a step while it is `zooming`.
pub fn work_size<'a>(
    transforms: impl IntoIterator<Item = &'a ClipTransform>,
    texture: (i64, i64),
    native: (i64, i64),
    margin: f64,
    zooming: bool,
) -> Option<(i64, i64)> {
    if native.0 <= 0 || native.1 <= 0 || texture.0 <= 0 || texture.1 <= 0 {
        return None;
    }
    let mut shown = 0.0f64;
    for t in transforms {
        if t.is_tilted() {
            return None;
        }
        shown = shown.max(t.scale.x.max(t.scale.y) * native.0 as f64 / texture.0 as f64);
    }
    if !(shown > 0.0 && shown < 1.0) {
        return None;
    }
    let step = |wanted: f64| ((wanted.log2() * STEPS - 1e-6).ceil() / STEPS).exp2();
    let share = match (shown <= 0.5 && margin <= MARGIN, zooming) {
        (true, false) => shown,
        (true, true) => step(shown),
        (false, _) => step(shown * margin),
    };
    if share > LARGEST {
        return None;
    }
    let side = |n: i64| ((n as f64 * share - 1e-6).ceil() as i64).max(1);
    let (w, h) = (side(texture.0), side(texture.1));
    (w >= SMALLEST_SIDE && h >= SMALLEST_SIDE).then_some((w, h))
}

/// A visible part is cut out before the grade only when it holds less than this share of the picture's texels.
const PART: f64 = 0.5;

/// Whether grading only the visible `part` of a `whole` picture is cheaper than grading all of it: the cut is a render pass of
/// its own, and a moving layer cannot use its last graded picture again.
pub fn part_pays(part: (i64, i64), whole: (i64, i64)) -> bool {
    ((part.0 * part.1) as f64) < PART * (whole.0 * whole.1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use sq_core_time::Vec2;

    #[test]
    fn a_visible_part_is_cut_out_only_when_that_saves_more_than_the_extra_pass_costs() {
        assert!(part_pays((1088, 1920), (3840, 2160)), "4K landscape filling a 9:16 canvas");
        assert!(part_pays((512, 896), (3840, 2160)), "the same in a small monitor");
        // Measured: the stabilized clip is already at the monitor's size, cutting saves a quarter and costs a pass.
        assert!(!part_pays((512, 896), (1049, 590)));
    }

    fn at(scale: f64, zooming: bool) -> Option<(i64, i64)> {
        let t = ClipTransform { scale: Vec2::new(scale, scale), ..ClipTransform::IDENTITY };
        work_size([&t], (3840, 2160), (3840, 2160), MARGIN, zooming)
    }

    #[test]
    fn a_layer_works_at_no_less_than_it_shows_and_at_most_a_quarter_more() {
        for (n, zooming) in (40..=1100).flat_map(|n| [(n, false), (n, true)]) {
            let scale = f64::from(n) / 1000.0;
            let Some((w, _)) = at(scale, zooming) else {
                assert!(scale > 0.75, "{scale}: full size");
                continue;
            };
            let texels = w as f64 / (3840.0 * scale);
            assert!((0.9999..=1.25).contains(&texels), "{scale}: {texels} texels per pixel");
            assert!(scale <= 0.5 || texels >= 1.09, "{scale}: {texels}");
        }
        assert_eq!(at(0.25, false), Some((960, 540)));
        assert_eq!(at(0.3, false), Some((1152, 648)));
        assert_eq!(at(0.9, false), None);
        assert_eq!(at(2.0, false), None);
    }

    #[test]
    fn a_zoom_over_an_octave_uses_nine_sizes() {
        let sizes: std::collections::BTreeSet<_> =
            (250..=500).filter_map(|n| at(f64::from(n) / 1000.0, true)).collect();
        assert!(sizes.len() <= 9, "{sizes:?}");
    }

    #[test]
    fn a_half_size_proxy_counts_its_own_texels_and_the_largest_copy_decides() {
        let t = |s: f64| ClipTransform { scale: Vec2::new(s, s), ..ClipTransform::IDENTITY };
        assert_eq!(work_size([&t(0.25)], (1920, 1080), (3840, 2160), MARGIN, false), Some((960, 540)));
        assert_eq!(
            work_size([&t(0.25), &t(0.5), &t(0.3)], (3840, 2160), (3840, 2160), MARGIN, false),
            Some((1920, 1080))
        );
        assert_eq!(work_size([&t(0.25), &t(1.5)], (3840, 2160), (3840, 2160), MARGIN, false), None);
    }
}
