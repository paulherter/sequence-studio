// SPDX-License-Identifier: GPL-3.0-or-later
//! The stacks of every thread of this process as text, for a test that is about to fail on a timeout: a hang then comes
//! with its own evidence (which thread waits on which lock, channel or system call).

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// The longest a dump may take. The guard runs when something already hangs: it must never hang itself.
const DUMP_SECONDS: u64 = 20;

/// The stacks of all threads of this process, read by the system's debugger (`gdb` on Linux, `sample` on the Mac).
/// A note instead when the tool is missing, takes longer than `DUMP_SECONDS` (it is killed) or the system has none.
/// Slow (seconds): only for the failure path of a test.
pub fn all_thread_stacks() -> String {
    // One dump at a time: a second debugger cannot attach to a process that one already traces, so two tests that time
    // out together would get one dump and one empty answer.
    static ONE_DUMP: Mutex<()> = Mutex::new(());
    let _one = ONE_DUMP.lock().unwrap_or_else(PoisonError::into_inner);
    let pid = std::process::id().to_string();
    match dump_command(&pid) {
        // A little over the tool's own limit (Linux: `timeout` kills gdb), so the outer limit only fires when that failed.
        Some(cmd) => run_dump(cmd, Duration::from_secs(DUMP_SECONDS + 5)),
        None => "no thread stacks: not supported on this system".into(),
    }
}

/// Runs the dump tool and returns what it printed; after `limit` the tool is killed and a note comes back instead.
fn run_dump(mut cmd: Command, limit: Duration) -> String {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = match cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
        Ok(child) => child,
        Err(e) => return format!("no thread stacks: {program} did not start: {e}"),
    };
    let (tx, rx) = mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        // The reader is never joined: a grandchild that keeps the pipe open cannot hold this thread.
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = out.read_to_end(&mut bytes);
            let _ = tx.send(bytes);
        });
    }
    let printed = rx.recv_timeout(limit);
    // Done or not, the tool goes: killing a child that already left is an error we ignore, and `wait` reaps it.
    let _ = child.kill();
    let _ = child.wait();
    match printed {
        Ok(bytes) if !bytes.is_empty() => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(_) | Err(RecvTimeoutError::Disconnected) => format!("no thread stacks: {program} printed nothing"),
        Err(RecvTimeoutError::Timeout) => {
            format!("no thread stacks: {program} did not finish in {} s and was killed", limit.as_secs_f32())
        }
    }
}

#[cfg(target_os = "linux")]
fn dump_command(pid: &str) -> Option<Command> {
    // Yama (ptrace_scope 1) only lets an ancestor attach; the debugger is our child, so allow it for this process.
    unsafe { libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0) };
    // gdb stops every thread of this process while it reads, the one that waits for it too: a gdb that hangs is killed
    // from outside (`timeout`, coreutils), which also lets this process run again.
    let mut cmd = Command::new("timeout");
    cmd.args(["--signal=KILL", &DUMP_SECONDS.to_string(), "gdb"]);
    cmd.args(["-q", "-nx", "-batch", "-iex", "set debuginfod enabled off", "-iex", "set pagination off"]);
    cmd.args(["-p", pid, "-ex", "thread apply all bt 48"]);
    Some(cmd)
}

#[cfg(target_os = "macos")]
fn dump_command(pid: &str) -> Option<Command> {
    let mut cmd = Command::new("/usr/bin/sample");
    cmd.args([pid, "1", "-mayDie"]);
    Some(cmd)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn dump_command(_pid: &str) -> Option<Command> {
    None
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    /// A dump tool that hangs is killed after the limit and the caller gets a note: the guard itself never hangs.
    #[test]
    fn a_dumper_that_hangs_is_killed_and_the_call_returns() {
        let mut hung = std::process::Command::new("sleep");
        hung.arg("600");
        let start = std::time::Instant::now();
        let text = super::run_dump(hung, std::time::Duration::from_millis(300));
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "returned after {:?}", start.elapsed());
        assert!(text.starts_with("no thread stacks") && text.contains("was killed"), "{text}");
    }

    /// A dump tool that is not installed gives a note, not a panic.
    #[test]
    fn a_missing_dumper_gives_a_note() {
        let text =
            super::run_dump(std::process::Command::new("sq-no-such-dump-tool"), std::time::Duration::from_secs(1));
        assert!(text.starts_with("no thread stacks") && text.contains("did not start"), "{text}");
    }

    /// Two threads that ask at the same moment both get a dump (or both the same note when no debugger is installed).
    #[test]
    fn two_dumps_at_once_both_answer() {
        let ask = || std::thread::spawn(super::all_thread_stacks);
        let (a, b) = (ask(), ask());
        let (a, b) = (a.join().unwrap_or_default(), b.join().unwrap_or_default());
        let missing = |t: &str| t.starts_with("no thread stacks");
        assert_eq!(missing(&a), missing(&b), "one dump answered, the other did not:\n{a}\n---\n{b}");
        assert!(!a.is_empty() && !b.is_empty());
    }

    /// The dump names a thread that is parked on a lock, when the debugger is installed.
    #[test]
    fn the_dump_shows_a_blocked_thread() {
        let lock = std::sync::Arc::new(std::sync::Mutex::new(()));
        let held = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let other = std::sync::Arc::clone(&lock);
        let waiter = std::thread::Builder::new().name("b34-waiter".into()).spawn(move || drop(other.lock()));
        std::thread::sleep(std::time::Duration::from_millis(100));
        let text = super::all_thread_stacks();
        drop(held);
        let _ = waiter.map(std::thread::JoinHandle::join);
        if text.starts_with("no thread stacks") {
            crate::errln!("not checked: {text}");
            return;
        }
        assert!(text.contains("lock") || text.contains("futex") || text.contains("psynch"), "{text}");
    }
}
