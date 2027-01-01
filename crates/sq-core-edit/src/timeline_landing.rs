//! Where moved, pasted and copied clips come to rest. The clip that was aimed at a track (the lead) replaces what it
//! covers there. What only comes along (linked sound, the other channel) never cuts anything else: it may replace the
//! partners of what its lead replaced, otherwise it goes to a free track.

use crate::timeline_edits::{CopySpec, commit, require_unlocked};
use sq_core_model::{Clip, CowVec, EditError, Member, Timeline, Track, TrackKind};
use sq_core_time::{Id, IdSource, Time, TimeRange};
use std::collections::{BTreeMap, BTreeSet};

/// One linked group on its way: the lead clip goes to `to` (on `track` when given), its partners keep their distance to it
/// and their tracks, except those named in `partners`.
#[derive(Clone, Copy, Debug)]
pub struct ClipMove<'a> {
    /// The clip that was aimed.
    pub clip: Id,
    /// Its new start.
    pub to: Time,
    /// Its new track; `None` keeps the track.
    pub track: Option<Id>,
    /// Partners that change their track too.
    pub partners: &'a BTreeMap<Id, Id>,
    /// Option-drag: the originals stay and copies move.
    pub copy: Option<&'a CopySpec>,
}

/// `extension Timeline` of the moves that keep other clips whole.
pub trait TimelineLandingExt {
    /// Moves several linked groups in one step: all are lifted first, so they never cut each other's old places. A group
    /// that would start before 0 stops there. Parts that neither move nor change their track are left alone, also on a
    /// locked track.
    fn move_groups(&mut self, moves: &[ClipMove], ids: &mut dyn IdSource) -> Result<(), EditError>;

    /// The track for a sound that comes along with a picture: `wanted` when `range` is free there, or holds only partners of
    /// what the picture on `lead` replaces; else the next free one further out. `None`: a new track is needed.
    fn track_beside(&self, lead: Option<Id>, wanted: Id, range: TimeRange) -> Option<Id>;
}

/// A clip and the index of the track it goes to.
pub(crate) type Landing = (Clip, usize);

fn covered(t: &Track, r: TimeRange) -> impl Iterator<Item = &Clip> {
    t.clips().iter().filter(move |c| c.timeline().overlaps(&r))
}

/// The next unlocked track of the same kind further out than `from` with nothing in `r`.
fn free_track(tracks: &[Track], from: usize, r: TimeRange) -> Option<usize> {
    let kind = tracks.get(from)?.kind;
    (from + 1..tracks.len())
        .find(|&i| tracks[i].kind == kind && !tracks[i].is_locked && covered(&tracks[i], r).next().is_none())
}

/// Puts the clips on their tracks (indexes into `work`): `leads` replace what they cover, `along` as described above.
pub(crate) fn land(
    work: &mut CowVec<Track>,
    leads: Vec<Landing>,
    along: Vec<Landing>,
    ids: &mut dyn IdSource,
) -> Result<(), EditError> {
    let mut struck: BTreeSet<Id> = BTreeSet::new();
    for (c, i) in &leads {
        struck.extend(covered(&work[*i], c.timeline()).filter_map(|x| x.link));
    }
    let landed: BTreeSet<Id> = leads.iter().chain(&along).map(|(c, _)| c.id).collect();
    let mut relinks: BTreeMap<Id, Id> = BTreeMap::new();
    for (c, i) in leads {
        work[i].overwrite_relinking(c, &mut relinks, ids)?;
    }
    for (c, i) in along {
        let r = c.timeline();
        // A right half cut off by a lead carries the new link of its group.
        let goes = |x: &Clip| {
            x.link.is_some_and(|l| {
                struck.contains(&l) || relinks.iter().any(|(old, new)| *new == l && struck.contains(old))
            })
        };
        let at = if !work[i].is_locked && covered(&work[i], r).all(|x| !landed.contains(&x.id) && goes(x)) {
            i
        } else if let Some(free) = free_track(work, i, r) {
            free
        } else {
            work.push(Track::new(ids.next_id(), c.kind));
            work.len() - 1
        };
        work[at].overwrite_relinking(c, &mut relinks, ids)?;
    }
    Ok(())
}

/// Splits clips that arrive together by the picture: each picture is aimed, its sounds come along. Without any picture the
/// first of each linked group is aimed.
pub(crate) fn sort_out(clips: Vec<Landing>) -> (Vec<Landing>, Vec<Landing>) {
    let pictures = clips.iter().any(|(c, _)| c.kind == TrackKind::Video);
    let mut led: BTreeSet<Id> = BTreeSet::new();
    clips
        .into_iter()
        .partition(|(c, _)| if pictures { c.kind == TrackKind::Video } else { c.link.is_none_or(|l| led.insert(l)) })
}

impl TimelineLandingExt for Timeline {
    fn move_groups(&mut self, moves: &[ClipMove], ids: &mut dyn IdSource) -> Result<(), EditError> {
        let index_of = |id: Id, kind: TrackKind| {
            let i = self.tracks.iter().position(|t| t.id == id).ok_or(EditError::ClipNotFound)?;
            if self.tracks[i].kind != kind {
                return Err(EditError::WrongTrackKind);
            }
            if self.tracks[i].is_locked {
                return Err(EditError::TrackLocked);
            }
            Ok(i)
        };
        let mut lifted: Vec<Member> = Vec::new();
        let (mut leads, mut along) = (Vec::new(), Vec::new());
        for mv in moves {
            let group = self.linked_group(mv.clip)?;
            let mut d = mv.to - group[0].clip.start;
            for m in &group {
                d = d.max(Time::ZERO - m.clip.start);
            }
            let mut dests: Vec<usize> = Vec::with_capacity(group.len());
            for (n, m) in group.iter().enumerate() {
                let aim = if n == 0 { mv.track } else { mv.partners.get(&m.clip.id).copied() };
                dests.push(aim.map_or(Ok(m.track), |t| index_of(t, m.clip.kind))?);
            }
            if d == Time::ZERO && group.iter().zip(&dests).all(|(m, to)| m.track == *to) {
                continue;
            }
            for (n, (m, dest)) in group.into_iter().zip(dests).enumerate() {
                let mut c = m.clip.clone();
                c.start += d;
                if let Some(copy) = mv.copy {
                    c.id = copy.ids.get(&m.clip.id).copied().unwrap_or_else(|| ids.next_id());
                    if c.link.is_some() {
                        c.link = Some(copy.link);
                    }
                    c.bundle = None; // a copy never joins the original's bundle
                } else if d == Time::ZERO && dest == m.track {
                    continue;
                }
                if mv.copy.is_none() {
                    lifted.push(m);
                } else if self.tracks[m.track].is_locked {
                    return Err(EditError::TrackLocked);
                }
                if n == 0 { leads.push((c, dest)) } else { along.push((c, dest)) }
            }
        }
        require_unlocked(self, &lifted)?;
        let mut work = self.tracks.clone();
        for m in &lifted {
            work[m.track].remove(m.clip.id);
        }
        land(&mut work, leads, along, ids)?;
        self.tracks = commit(work)?;
        Ok(())
    }

    fn track_beside(&self, lead: Option<Id>, wanted: Id, range: TimeRange) -> Option<Id> {
        let i = self.tracks.iter().position(|t| t.id == wanted)?;
        let struck: BTreeSet<Id> = lead
            .and_then(|l| self.track(l))
            .map(|t| covered(t, range).filter_map(|c| c.link).collect())
            .unwrap_or_default();
        let t = &self.tracks[i];
        if t.is_locked || covered(t, range).all(|c| c.link.is_some_and(|l| struck.contains(&l))) {
            return Some(wanted); // a locked track refuses the edit, as before
        }
        free_track(&self.tracks, i, range).map(|i| self.tracks[i].id)
    }
}
