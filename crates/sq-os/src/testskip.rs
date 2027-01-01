//! Tests that need something the machine may not have (a media file, an ffmpeg tool, a GPU, a model) never end in a
//! silent `return`: that reports "ok" for a check that did not run (B21). They go through `sq_os::skip_test!` or
//! `sq_os::testskip::require_media`: without `SQ_REQUIRE_MEDIA=1` the test prints `SKIPPED: <reason>` and returns; with
//! `SQ_REQUIRE_MEDIA=1` (set by the gate and by every run that must prove the check) a missing input FAILS the test.
//! `scripts/check-no-silent-skip.sh` flags every other early `return` in a `#[test]` fn.

use std::fmt::Arguments;
use std::path::Path;

/// True when the run demands that nothing is skipped (`SQ_REQUIRE_MEDIA=1`).
pub fn required() -> bool {
    std::env::var("SQ_REQUIRE_MEDIA").is_ok_and(|v| v == "1")
}

/// A test cannot run here: panics under `SQ_REQUIRE_MEDIA=1`, else says so loudly on stderr. Use `skip_test!`.
pub fn skip_or_fail(reason: Arguments<'_>) {
    if required() {
        panic!("required input missing (SQ_REQUIRE_MEDIA=1): {reason}");
    }
    crate::stdio::write_err(format_args!("SKIPPED (not checked, not ok): {reason}"), true);
}

/// True when `path` exists; otherwise the skip/fail rule above (returns false when it only skips).
pub fn require_media(path: &Path) -> bool {
    if path.exists() {
        return true;
    }
    skip_or_fail(format_args!("{} is missing; make it with scripts/perf-media.sh", path.display()));
    false
}

/// `sq_os::require_media!(path)` at the top of a test: returns when the file is missing (or fails under `SQ_REQUIRE_MEDIA=1`).
#[macro_export]
macro_rules! require_media {
    ($path:expr) => {
        if !$crate::testskip::require_media(::std::path::Path::new(&$path)) {
            return;
        }
    };
}

/// Ends the test fn: skip (printed) or, under `SQ_REQUIRE_MEDIA=1`, fail. `sq_os::skip_test!("no GPU adapter")`.
#[macro_export]
macro_rules! skip_test {
    ($($arg:tt)*) => {{
        $crate::testskip::skip_or_fail(format_args!($($arg)*));
        return;
    }};
}

/// The same for a test fn that returns `Result<(), _>`: `sq_os::skip_test_ok!("no GPU adapter")`.
#[macro_export]
macro_rules! skip_test_ok {
    ($($arg:tt)*) => {{
        $crate::testskip::skip_or_fail(format_args!($($arg)*));
        return Ok(());
    }};
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::path::Path;

    #[test]
    fn an_existing_path_is_present_and_a_missing_one_is_not() {
        assert!(super::require_media(Path::new(env!("CARGO_MANIFEST_DIR"))));
        if !super::required() {
            assert!(!super::require_media(Path::new("/no/such/media.mp4")));
        }
    }

    #[test]
    fn a_missing_input_fails_when_the_run_requires_it() {
        // The child re-runs this binary with the variable set; the skip must panic there.
        if std::env::var("SQ_B21_CHILD").is_ok() {
            super::skip_or_fail(format_args!("probe"));
            return; // skip-ok: child half of this test
        }
        let me = std::env::current_exe().expect("test exe");
        let out = std::process::Command::new(me)
            .args(["--exact", "testskip::tests::a_missing_input_fails_when_the_run_requires_it", "--nocapture"])
            .env("SQ_B21_CHILD", "1")
            .env("SQ_REQUIRE_MEDIA", "1")
            .output()
            .expect("child runs");
        assert!(!out.status.success(), "a required missing input must fail the test");
        assert!(String::from_utf8_lossy(&out.stderr).contains("required input missing"));
        let out = std::process::Command::new(std::env::current_exe().expect("test exe"))
            .args(["--exact", "testskip::tests::a_missing_input_fails_when_the_run_requires_it"])
            .env("SQ_B21_CHILD", "1")
            .env_remove("SQ_REQUIRE_MEDIA")
            .output()
            .expect("child runs");
        assert!(out.status.success(), "without the variable the skip only prints");
    }
}
