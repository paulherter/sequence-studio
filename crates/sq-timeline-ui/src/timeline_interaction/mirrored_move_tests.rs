//! A track change moves only the part that is held (Premiere: "The other portion will remain in its original track"); the
//! linked rest follows in time and never cuts something it was not aimed at.

use crate::test_support::*;
use crate::timeline_interaction::TimelineInteraction;
use sq_core_edit::timeline_edits::TimelineEditsExt;
use sq_core_model::{Clip, Timeline, TrackKind};
use sq_core_time::{Id, TimeRange};
use sq_editor_session::{GestureModifiers, TimelineCommit, TimelineTool, ToolState};

// Rows (no captions): V2 y22..<42, V1 42..<74, A1 74..<100, A2 100..<120.
const Y_V2: f64 = 42.0;
const Y_V1: f64 = 82.0;
const Y_A1: f64 = 116.0;

struct Fx {
    v: Clip,
    a: Clip,
    timeline: Timeline,
}

fn fx() -> Fx {
    let link = uid();
    let mk20 = |name: &str, kind| {
        let mut c = Clip::new(uid(), name, uid(), kind, TimeRange::new(sq_core_time::Time::ZERO, FD * 20), FD * 10);
        c.link = Some(link);
        c
    };
    let v = mk20("v", TrackKind::Video);
    let a = mk20("a", TrackKind::Audio);
    let timeline = timeline(vec![
        track(TrackKind::Video, vec![v.clone()]),
        track(TrackKind::Video, vec![]),
        track(TrackKind::Audio, vec![a.clone()]),
        track(TrackKind::Audio, vec![]),
    ]);
    Fx { v, a, timeline }
}

fn interaction(t: Timeline) -> TimelineInteraction {
    let mut i = interaction_of(t);
    i.tool_state = ToolState::new(TimelineTool::Selection, false, true);
    i
}

fn track_of(t: &Timeline, id: Id) -> Option<usize> {
    t.tracks.iter().position(|tr| tr.clips().iter().any(|c| c.id == id))
}

fn commit(
    i: &mut TimelineInteraction,
    a: sq_uikit::keyframe_graph_geometry::Point,
    b: sq_uikit::keyframe_graph_geometry::Point,
) -> TimelineCommit {
    drag(i, a, b, none()).unwrap()
}

#[test]
fn video_up_leaves_the_linked_audio_on_its_track() {
    let f = fx();
    let mut i = interaction(f.timeline.clone());
    let c = commit(&mut i, pt(x(15.0), Y_V1), pt(x(15.0), Y_V2));
    assert_eq!(track_of(&c.timeline, f.v.id), Some(1)); // V2
    assert_eq!(track_of(&c.timeline, f.a.id), Some(2)); // still A1
    assert_eq!(c.undo_name, "Move Clip");
}

#[test]
fn audio_down_leaves_the_linked_video_on_its_track() {
    let f = fx();
    let mut i = interaction(f.timeline.clone());
    let c = commit(&mut i, pt(x(15.0), Y_A1), pt(x(15.0), 144.0));
    assert_eq!(track_of(&c.timeline, f.a.id), Some(3));
    assert_eq!(track_of(&c.timeline, f.v.id), Some(0));
}

#[test]
fn drag_past_top_creates_only_a_video_track() {
    let f = fx();
    let mut i = interaction(f.timeline.clone());
    let c = commit(&mut i, pt(x(15.0), Y_V1), pt(x(15.0), 23.0 - 14.0));
    let t = &c.timeline;
    let video_idx: Vec<usize> = (0..t.tracks.len()).filter(|&k| t.tracks[k].kind == TrackKind::Video).collect();
    let audio_idx: Vec<usize> = (0..t.tracks.len()).filter(|&k| t.tracks[k].kind == TrackKind::Audio).collect();
    assert_eq!(video_idx.len(), 3);
    assert_eq!(audio_idx.len(), 2);
    assert_eq!(track_of(t, f.v.id), video_idx.last().copied());
    assert_eq!(track_of(t, f.a.id), audio_idx.first().copied());
}

#[test]
fn video_back_down_leaves_the_audio_on_its_track() {
    let f = fx();
    let mut t = f.timeline.clone();
    let v2 = t.tracks[1].id;
    <Timeline as TimelineEditsExt>::move_clip(
        &mut t,
        f.v.id,
        FD * 10,
        Some(v2),
        &Default::default(),
        None,
        &mut sq_core_time::SequentialIds::default(),
    )
    .unwrap();
    let mut i = interaction(t);
    let c = commit(&mut i, pt(x(15.0), Y_V2), pt(x(15.0), Y_V1));
    assert_eq!(track_of(&c.timeline, f.v.id), Some(0));
    assert_eq!(track_of(&c.timeline, f.a.id), Some(2));
}

#[test]
fn small_wobble_inside_the_row_keeps_the_track() {
    let f = fx();
    let mut i = interaction(f.timeline.clone());
    // 4 pt below the V1 row bottom is still V1 (hysteresis), so a plain horizontal move commits without a track change.
    i.mouse_down(pt(x(15.0), Y_V1), none());
    i.mouse_dragged(pt(x(20.0), 74.0 + 4.0), none());
    let c = i.mouse_up(pt(x(20.0), 74.0 + 4.0), none()).unwrap();
    assert_eq!(track_of(&c.timeline, f.v.id), Some(0));
    assert_eq!(track_of(&c.timeline, f.a.id), Some(2));
}

/// A linked take of 20 frames at frame `start`: picture and `sounds` audio clips.
fn take(start: i64, sounds: usize) -> (Clip, Vec<Clip>) {
    let l = Some(uid());
    (mk(start, 20, TrackKind::Video, l), (0..sounds).map(|_| mk(start, 20, TrackKind::Audio, l)).collect())
}

/// `c` is still on track `lane`, unchanged.
fn whole(t: &Timeline, lane: usize, c: &Clip) -> bool {
    t.tracks[lane].clip(c.id).is_some_and(|now| now.start == c.start && now.source == c.source)
}

fn start_of(t: &Timeline, id: Id) -> Option<sq_core_time::Time> {
    clip_of(t, id).map(|c| c.start)
}

/// F13: the first take dragged from V1 to V2 cut the music on A2.
#[test]
fn a_clip_dragged_up_never_cuts_the_music() {
    let (v, a) = take(10, 1);
    let music = mk(0, 150, TrackKind::Audio, None);
    let t = timeline(vec![
        track(TrackKind::Video, vec![v.clone()]),
        track(TrackKind::Video, vec![]),
        track(TrackKind::Audio, a.clone()),
        track(TrackKind::Audio, vec![music.clone()]),
    ]);
    for dx in [0.0, 7.0] {
        let mut i = interaction(t.clone());
        let c = commit(&mut i, pt(x(15.0), Y_V1), pt(x(15.0 + dx), Y_V2));
        assert_eq!(track_of(&c.timeline, v.id), Some(1));
        assert_eq!(track_of(&c.timeline, a[0].id), Some(2));
        assert_eq!(start_of(&c.timeline, a[0].id), start_of(&c.timeline, v.id), "in sync");
        assert!(whole(&c.timeline, 3, &music), "the music was cut");
        assert_eq!(c.timeline.tracks.len(), 4);
    }
}

/// Sound recorded on two mono tracks: both stay where they are, the music on A3 stays whole.
#[test]
fn stereo_on_two_tracks_stays_and_follows_in_time() {
    let (v, a) = take(10, 2);
    let music = mk(0, 150, TrackKind::Audio, None);
    let t = timeline(vec![
        track(TrackKind::Video, vec![v.clone()]),
        track(TrackKind::Video, vec![]),
        track(TrackKind::Audio, vec![a[0].clone()]),
        track(TrackKind::Audio, vec![a[1].clone()]),
        track(TrackKind::Audio, vec![music.clone()]),
    ]);
    let mut i = interaction(t);
    let c = commit(&mut i, pt(x(15.0), Y_V1), pt(x(22.0), Y_V2));
    assert_eq!([v.id, a[0].id, a[1].id].map(|id| track_of(&c.timeline, id)), [Some(1), Some(2), Some(3)]);
    assert_eq!(start_of(&c.timeline, v.id), Some(FD * 17));
    assert_eq!([a[0].id, a[1].id].map(|id| start_of(&c.timeline, id)), [Some(FD * 17); 2]);
    assert!(whole(&c.timeline, 4, &music));
}

/// One of the two mono sounds dragged down: its partner makes room instead of cutting the music.
#[test]
fn a_mono_partner_goes_to_a_free_track_instead_of_the_music() {
    let (v, a) = take(10, 2);
    let music = mk(0, 150, TrackKind::Audio, None);
    let t = timeline(vec![
        track(TrackKind::Video, vec![v.clone()]),
        track(TrackKind::Video, vec![]),
        track(TrackKind::Audio, vec![a[0].clone()]),
        track(TrackKind::Audio, vec![a[1].clone()]),
        track(TrackKind::Audio, vec![music.clone()]),
    ]);
    let mut i = interaction(t);
    let c = commit(&mut i, pt(x(15.0), Y_A1), pt(x(15.0), 144.0));
    assert_eq!(track_of(&c.timeline, v.id), Some(0));
    assert_eq!(track_of(&c.timeline, a[0].id), Some(3), "the held one is on A2");
    assert!(whole(&c.timeline, 4, &music), "the music was cut");
    assert_eq!(clip_of(&c.timeline, a[1].id).map(|c| c.timeline()), Some(a[1].timeline()));
}

/// Several takes at once, over a voice that belongs to nothing.
#[test]
fn several_takes_move_up_together_and_leave_the_rest_whole() {
    let (one, two) = (take(10, 1), take(40, 1));
    let (music, voice) = (mk(0, 150, TrackKind::Audio, None), mk(62, 30, TrackKind::Audio, None));
    let t = timeline(vec![
        track(TrackKind::Video, vec![one.0.clone(), two.0.clone()]),
        track(TrackKind::Video, vec![]),
        track(TrackKind::Audio, vec![one.1[0].clone(), two.1[0].clone(), voice.clone()]),
        track(TrackKind::Audio, vec![music.clone()]),
    ]);
    let all: std::collections::BTreeSet<Id> = [one.0.id, two.0.id, one.1[0].id, two.1[0].id].into();
    for (dx, sound_of_two) in [(0.0, 2), (15.0, 4)] {
        let mut i = interaction(t.clone());
        i.set_selection(all.clone());
        let c = commit(&mut i, pt(x(15.0), Y_V1), pt(x(15.0 + dx), Y_V2));
        assert_eq!([one.0.id, two.0.id].map(|id| track_of(&c.timeline, id)), [Some(1); 2]);
        assert!(whole(&c.timeline, 3, &music), "the music was cut at {dx}");
        assert!(whole(&c.timeline, 2, &voice), "the voice was cut at {dx}");
        assert_eq!(track_of(&c.timeline, one.1[0].id), Some(2));
        assert_eq!(track_of(&c.timeline, two.1[0].id), Some(sound_of_two), "at {dx}");
        for p in [&one, &two] {
            assert_eq!(start_of(&c.timeline, p.0.id), start_of(&c.timeline, p.1[0].id), "in sync at {dx}");
            assert_eq!(clip_of(&c.timeline, p.1[0].id).map(|c| c.duration()), Some(FD * 20), "at {dx}");
        }
    }
}

/// Takes whose sounds share a track while the pictures lie on two: they may pass over each other's old places.
#[test]
fn takes_from_two_tracks_do_not_cut_each_other() {
    let (low, high) = (take(20, 1), take(0, 1));
    let t = timeline(vec![
        track(TrackKind::Video, vec![low.0.clone()]),
        track(TrackKind::Video, vec![high.0.clone()]),
        track(TrackKind::Audio, vec![high.1[0].clone(), low.1[0].clone()]),
        track(TrackKind::Audio, vec![]),
    ]);
    let mut i = interaction(t);
    i.set_selection([low.0.id, low.1[0].id, high.0.id, high.1[0].id].into());
    let c = commit(&mut i, pt(x(25.0), Y_V1), pt(x(35.0), Y_V2));
    assert_eq!([low.0.id, high.0.id].map(|id| track_of(&c.timeline, id)), [Some(1), Some(4)]);
    for p in [&low, &high] {
        assert_eq!(track_of(&c.timeline, p.1[0].id), Some(2));
        assert_eq!(clip_of(&c.timeline, p.1[0].id).map(|c| c.duration()), Some(FD * 20));
    }
}

/// Dropped on a neighbor take, picture and sound of the neighbor are both replaced, as aimed at.
#[test]
fn over_a_neighbor_take_both_parts_are_replaced() {
    let (one, two) = (take(0, 1), take(20, 1));
    let t = timeline(vec![
        track(TrackKind::Video, vec![one.0.clone(), two.0.clone()]),
        track(TrackKind::Video, vec![]),
        track(TrackKind::Audio, vec![one.1[0].clone(), two.1[0].clone()]),
        track(TrackKind::Audio, vec![]),
    ]);
    let mut i = interaction(t);
    let c = commit(&mut i, pt(x(5.0), Y_V1), pt(x(15.0), Y_V1));
    assert_eq!(c.timeline.tracks.len(), 4);
    assert_eq!(track_of(&c.timeline, one.1[0].id), Some(2));
    assert_eq!(start_of(&c.timeline, two.0.id), start_of(&c.timeline, two.1[0].id));
}

/// Option pressed during the drag copies the take: the copy's sound lands neither on the original's nor in the music.
#[test]
fn a_copy_dragged_up_keeps_the_original_and_the_music() {
    let (v, a) = take(10, 1);
    let music = mk(0, 150, TrackKind::Audio, None);
    let t = timeline(vec![
        track(TrackKind::Video, vec![v.clone()]),
        track(TrackKind::Video, vec![]),
        track(TrackKind::Audio, a.clone()),
        track(TrackKind::Audio, vec![music.clone()]),
    ]);
    let mut i = interaction(t);
    i.mouse_down(pt(x(15.0), Y_V1), none());
    i.mouse_dragged(pt(x(15.0), Y_V2), GestureModifiers::OPTION);
    let c = i.mouse_up(pt(x(15.0), Y_V2), GestureModifiers::OPTION).unwrap();
    assert!(whole(&c.timeline, 0, &v) && whole(&c.timeline, 2, &a[0]), "the original changed");
    assert!(whole(&c.timeline, 3, &music), "the music was cut");
    assert_eq!(c.timeline.tracks[1].clips().len(), 1);
    assert_eq!(c.timeline.tracks.iter().map(|t| t.clips().len()).sum::<usize>(), 5);
}

/// A locked track is never changed; the sound on it does not hold back a picture that only changes its track.
#[test]
fn locked_tracks() {
    let (v, a) = take(10, 1);
    let t = |lock: usize| {
        let mut t = timeline(vec![
            track(TrackKind::Video, vec![v.clone()]),
            track(TrackKind::Video, vec![]),
            track(TrackKind::Audio, a.clone()),
            track(TrackKind::Audio, vec![]),
        ]);
        t.tracks[lock].is_locked = true;
        t
    };
    let mut i = interaction(t(2));
    let c = commit(&mut i, pt(x(15.0), Y_V1), pt(x(15.0), Y_V2));
    assert_eq!(track_of(&c.timeline, v.id), Some(1));
    assert!(whole(&c.timeline, 2, &a[0]));
    // Moving in time would tear the pair apart, and a locked aim refuses: nothing changes.
    for (lock, dx) in [(2, 7.0), (1, 0.0)] {
        let mut i = interaction(t(lock));
        let c = drag(&mut i, pt(x(15.0), Y_V1), pt(x(15.0 + dx), Y_V2), none());
        assert!(c.is_none_or(|c| whole(&c.timeline, 0, &v) && whole(&c.timeline, 2, &a[0])), "lock {lock}");
    }
}

/// The sound that has to make room says so while dragging.
#[test]
fn the_hint_names_the_track_the_sound_goes_to() {
    let (v, a) = take(40, 1);
    let voice = mk(0, 40, TrackKind::Audio, None);
    let t = timeline(vec![
        track(TrackKind::Video, vec![v.clone()]),
        track(TrackKind::Video, vec![]),
        track(TrackKind::Audio, vec![voice.clone(), a[0].clone()]),
    ]);
    let mut i = interaction(t);
    i.mouse_down(pt(x(45.0), Y_V1), none());
    i.mouse_dragged(pt(x(35.0), Y_V2), none());
    assert_eq!(i.move_hint(), Some("Audio goes to A2, A1 is in use"));
    i.mouse_dragged(pt(x(45.0), Y_V2), none());
    assert_eq!(i.move_hint(), None);
}

/// Fast Cut: a take lifted off the main track and an attached one moved along keep music and voice whole.
#[test]
fn fast_cut_drags_keep_other_audio_whole() {
    let (one, two, broll) = (take(0, 1), take(20, 1), take(60, 1));
    let main_end = mk(40, 60, TrackKind::Video, None);
    let (music, voice) = (mk(0, 100, TrackKind::Audio, None), mk(30, 30, TrackKind::Audio, None));
    let mut t = timeline(vec![
        track(TrackKind::Video, vec![one.0.clone(), two.0.clone(), main_end]),
        track(TrackKind::Video, vec![broll.0.clone()]),
        track(TrackKind::Audio, vec![one.1[0].clone(), two.1[0].clone()]),
        track(TrackKind::Audio, vec![voice.clone(), broll.1[0].clone()]),
        track(TrackKind::Audio, vec![music.clone()]),
    ]);
    t.edit_mode_store = Some(sq_core_model::TimelineEditMode::Magnetic);
    let length = |t: &Timeline, id: Id| clip_of(t, id).map(|c| c.duration());
    for (from, to) in [((5.0, Y_V1), (5.0, Y_V2)), ((25.0, Y_V1), (27.0, Y_V2)), ((65.0, Y_V2), (45.0, Y_V2))] {
        let mut i = interaction(t.clone());
        let c = commit(&mut i, pt(x(from.0), from.1), pt(x(to.0), to.1));
        assert_eq!(length(&c.timeline, music.id), Some(FD * 100), "the music was cut: {from:?}");
        assert_eq!(length(&c.timeline, voice.id), Some(FD * 30), "the voice was cut: {from:?}");
    }
}
