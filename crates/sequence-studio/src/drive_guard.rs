//! An automated run of the app never works on the user's real support folder: a bench, shot, soak or export mode on
//! the command line, or a run switch in the environment (`SQ_DRIVE`, `SQ_WINDOW_PLAYLOG`, ...). Such runs wrote bench
//! projects into the real recents and left autosaves and crash markers there, so the next start asked to recover them.
//! An automated run ends with an error unless `SQ_SUPPORT_DIR` names a folder outside the real one. The scripts give
//! every launch a new folder (`scripts/lib-isolated-support.sh`). Checks: `tests/b19_drive_guard.rs`, `tests/b19_mode_guard.rs`.

use crate::cli::Mode;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The command-line flags of the automated modes. `--export`, `--list-presets` and `--desktop-entry` are the user's own
/// tools: `--export` is the documented command-line export and works on the real folder. Together with a run switch
/// ([`RUN_SWITCHES`]) an export is an automated run like any other.
pub const MODE_FLAGS: [&str; 14] = [
    "--ui-shot",
    "--a11y-dump",
    "--use-pass",
    "--play-bench",
    "--edit-bench",
    "--workflow-bench",
    "--play-start",
    "--soak",
    "--engine-bench",
    "--present-check",
    "--start-error-shot",
    "--perf-project",
    "--bench-project",
    "--mask-eval",
];

/// Environment switches that make a window run an automated one (a script drives, measures or records it).
pub const RUN_SWITCHES: [&str; 11] = [
    "SQ_DRIVE",
    "SQ_PRESENT_DUMP",
    "SQ_FRAME_CSV",
    "SQ_RSS_LOG",
    "SQ_WINDOW_SCRUBLOG",
    "SQ_WINDOW_PLAYLOG",
    "SQ_RESIZE_LOG",
    "SQ_PLAY_PROBE",
    "SQ_LATENCY_LOG",
    "SQ_FAULT_INJECT",
    "SQ_SHARED_UI_SHOT",
];

/// What makes this start an automated run: the first mode flag among `args`, else the first run switch that is set.
pub fn trigger(args: &[String], env: impl Fn(&str) -> Option<OsString>) -> Option<String> {
    let flag = args.iter().find(|a| MODE_FLAGS.contains(&a.as_str())).cloned();
    flag.or_else(|| RUN_SWITCHES.iter().find(|k| env(k).is_some_and(|v| !v.is_empty())).map(|k| (*k).to_string()))
}

/// The flag of an automated `mode`; `None` for the window and the user's own tools. Every mode is named here, so a new
/// one cannot be added without deciding this.
pub fn mode_trigger(mode: &Mode) -> Option<&'static str> {
    match mode {
        Mode::Window | Mode::Export { .. } | Mode::ListPresets | Mode::DesktopEntry { .. } => None,
        Mode::UiShot { .. } => Some("--ui-shot"),
        Mode::A11yDump { .. } => Some("--a11y-dump"),
        Mode::UsePass { .. } => Some("--use-pass"),
        Mode::PlayBench { .. } => Some("--play-bench"),
        Mode::EditBench { .. } => Some("--edit-bench"),
        Mode::WorkflowBench { .. } => Some("--workflow-bench"),
        Mode::PlayStart { .. } => Some("--play-start"),
        Mode::Soak { .. } => Some("--soak"),
        Mode::EngineBench { .. } => Some("--engine-bench"),
        Mode::PresentCheck { .. } => Some("--present-check"),
        Mode::StartErrorShot { .. } => Some("--start-error-shot"),
        Mode::PerfProject { .. } => Some("--perf-project"),
        Mode::BenchProject { .. } => Some("--bench-project"),
        Mode::MaskEval { .. } => Some("--mask-eval"),
    }
}

/// `path` with links resolved as far as it exists (the missing rest is appended), so a link to a folder is that folder.
fn resolved(path: &Path) -> PathBuf {
    let mut rest: Vec<OsString> = Vec::new();
    let mut at = path.to_path_buf();
    loop {
        if let Ok(real) = at.canonicalize() {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (at.file_name().map(OsString::from), at.parent().map(Path::to_path_buf)) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Why this run may not start: `trigger` is what makes it an automated run ([`trigger`], [`mode_trigger`]), `own` the
/// value of `SQ_SUPPORT_DIR`, `real` the support folder of this machine. `None` for a run that is not automated, or
/// automated on a folder outside the real one.
pub fn refusal(trigger: Option<String>, own: Option<OsString>, real: Option<PathBuf>) -> Option<String> {
    let trigger = trigger.filter(|t| !t.is_empty())?;
    let real_name = real.as_deref().map_or_else(|| "unknown".to_string(), |r| r.display().to_string());
    let Some(own) = own.filter(|d| !d.is_empty()) else {
        return Some(format!(
            "{trigger} needs SQ_SUPPORT_DIR: an automated run works on its own new support folder, never on the real one ({real_name}). Nothing was read or written."
        ));
    };
    let real = real?;
    resolved(Path::new(&own)).starts_with(resolved(&real)).then(|| {
        format!(
            "{trigger} refuses SQ_SUPPORT_DIR={}: it is the real support folder or lies inside it ({real_name}). Nothing was read or written.",
            Path::new(&own).display()
        )
    })
}

fn check_trigger(trigger: Option<String>) -> Result<(), String> {
    let real = crate::paths::support_dir_from(sq_os::Platform::current(), |k| std::env::var_os(k));
    refusal(trigger, std::env::var_os("SQ_SUPPORT_DIR"), real).map_or(Ok(()), Err)
}

/// [`refusal`] for this process from its raw arguments and environment: the first step of a start, before the
/// arguments are parsed and before anything reads or writes the support folder.
pub fn check(args: &[String]) -> Result<(), String> {
    check_trigger(trigger(args, |k| std::env::var_os(k)))
}

/// The same for the parsed `mode` (a mode [`MODE_FLAGS`] does not list yet is still refused).
pub fn check_mode(mode: &Mode) -> Result<(), String> {
    check_trigger(mode_trigger(mode).map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> Option<OsString> {
        Some(OsString::from(s))
    }

    fn t(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    #[test]
    fn a_normal_start_is_never_refused() {
        let real = Some(PathBuf::from("/u/Library/Application Support/Sequence Studio"));
        assert_eq!(refusal(None, None, real.clone()), None);
        assert_eq!(refusal(t(""), None, real.clone()), None);
        assert_eq!(refusal(None, os("/u/Library/Application Support/Sequence Studio"), real), None, "a portable run");
    }

    #[test]
    fn an_automated_run_needs_its_own_folder_outside_the_real_one() {
        let real = Some(PathBuf::from("/u/data/Sequence Studio"));
        assert!(
            refusal(t("SQ_DRIVE"), None, real.clone()).is_some_and(|w| w.starts_with("SQ_DRIVE needs SQ_SUPPORT_DIR"))
        );
        assert!(refusal(t("--soak"), os(""), real.clone()).is_some());
        assert!(refusal(t("--soak"), os("/u/data/Sequence Studio"), real.clone()).is_some());
        assert!(refusal(t("--soak"), os("/u/data/Sequence Studio/bench/run1"), real.clone()).is_some());
        assert_eq!(refusal(t("--soak"), os("/u/out/run1/support-a1"), real.clone()), None);
        assert_eq!(refusal(t("--soak"), os("/u/data/Sequence Studio 2"), real), None, "a sibling is not inside");
        assert!(refusal(t("--soak"), None, None).is_some(), "no known real folder: still its own folder");
    }

    #[test]
    fn mode_flags_and_run_switches_make_a_run_automated() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let none = |_: &str| None;
        assert_eq!(trigger(&args(&["p.sqproj"]), none), None);
        assert_eq!(trigger(&args(&["--list-presets"]), none), None);
        assert_eq!(trigger(&args(&["p.sqproj", "--export", "o.mp4"]), none), None, "the user's own export");
        let driven = |k: &str| (k == "SQ_DRIVE").then(|| OsString::from("d.txt"));
        assert_eq!(trigger(&args(&["p.sqproj", "--export", "o.mp4"]), driven), Some("SQ_DRIVE".to_string()));
        assert_eq!(trigger(&args(&["--desktop-entry", "status"]), none), None);
        for flag in MODE_FLAGS {
            assert_eq!(trigger(&args(&["p.sqproj", flag, "o"]), none), Some(flag.to_string()));
        }
        for switch in RUN_SWITCHES {
            let env = |k: &str| (k == switch).then(|| OsString::from("x"));
            assert_eq!(trigger(&args(&["p.sqproj"]), env), Some(switch.to_string()));
            let empty = |k: &str| (k == switch).then(OsString::new);
            assert_eq!(trigger(&args(&[]), empty), None, "an empty switch is unset");
        }
    }

    /// A flag that is renamed in the parser must be renamed here too.
    #[test]
    fn every_mode_flag_is_a_flag_of_the_parser() {
        let parser = include_str!("cli.rs");
        for flag in MODE_FLAGS {
            assert!(parser.contains(&format!("\"{flag}\"")), "{flag} is not a flag of cli.rs");
        }
    }
}
