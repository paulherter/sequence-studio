//! Keys, paste and duplicate never cut something on a track that was not aimed at.

use crate::timeline_clipboard::TimelineClipboardExt as _;
use crate::timeline_duplicate::TimelineDuplicateExt as _;
use crate::timeline_edits::fixtures::*;
use sq_core_model::TrackKind::{Audio, Video};
use sq_core_model::{Clip, EditError, Timeline};
use sq_core_time::{Id, SequentialIds};
use std::collections::BTreeSet;

fn ids() -> SequentialIds {
    SequentialIds::default()
}

/// A take of `dur` seconds: picture and sound, linked.
fn take(start: i64, dur: i64) -> (Clip, Clip) {
    let l = Some(link());
    (clip(start, dur, 0, Video, l, None), clip(start, dur, 0, Audio, l, None))
}

fn lane_of(t: &Timeline, id: Id) -> Option<usize> {
    t.tracks.iter().position(|x| x.clip(id).is_some())
}

/// `c` is still on track `lane`, unchanged.
fn whole(t: &Timeline, lane: usize, c: &Clip) -> bool {
    t.tracks[lane].clip(c.id).is_some_and(|now| now.start == c.start && now.source == c.source)
}

fn both(p: &(Clip, Clip)) -> BTreeSet<Id> {
    BTreeSet::from([p.0.id, p.1.id])
}

#[test]
fn the_key_for_one_track_up_leaves_the_music_whole() {
    let (p, music) = (take(0, 5), a(0, 30));
    let mut t = timeline(vec![
        track(Video, vec![p.0.clone()]),
        track(Video, vec![]),
        track(Audio, vec![p.1.clone()]),
        track(Audio, vec![music.clone()]),
    ]);
    assert_eq!(t.move_to_lane(&both(&p), true, &mut ids()), Ok(true));
    assert_eq!(lane_of(&t, p.0.id), Some(1));
    assert!(whole(&t, 3, &music), "{:?}", spans(&t.tracks[3]));
    assert!(whole(&t, 2, &p.1), "the sound keeps its track");
}

#[test]
fn the_key_moves_the_sound_along_where_its_track_is_free() {
    let p = take(0, 5);
    let tracks = |v: [Vec<Clip>; 2], a: [Vec<Clip>; 2]| {
        let ([v0, v1], [a0, a1]) = (v, a);
        timeline(vec![track(Video, v0), track(Video, v1), track(Audio, a0), track(Audio, a1)])
    };
    let mut t = tracks([vec![p.0.clone()], vec![]], [vec![p.1.clone()], vec![]]);
    assert_eq!(t.move_to_lane(&both(&p), true, &mut ids()), Ok(true));
    assert_eq!((lane_of(&t, p.0.id), lane_of(&t, p.1.id)), (Some(1), Some(3)));
    // Picture on V2, sound still on A1: down again works, the sound has nowhere to go and stays.
    let mut t = tracks([vec![], vec![p.0.clone()]], [vec![p.1.clone()], vec![]]);
    assert_eq!(t.move_to_lane(&both(&p), false, &mut ids()), Ok(true));
    assert_eq!((lane_of(&t, p.0.id), lane_of(&t, p.1.id)), (Some(0), Some(2)));
}

#[test]
fn a_locked_sound_track_is_left_alone_by_the_key() {
    let (p, music) = (take(0, 5), a(0, 30));
    let mut t = timeline(vec![
        track(Video, vec![p.0.clone()]),
        track(Video, vec![]),
        track(Audio, vec![p.1.clone()]),
        locked(track(Audio, vec![music.clone()])),
    ]);
    assert_eq!(t.move_to_lane(&both(&p), true, &mut ids()), Ok(true));
    assert!(whole(&t, 3, &music) && whole(&t, 2, &p.1));
}

#[test]
fn nudging_a_picture_does_not_cut_a_voice_beside_its_sound() {
    // The picture on V2 has free space; its sound shares A1 with a voice.
    let (p, voice) = (take(10, 5), a(0, 10));
    let mut t = timeline(vec![
        track(Video, vec![]),
        track(Video, vec![p.0.clone()]),
        track(Audio, vec![voice.clone(), p.1.clone()]),
    ]);
    assert_eq!(t.nudge(&both(&p), s(-3), &mut ids()), Ok(s(-3)));
    assert!(whole(&t, 2, &voice), "{:?}", spans(&t.tracks[2]));
    let sound = t.find(p.1.id).expect("the sound");
    assert_eq!((sound.clip.start, sound.track), (s(7), 3), "in sync, on a track of its own");
}

#[test]
fn nudging_over_the_neighbor_take_overwrites_picture_and_sound_together() {
    let (left, right) = (take(0, 5), take(5, 5));
    let mut t = timeline(vec![
        track(Video, vec![left.0.clone(), right.0.clone()]),
        track(Audio, vec![left.1.clone(), right.1.clone()]),
    ]);
    assert_eq!(t.nudge(&both(&right), s(-1), &mut ids()), Ok(s(-1)));
    assert_eq!(t.tracks.len(), 2);
    assert_eq!(spans(&t.tracks[0]), [[0, 4], [4, 9]]);
    assert_eq!(spans(&t.tracks[1]), [[0, 4], [4, 9]]);
}

#[test]
fn a_pasted_sound_goes_beside_what_is_already_there() {
    // Picture on V2, sound on A1: pasted over the main voice, the picture is free on V2, the sound is not on A1.
    let (p, main) = (take(0, 5), take(5, 20));
    let mut t = timeline(vec![
        track(Video, vec![main.0.clone()]),
        track(Video, vec![p.0.clone()]),
        track(Audio, vec![p.1.clone(), main.1.clone()]),
    ]);
    let cb = t.clipboard(&both(&p)).expect("copied");
    let made = t.paste(&cb, s(10), None, false, &mut ids()).expect("pasted");
    assert!(whole(&t, 0, &main.0) && whole(&t, 2, &main.1), "{:?}", spans(&t.tracks[2]));
    let lanes: BTreeSet<_> = made.iter().filter_map(|i| lane_of(&t, *i)).collect();
    assert_eq!(lanes, BTreeSet::from([1, 3]));
}

#[test]
fn a_take_pasted_over_a_take_replaces_picture_and_sound() {
    let (p, main) = (take(0, 5), take(5, 20));
    let mut t = timeline(vec![
        track(Video, vec![p.0.clone(), main.0.clone()]),
        track(Audio, vec![p.1.clone(), main.1.clone()]),
    ]);
    let cb = t.clipboard(&both(&p)).expect("copied");
    assert!(t.paste(&cb, s(10), None, false, &mut ids()).is_ok());
    assert_eq!(t.tracks.len(), 2);
    assert_eq!(spans(&t.tracks[1]), [[0, 5], [5, 10], [10, 15], [15, 25]]);
}

#[test]
fn a_duplicate_does_not_cut_the_voice_after_it() {
    let (p, voice) = (take(0, 5), a(5, 10));
    let mut t = timeline(vec![track(Video, vec![p.0.clone()]), track(Audio, vec![p.1.clone(), voice.clone()])]);
    assert!(t.duplicate(&both(&p), &mut ids()).is_ok());
    assert!(whole(&t, 1, &voice), "{:?}", spans(&t.tracks[1]));
}

#[test]
fn a_locked_track_still_refuses_what_is_aimed_at_it() {
    let p = take(0, 5);
    let mut t =
        timeline(vec![track(Video, vec![p.0.clone()]), locked(track(Video, vec![])), track(Audio, vec![p.1.clone()])]);
    assert_eq!(t.move_to_lane(&both(&p), true, &mut ids()), Err(EditError::TrackLocked));
}
