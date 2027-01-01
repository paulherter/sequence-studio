//! `SQ_DRIVE=<script>`: drives the real window from a text file, for the playback measurement (`scripts/q1-real-window.sh`).
//! One command per line, `#` starts a comment:
//! `wait <s>`, `play`, `pause`, `seek <s>`, `scrub <from_s> <to_s> <secs> [hz]` (seeks sweeping the range, default 30 per
//! second), `page edit|color`, `mark <name>` (a line on stderr), `repeat <n>` ... `end` (nests), `quit`.
//! The state machine takes the clock as an argument, so the tests need no window; the window loop applies the actions.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static COVERED: AtomicU64 = AtomicU64::new(0);

/// A script drives this run.
pub fn set_active() {
    ACTIVE.store(true, Ordering::Relaxed);
}

/// Whether a script drives this run.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Counts a presented frame whose picture a dialog or sheet covered (`present_dump::covered`): the driven steps of
/// that time did not reach the editor, and its pictures are not the picture.
pub fn note_cover() {
    COVERED.fetch_add(1, Ordering::Relaxed);
}

/// The line a driven run ends with; the measurement scripts take only "0 frames covered" (`lib-isolated-support.sh`).
pub fn covered_line() -> String {
    format!("drive: {} frames covered by a dialog or sheet", COVERED.load(Ordering::Relaxed))
}

/// What the window loop does for a due step.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Play,
    Pause,
    Seek(f64),
    Page { color: bool },
    Mark(String),
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
enum Command {
    Wait(f64),
    Do(Action),
    Scrub { from: f64, to: f64, secs: f64, hz: f64 },
}

/// A parsed script, run step by step.
pub struct Driver {
    queue: VecDeque<Command>,
    wait_until: Option<Instant>,
    scrub: Option<(Instant, Scrub)>,
}

#[derive(Clone, Debug, PartialEq)]
struct Scrub {
    from: f64,
    to: f64,
    secs: f64,
    hz: f64,
    sent: u64,
}

/// Parses `text`; the error names the first bad line.
fn parse(text: &str) -> Result<Vec<Command>, String> {
    let mut stack: Vec<(u32, Vec<Command>)> = vec![(1, Vec::new())];
    for (n, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let bad = |why: &str| format!("line {}: {why}: {line}", n + 1);
        let mut w = line.split_whitespace();
        let (word, args): (&str, Vec<&str>) = (w.next().unwrap_or(""), w.collect());
        let num = |i: usize| -> Result<f64, String> {
            args.get(i)
                .and_then(|a| a.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| bad("a number is missing"))
        };
        let top = stack.last_mut().ok_or_else(|| bad("unbalanced"))?;
        match word {
            "wait" => top.1.push(Command::Wait(num(0)?)),
            "play" => top.1.push(Command::Do(Action::Play)),
            "pause" => top.1.push(Command::Do(Action::Pause)),
            "seek" => top.1.push(Command::Do(Action::Seek(num(0)?))),
            "scrub" => {
                let hz = if args.len() > 3 { num(3)? } else { 30.0 };
                if hz <= 0.0 {
                    return Err(bad("hz must be above 0"));
                }
                top.1.push(Command::Scrub { from: num(0)?, to: num(1)?, secs: num(2)?, hz });
            }
            "page" => match args.first().copied() {
                Some("edit") => top.1.push(Command::Do(Action::Page { color: false })),
                Some("color") => top.1.push(Command::Do(Action::Page { color: true })),
                _ => return Err(bad("page takes edit or color")),
            },
            "mark" => top.1.push(Command::Do(Action::Mark(args.join(" ")))),
            "quit" => top.1.push(Command::Do(Action::Quit)),
            "repeat" => stack.push((num(0)? as u32, Vec::new())),
            "end" => {
                let (times, body) = stack.pop().ok_or_else(|| bad("unbalanced"))?;
                let outer = stack.last_mut().ok_or_else(|| bad("end without repeat"))?;
                for _ in 0..times {
                    outer.1.extend(body.iter().cloned());
                }
            }
            _ => return Err(bad("unknown command")),
        }
    }
    match stack.len() {
        1 => Ok(stack.remove(0).1),
        _ => Err("repeat without end".into()),
    }
}

impl Driver {
    /// A driver for `text`.
    pub fn new(text: &str) -> Result<Driver, String> {
        Ok(Driver { queue: parse(text)?.into(), wait_until: None, scrub: None })
    }

    /// The next action due at `now`, if any. Call again until `None` (a turn may owe several).
    pub fn poll(&mut self, now: Instant) -> Option<Action> {
        if let Some((start, s)) = &mut self.scrub {
            let due = (now.saturating_duration_since(*start).as_secs_f64() * s.hz).floor() as u64 + 1;
            let total = (s.secs * s.hz).floor() as u64;
            if s.sent >= total.max(1) {
                self.scrub = None;
            } else if s.sent < due {
                let k = s.sent as f64 / (total.max(2) - 1) as f64;
                s.sent += 1;
                return Some(Action::Seek(s.from + (s.to - s.from) * k.min(1.0)));
            } else {
                return None;
            }
        }
        if let Some(until) = self.wait_until {
            if now < until {
                return None;
            }
            self.wait_until = None;
        }
        match self.queue.pop_front()? {
            Command::Wait(s) => {
                self.wait_until = Some(now + Duration::from_secs_f64(s));
                None
            }
            Command::Do(a) => Some(a),
            Command::Scrub { from, to, secs, hz } => {
                self.scrub = Some((now, Scrub { from, to, secs, hz, sent: 0 }));
                self.poll(now)
            }
        }
    }

    /// The earliest time something is due (the loop wakes then), `None` when finished.
    pub fn next_due(&self, now: Instant) -> Option<Instant> {
        if let Some((start, s)) = &self.scrub {
            return Some((*start + Duration::from_secs_f64(s.sent as f64 / s.hz)).max(now));
        }
        match (self.wait_until, self.queue.is_empty()) {
            (Some(t), _) => Some(t),
            (None, false) => Some(now),
            (None, true) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, step_ms: u64, steps: u64) -> Vec<Action> {
        let mut d = Driver::new(text).expect("script");
        let t0 = Instant::now();
        let mut out = Vec::new();
        for i in 0..steps {
            let now = t0 + Duration::from_millis(i * step_ms);
            while let Some(a) = d.poll(now) {
                out.push(a);
            }
        }
        out
    }

    #[test]
    fn commands_run_in_order_and_waits_hold_the_next_step() {
        let got = run("play\nwait 1\nseek 2.5 # jump\nquit", 100, 30);
        assert_eq!(got, vec![Action::Play, Action::Seek(2.5), Action::Quit]);
        assert_eq!(run("play\nwait 1\nquit", 100, 5), vec![Action::Play], "the quit waits for the second");
    }

    #[test]
    fn repeat_blocks_unroll_and_nest() {
        let got = run("repeat 2\nrepeat 2\nmark a\nend\nmark b\nend", 10, 5);
        let names: Vec<String> =
            got.iter().map(|a| if let Action::Mark(m) = a { m.clone() } else { String::new() }).collect();
        assert_eq!(names, ["a", "a", "b", "a", "a", "b"]);
    }

    #[test]
    fn a_scrub_sweeps_the_range_at_the_given_rate() {
        let got = run("scrub 0 10 1 10", 10, 300);
        let seeks: Vec<f64> =
            got.iter().filter_map(|a| if let Action::Seek(t) = a { Some(*t) } else { None }).collect();
        assert_eq!(seeks.len(), 10, "{seeks:?}");
        assert_eq!(seeks[0], 0.0);
        assert!((seeks[9] - 10.0).abs() < 1e-9);
        assert!(seeks.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn a_scrub_hands_over_to_the_next_command_after_its_time() {
        let got = run("scrub 0 1 1 10\npage color\nquit", 10, 300);
        assert_eq!(got.len(), 12);
        assert_eq!(got[10], Action::Page { color: true });
        assert_eq!(got[11], Action::Quit);
    }

    #[test]
    fn the_quit_line_counts_covered_frames() {
        assert_eq!(covered_line(), "drive: 0 frames covered by a dialog or sheet");
        note_cover();
        note_cover();
        assert_eq!(covered_line(), "drive: 2 frames covered by a dialog or sheet");
    }

    #[test]
    fn bad_scripts_name_the_line() {
        assert!(parse("play\nfly 3").unwrap_err().starts_with("line 2"));
        assert!(parse("repeat 2\nplay").is_err());
        assert!(parse("end").is_err());
        assert!(parse("page blue").is_err());
        assert!(parse("seek x").is_err());
    }
}
