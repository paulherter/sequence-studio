//! A dragged clip lands on the track it is shown on: the rows stand still during the drag, and a new track is made only
//! past the outer edge of the tracks. Every case ends with a real drop on an `EditorSession`.

use crate::action::TimelineAction;
use crate::drop::{TimelineDropSource, drop_items};
use crate::panel_tests::{Rig, uid};
use sq_core_edit::timeline_source_edit::SourceStreams;
use sq_core_model::{
    CaptionTrack, Clip, MediaFingerprint, MediaRef, Project, SequenceFormat, Timeline, Track, TrackKind,
};
use sq_core_time::{Id, SequentialIds, Time, TimeRange};
use sq_editor_session::{EditorSession, SessionDeps};
use sq_timeline_ui::TimelineGeometry;
use std::path::PathBuf;

const FD: Time = Time::new(1, 25);
const BOTH: u128 = 40;
const PICTURE: u128 = 41;
const SOUND: u128 = 42;

fn media(n: u128, video: bool, audio: bool) -> MediaRef {
    let mut m = MediaRef::new(uid(n), "m", &format!("/nonexistent/{n}.mov"), MediaFingerprint::new(n as i64));
    m.duration = Some(FD * 50);
    let mut info = serde_json::json!({"duration": {"value": 50, "timescale": 25}});
    if video {
        info["video"] = serde_json::json!({"width": 1920, "height": 1080, "codec": "avc1", "bitDepth": 8,
            "chroma": "4:2:0", "nominalFrameDuration": {"value": 1, "timescale": 25}, "isVariableFrameRate": false});
    }
    if audio {
        info["audio"] = serde_json::json!({"sampleRate": 48000, "channels": 2, "codec": "lpcm"});
    }
    m.info = Some(serde_json::from_value(info).expect("media info"));
    m
}

/// How the timeline stands when the drag comes in.
#[derive(Clone, Copy, Debug)]
struct View {
    video: u128,
    audio: u128,
    captions: u128,
    height: f32,
    /// Part of the vertical overflow scrolled away, 0 to 1.
    scrolled: f64,
    /// Points per second and horizontal scroll.
    zoom: Option<(f64, f64)>,
    fit_all: bool,
    split: f64,
    /// Row heights set by hand (40 / 32 points), with free space above and below the tracks.
    by_hand: bool,
    /// Music under everything on A2.
    music: bool,
}

const PLAIN: View = View {
    video: 4,
    audio: 4,
    captions: 0,
    height: 420.0,
    scrolled: 0.0,
    zoom: None,
    fit_all: false,
    split: 0.5,
    by_hand: false,
    music: false,
};

/// The rough cut on V1/A1 (400 frames), all other tracks empty.
fn rig(v: View) -> Rig {
    let main =
        |n: u128, kind| Clip::new(uid(n), "main", uid(BOTH), kind, TimeRange::new(Time::ZERO, FD * 400), Time::ZERO);
    let mut tracks = Vec::new();
    for i in 0..v.video {
        let mut t = Track::new(uid(100 + i), TrackKind::Video);
        if i == 0 {
            t.set_clips(vec![main(10, TrackKind::Video)]);
        }
        tracks.push(t);
    }
    for i in 0..v.audio {
        let mut t = Track::new(uid(200 + i), TrackKind::Audio);
        if i == 0 {
            t.set_clips(vec![main(11, TrackKind::Audio)]);
        }
        if i == 1 && v.music {
            t.set_clips(vec![main(12, TrackKind::Audio)]);
        }
        tracks.push(t);
    }
    let mut tl = Timeline::new(uid(9000), "t", SequenceFormat::new(FD), tracks);
    tl.caption_tracks = (0..v.captions)
        .map(|i| {
            let json = serde_json::json!({"id": uid(300 + i).to_string(), "name": "C", "items": []});
            serde_json::from_value::<CaptionTrack>(json).expect("caption track")
        })
        .collect();
    let media = vec![media(BOTH, true, true), media(PICTURE, true, false), media(SOUND, false, true)];
    let mut deps = SessionDeps::headless(std::env::temp_dir().join("sq-drop-track-tests"));
    deps.ids = Box::new(SequentialIds::default());
    let mut s = EditorSession::new(Project::new(uid(7000), "P", media, vec![tl]), deps);
    s.set_active_timeline(uid(9000));
    let mut r = Rig::from_session(s, 1000.0, v.height);
    r.p.geometry.fit_all_tracks = v.fit_all;
    r.p.geometry.split_fraction = v.split;
    if v.by_hand {
        for t in r
            .tl()
            .tracks
            .iter()
            .map(|t| (t.id, if t.kind == TrackKind::Video { 40.0 } else { 32.0 }))
            .collect::<Vec<_>>()
        {
            r.p.geometry.height_overrides.insert(t.0, t.1);
        }
    }
    if let Some((pps, x)) = v.zoom {
        r.p.geometry.points_per_second = pps;
        r.p.geometry.scroll_x = x;
    }
    r.p.geometry.scroll_y = r.p.max_scroll_y() * v.scrolled;
    r.p.clamp_scroll();
    r
}

fn views() -> Vec<View> {
    let many = View { video: 12, audio: 10, height: 300.0, ..PLAIN };
    vec![
        PLAIN,
        View { by_hand: true, ..PLAIN },
        View { by_hand: true, height: 520.0, captions: 1, ..PLAIN },
        View { video: 1, audio: 1, ..PLAIN },
        View { video: 2, audio: 2, ..PLAIN },
        View { video: 2, audio: 2, height: 260.0, ..PLAIN },
        View { captions: 2, ..PLAIN },
        View { split: 0.3, ..PLAIN },
        View { split: 0.8, ..PLAIN },
        View { fit_all: true, ..PLAIN },
        View { zoom: Some((400.0, 900.0)), ..PLAIN },
        View { zoom: Some((3.0, 0.0)), ..PLAIN },
        many,
        View { scrolled: 0.5, ..many },
        View { scrolled: 1.0, ..many },
        View { scrolled: 0.7, zoom: Some((250.0, 300.0)), ..many },
    ]
}

/// Everything on the timeline as (track, clip, start, length), to see what a drop touched.
fn contents(r: &Rig) -> Vec<(Id, Id, Time, Time)> {
    r.tl().tracks.iter().flat_map(|t| t.clips().iter().map(|c| (t.id, c.id, c.start, c.timeline().duration))).collect()
}

/// Tracks that got a new clip.
fn landed(r: &Rig, before: &[(Id, Id, Time, Time)]) -> Vec<Id> {
    let old: Vec<Id> = before.iter().map(|c| c.1).collect();
    let mut out: Vec<Id> = contents(r).iter().filter(|c| !old.contains(&c.1)).map(|c| c.0).collect();
    out.dedup();
    out
}

/// Drags `source` in from the panel's right edge, over `y`, and shows what the ghost says before the release.
fn hover(r: &mut Rig, source: &TimelineDropSource, streams: SourceStreams, x: f64, y: f64) -> Vec<Id> {
    for (px, py) in [(995.0, 200.0), (x + 40.0, y + 30.0), (x, y)] {
        let items = drop_items(source, &r.s, streams);
        r.p.drop_hover(items, px as f32, py as f32, false, true, streams);
    }
    r.p.drop_preview.ghosts().iter().map(|g| g.track).collect()
}

fn visible(r: &Rig, y: f64) -> bool {
    y >= TimelineGeometry::RULER_HEIGHT && y < r.p.track_area_height()
}

/// The points of a row a hand aims at: just inside both edges and the middle.
fn aims(top: f64, height: f64) -> [f64; 3] {
    [top + 1.0, top + height / 2.0, top + height - 1.5]
}

#[test]
fn a_project_clip_lands_on_the_track_under_the_pointer() {
    for v in views() {
        for (n, sound) in [(BOTH, true), (PICTURE, false)] {
            let rows = rig(v).p.rows();
            for row in rows.iter().filter(|r| r.kind == TrackKind::Video) {
                for y in aims(row.y, row.height) {
                    let mut r = rig(v);
                    if !visible(&r, y) {
                        continue;
                    }
                    let case = format!("{v:?} media {n} on {} at y {y}", row.label);
                    let before = contents(&r);
                    let ghosts = hover(&mut r, &TimelineDropSource::Media(vec![uid(n)]), SourceStreams::Both, 500.0, y);
                    assert_eq!(r.p.rows(), rows, "the tracks moved: {case}");
                    assert_eq!(ghosts.first(), Some(&row.track), "shown elsewhere: {case}");
                    let a = r.p.drop_commit(vec![uid(n)], 500.0, y as f32, false);
                    r.run(a);
                    let tracks = landed(&r, &before);
                    assert_eq!(tracks.first(), Some(&row.track), "landed elsewhere: {case}");
                    assert_eq!(tracks.len(), if sound { 2 } else { 1 }, "{case}");
                    // The rough cut stays whole unless the drop was aimed at it.
                    if row.track != uid(100) {
                        for old in &before {
                            assert!(contents(&r).contains(old), "the main take was cut: {case}");
                        }
                    }
                }
            }
        }
    }
}

/// Music on the audio track that belongs to the aimed video track: the sound goes beside it, and the ghost says so.
#[test]
fn the_sound_of_a_dropped_clip_never_cuts_other_audio() {
    for v in views().into_iter().filter(|v| v.audio >= 2) {
        let v = View { music: true, ..v };
        let rows = rig(v).p.rows();
        let v2 = rows.iter().find(|r| r.track == uid(101)).expect("V2").clone();
        let y = v2.y + v2.height / 2.0;
        // V2 itself, and the new track above the last one.
        for y in [y, rows[0].y - 4.0] {
            let mut r = rig(v);
            if !visible(&r, y) {
                continue;
            }
            let case = format!("{v:?} at y {y}");
            let before = contents(&r);
            hover(&mut r, &TimelineDropSource::Media(vec![uid(BOTH)]), SourceStreams::Both, 500.0, y);
            let ghosts = r.p.drop_preview.ghosts().to_vec();
            let a = r.p.drop_commit(vec![uid(BOTH)], 500.0, y as f32, false);
            r.run(a);
            for old in &before {
                assert!(contents(&r).contains(old), "something was cut: {case}");
            }
            let tracks = landed(&r, &before);
            assert_eq!(tracks.len(), 2, "{case}");
            let sound = ghosts.iter().find(|g| g.kind == TrackKind::Audio).expect("a ghost of the sound");
            let audio: Vec<Id> = r.tl().tracks.iter().filter(|t| t.kind == TrackKind::Audio).map(|t| t.id).collect();
            let shown = sound.new_track_ordinal.map_or(Some(sound.track), |n| audio.get(n).copied());
            assert_eq!(shown, Some(tracks[1]), "the sound landed elsewhere than shown: {case}");
        }
    }
}

#[test]
fn a_sound_lands_on_the_audio_track_under_the_pointer() {
    for v in views() {
        let rows = rig(v).p.rows();
        for row in rows.iter().filter(|r| r.kind == TrackKind::Audio) {
            for y in aims(row.y, row.height) {
                let mut r = rig(v);
                if !visible(&r, y) {
                    continue;
                }
                let case = format!("{v:?} on {} at y {y}", row.label);
                let before = contents(&r);
                let source = TimelineDropSource::Media(vec![uid(SOUND)]);
                let ghosts = hover(&mut r, &source, SourceStreams::Both, 500.0, y);
                assert_eq!(ghosts, vec![row.track], "shown elsewhere: {case}");
                let a = r.p.drop_commit(vec![uid(SOUND)], 500.0, y as f32, false);
                r.run(a);
                assert_eq!(landed(&r, &before), vec![row.track], "landed elsewhere: {case}");
            }
        }
    }
}

/// The Source monitor drags one stream or both, files come with guessed streams: the same rows.
#[test]
fn source_monitor_and_file_drags_aim_at_the_same_tracks() {
    let media = TimelineDropSource::Media(vec![uid(BOTH)]);
    let file = TimelineDropSource::Files(vec![PathBuf::from("/nonexistent/x.mov")]);
    for v in views() {
        let rows = rig(v).p.rows();
        for (source, streams, kind) in [
            (&media, SourceStreams::Both, TrackKind::Video),
            (&media, SourceStreams::VideoOnly, TrackKind::Video),
            (&media, SourceStreams::AudioOnly, TrackKind::Audio),
            (&file, SourceStreams::Both, TrackKind::Video),
        ] {
            for row in rows.iter().filter(|r| r.kind == kind) {
                let y = row.y + row.height / 2.0;
                let mut r = rig(v);
                if !visible(&r, y) {
                    continue;
                }
                let case = format!("{v:?} {source:?} {streams:?} on {}", row.label);
                let ghosts = hover(&mut r, source, streams, 500.0, y);
                assert_eq!(ghosts.first(), Some(&row.track), "shown elsewhere: {case}");
                match r.p.drop_commit(vec![uid(BOTH)], 500.0, y as f32, false).as_slice() {
                    [TimelineAction::DropMedia { track, new_track, .. }] => {
                        assert_eq!((*track, *new_track), (Some(row.track), None), "{case}");
                    }
                    other => panic!("no drop: {case}: {other:?}"),
                }
            }
        }
    }
}

/// Above the top video track a drop makes a new top track, with its sound; nothing that is there is touched.
#[test]
fn above_the_top_track_a_new_video_track_is_made() {
    for v in views() {
        let rows = rig(v).p.rows();
        let top = rows[0].y;
        if top < TimelineGeometry::RULER_HEIGHT {
            continue; // scrolled away: its edge cannot be passed
        }
        for y in [top - 1.0, top - 12.0, (TimelineGeometry::RULER_HEIGHT + top) / 2.0 - 1.0] {
            let mut r = rig(v);
            let case = format!("{v:?} at y {y}");
            let before = contents(&r);
            hover(&mut r, &TimelineDropSource::Media(vec![uid(BOTH)]), SourceStreams::Both, 500.0, y);
            assert_eq!(r.p.rows(), rows, "the tracks moved: {case}");
            let kinds: Vec<TrackKind> = r.p.drop_preview.ghosts().iter().map(|g| g.kind).collect();
            assert_eq!(kinds, [TrackKind::Video, TrackKind::Audio], "the sound is shown too: {case}");
            let a = r.p.drop_commit(vec![uid(BOTH)], 500.0, y as f32, false);
            r.run(a);
            let videos: Vec<Id> = r.tl().tracks.iter().filter(|t| t.kind == TrackKind::Video).map(|t| t.id).collect();
            assert_eq!(videos.len() as u128, v.video + 1, "{case}");
            assert_eq!(landed(&r, &before).first(), videos.last(), "{case}");
            for old in &before {
                assert!(contents(&r).contains(old), "the main take was cut: {case}");
            }
        }
    }
}

/// Below the last audio track a sound gets a new audio track; a picture has nothing to land on there and stays out.
#[test]
fn below_the_last_track_a_new_audio_track_is_made() {
    for v in views() {
        let rows = rig(v).p.rows();
        let bottom = rows.last().expect("rows").bottom();
        if bottom + 1.0 >= f64::from(v.height) {
            continue;
        }
        let y = bottom + 1.0;
        for n in [BOTH, SOUND, PICTURE] {
            let mut r = rig(v);
            let case = format!("{v:?} media {n} at y {y}");
            let before = contents(&r);
            hover(&mut r, &TimelineDropSource::Media(vec![uid(n)]), SourceStreams::Both, 500.0, y);
            assert_eq!(r.p.rows(), rows, "the tracks moved: {case}");
            let a = r.p.drop_commit(vec![uid(n)], 500.0, y as f32, false);
            r.run(a);
            let audios: Vec<Id> = r.tl().tracks.iter().filter(|t| t.kind == TrackKind::Audio).map(|t| t.id).collect();
            if n == PICTURE {
                assert_eq!(contents(&r), before, "{case}");
                continue;
            }
            assert_eq!(audios.len() as u128, v.audio + 1, "{case}");
            assert_eq!(landed(&r, &before), vec![audios[audios.len() - 1]], "{case}");
            for old in &before {
                assert!(contents(&r).contains(old), "the main take was cut: {case}");
            }
        }
    }
}

/// Leaving the panel and coming back changes neither the rows nor the scroll position.
#[test]
fn a_drag_that_leaves_puts_nothing_out_of_place() {
    for v in views() {
        let mut r = rig(v);
        let (rows, scroll) = (r.p.rows(), (r.p.geometry.scroll_x, r.p.geometry.scroll_y));
        hover(&mut r, &TimelineDropSource::Media(vec![uid(BOTH)]), SourceStreams::Both, 500.0, 120.0);
        assert_eq!(r.p.rows(), rows, "{v:?}");
        r.p.drop_exit();
        assert_eq!(r.p.rows(), rows, "{v:?}");
        assert_eq!((r.p.geometry.scroll_x, r.p.geometry.scroll_y), scroll, "{v:?}");
    }
}
