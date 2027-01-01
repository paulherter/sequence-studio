// SPDX-License-Identifier: GPL-3.0-or-later
//! Grading only the visible part of a picture that is already at the monitor's size: it saved a quarter of the grade for a
//! render pass more. The whole picture is graded instead; nothing may get softer or move by that.

use super::ProgramCompositor;
use super::tests_preview_place::{shift, soft_picture};
use super::tests_work_size::{Scene, area, detail, grade, picture, psnr, steady, vertical};
use crate::compositor::gpu_test_support::gpu;
use sq_core_effects::evaluation::LayerRequest;
use sq_core_effects::preview_scale::scale_format;
use sq_core_time::{Id, Time, Vec2};

#[test]
fn a_picture_at_the_monitors_size_is_graded_whole_and_looks_like_the_paused_one() {
    let Some(gpu) = gpu() else {
        sq_os::skip_test!("no GPU adapter");
    };
    let scene = |frame| Scene {
        pc: ProgramCompositor::new(&gpu).expect("compositor"),
        frame,
        grade: grade(),
        map: Some(steady()),
    };
    let (mut lines, mut soft) = (scene(picture()), scene(soft_picture()));
    let mut f = vertical();
    (f.width, f.height) = (960, 540);
    let k = 0.8;
    let sf = scale_format(&f, k);
    let (w, h) = (sf.width as usize, sf.height as usize);
    let mut wrong = Vec::new();
    for (x, y) in [(0.0, 0.0), (3.3, -7.7), (41.25, 12.5)] {
        // Shown at half its size, a quarter larger than the canvas on each axis: two thirds of it are visible.
        let mut r = LayerRequest::new(Id::from_u128(1), Id::from_u128(2), Id::from_u128(3), Time::ZERO);
        r.transform.scale = Vec2::new(0.625, 0.625);
        r.transform.position = Vec2::new(x, y);
        // Turned by nothing one can see (a thousandth of a pixel at the edge): a turned layer is always graded whole.
        let mut whole = r.clone();
        whole.transform.rotation = 1e-4;
        let small = |r: &LayerRequest| r.scaled(k).expect("scalable");
        let down = area(&lines.shoot(&r, &f, false), 960, 540, w, h);
        let (new, all) = (lines.shoot(&small(&r), &sf, true), lines.shoot(&small(&whole), &sf, true));
        let most = new.iter().zip(&all).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        let (sharp, sharp_all) = (detail(&new, w) / detail(&down, w), detail(&all, w) / detail(&down, w));
        let (near, near_all) = (psnr(&new, &down), psnr(&all, &down));
        let down = area(&soft.shoot(&r, &f, false), 960, 540, w, h);
        let (dx, dy, db) = shift(&down, &soft.shoot(&small(&r), &sf, true), w);
        let line = format!(
            "at ({x}, {y}): against the whole picture {:.1} dB, largest step {most}; detail {sharp:.3} of the paused \
             picture (whole {sharp_all:.3}), {near:.1} dB from it (whole {near_all:.1}); off by ({dx:.3}, {dy:.3}) px, {db:.1} dB",
            psnr(&new, &all)
        );
        sq_os::errln!("PART {line}");
        if most > 1 || dx.hypot(dy) > 0.1 || db < 45.0 {
            wrong.push(line);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
