//! Every export is written into a hidden folder beside its target and moved to its final name once it is complete, so a
//! cancel, an error or a crash never costs the file that was there before.
//!
//! The folder is `.sq-export-<pid>-<n>`; it holds the output under its final file name (an image sequence names its
//! pictures after its folder) and a lock file. The lock is held while the export runs and the system releases it when the
//! process dies, however it dies: a folder whose lock is free is a leftover and may go. Leftovers are cleared before the
//! next export into the same folder and, for the folders noted in the journal (`keep_journal_in`), at the next start.

use super::error::ExportError;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

const PREFIX: &str = ".sq-export-";
const LOCK: &str = "lock";

static COUNTER: AtomicU64 = AtomicU64::new(0);
static JOURNAL: OnceLock<PathBuf> = OnceLock::new();

/// Notes every running export in `folder` (one small file each), so `sweep_journal` finds what a crash left behind.
pub fn keep_journal_in(folder: PathBuf) {
    let _ = JOURNAL.set(folder);
}

/// Removes the leftovers of exports a crashed run was writing. Touches the disk: call it off the UI thread.
pub fn sweep_journal() {
    if let Some(folder) = JOURNAL.get() {
        sweep_notes(folder);
    }
}

fn sweep_notes(journal: &Path) {
    for note in fs::read_dir(journal).into_iter().flatten().flatten().map(|e| e.path()) {
        let Ok(text) = fs::read_to_string(&note) else { continue };
        let staging = PathBuf::from(text);
        // A drive that is not connected now: its leftover can go another time.
        let reachable = staging.parent().is_some_and(Path::is_dir);
        if reachable && (!staging.exists() || remove_leftover(&staging)) {
            let _ = fs::remove_file(&note);
        }
    }
}

/// Removes `staging` when it is one of our folders and no running export holds it. True when it is gone.
fn remove_leftover(staging: &Path) -> bool {
    let ours = staging.file_name().is_some_and(|n| n.to_string_lossy().starts_with(PREFIX));
    if !ours || !staging.is_dir() {
        return false;
    }
    let Ok(lock) = File::options().write(true).open(staging.join(LOCK)) else { return false };
    match lock.try_lock() {
        Ok(()) => {
            drop(lock);
            fs::remove_dir_all(staging).is_ok()
        }
        // Held by a running export, or a volume without locks: leave it.
        Err(TryLockError::WouldBlock | TryLockError::Error(_)) => false,
    }
}

/// An output that is not at its target yet. Dropping it without `commit` removes everything it wrote.
pub struct StagedOutput {
    target: PathBuf,
    folder: PathBuf,
    file: PathBuf,
    lock: Option<File>,
    note: Option<PathBuf>,
}

impl StagedOutput {
    /// A staging folder beside `target`, on the same volume, so the move at the end is one step.
    pub fn new(target: &Path) -> Result<StagedOutput, ExportError> {
        let io = |e: std::io::Error| ExportError::from_io(&e);
        let name = target.file_name().ok_or_else(|| ExportError::Other("The export has no file name.".to_string()))?;
        let dir = target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        fs::create_dir_all(dir).map_err(io)?;
        for old in fs::read_dir(dir).into_iter().flatten().flatten() {
            if old.file_name().to_string_lossy().starts_with(PREFIX) {
                remove_leftover(&old.path());
            }
        }
        let folder = loop {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let folder = dir.join(format!("{PREFIX}{}-{n}", std::process::id()));
            match fs::create_dir(&folder) {
                Ok(()) => break folder,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        };
        let mut out = StagedOutput {
            target: target.to_path_buf(),
            file: folder.join("out").join(name),
            folder,
            lock: None,
            note: None,
        };
        // From here on a failure drops `out`, which removes the folder again.
        fs::create_dir(out.folder.join("out")).map_err(io)?;
        let lock = File::create_new(out.folder.join(LOCK)).map_err(io)?;
        let _ = lock.try_lock(); // a volume without locks: the export still runs, only a crash leaves its folder
        out.lock = Some(lock);
        out.note = JOURNAL.get().and_then(|j| write_note(j, &out.folder));
        Ok(out)
    }

    /// Where the encoder writes.
    pub fn path(&self) -> &Path {
        &self.file
    }

    /// Checks that the output is there, brings it onto the disk and moves it to the target, replacing the old file in one
    /// step. Returns where it ended up: when the old file cannot be replaced (open in a player on Windows), the finished
    /// export is kept beside it as "name 2".
    pub fn commit(self) -> Result<PathBuf, ExportError> {
        let io = |e: std::io::Error| ExportError::from_io(&e);
        let missing = || ExportError::WriterFailed("the exported file is empty".to_string());
        let meta = fs::metadata(&self.file).map_err(|_| missing())?;
        if meta.is_dir() {
            if self.target.is_dir() {
                return self.merge_into_target();
            }
        } else {
            if meta.len() == 0 {
                return Err(missing());
            }
            // Write access: Windows flushes only through a handle that may write.
            File::options().write(true).open(&self.file).and_then(|f| f.sync_all()).map_err(io)?;
        }
        if fs::rename(&self.file, &self.target).is_ok() {
            return Ok(self.target.clone());
        }
        let free = free_name(&self.target);
        fs::rename(&self.file, &free).map_err(io)?;
        Ok(free)
    }

    /// An image sequence into a folder that exists: its pictures replace the ones of the same name, other files stay.
    fn merge_into_target(&self) -> Result<PathBuf, ExportError> {
        let io = |e: std::io::Error| ExportError::from_io(&e);
        for entry in fs::read_dir(&self.file).map_err(io)? {
            let entry = entry.map_err(io)?;
            fs::rename(entry.path(), self.target.join(entry.file_name())).map_err(io)?;
        }
        Ok(self.target.clone())
    }
}

impl Drop for StagedOutput {
    fn drop(&mut self) {
        drop(self.lock.take()); // Windows removes no open file
        let removed = fs::remove_dir_all(&self.folder).is_ok();
        if let Some(note) = self.note.take().filter(|_| removed) {
            let _ = fs::remove_file(note);
        }
    }
}

fn write_note(journal: &Path, staging: &Path) -> Option<PathBuf> {
    fs::create_dir_all(journal).ok()?;
    let staging = std::path::absolute(staging).ok()?;
    let name = staging.file_name()?.to_string_lossy().trim_start_matches('.').to_string();
    // Two folders can hold the same pid and count (after a restart): the path's hash keeps their notes apart.
    let hash = staging
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let note = journal.join(format!("{name}-{hash:016x}"));
    fs::write(&note, staging.to_str()?).ok()?;
    Some(note)
}

fn free_name(target: &Path) -> PathBuf {
    let stem = target.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = target.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut n = 2;
    loop {
        let candidate = target.with_file_name(format!("{stem} {n}{ext}"));
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tests::queue_tests::TempDir;

    /// What a killed process leaves: the folder with its lock file, which nobody holds any more.
    fn leftover(dir: &Path, name: &str) -> PathBuf {
        let folder = dir.join(name);
        fs::create_dir_all(folder.join("out")).unwrap();
        fs::write(folder.join(LOCK), "").unwrap();
        fs::write(folder.join("out").join("Clip.mp4"), [1u8; 64]).unwrap();
        folder
    }

    #[test]
    fn a_crashed_exports_folder_goes_with_the_next_export_and_a_running_one_stays() {
        let dir = TempDir::new();
        let dead = leftover(&dir.0, ".sq-export-1-0");
        let running = StagedOutput::new(&dir.0.join("A.mp4")).unwrap();
        assert!(!dead.exists(), "a leftover is cleared");
        let other = StagedOutput::new(&dir.0.join("B.mp4")).unwrap();
        assert!(running.folder.exists(), "a running export keeps its folder");
        drop((running, other));
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn the_journal_clears_leftovers_at_the_next_start_and_nothing_else() {
        let (dir, journal) = (TempDir::new(), TempDir::new());
        let dead = leftover(&dir.0, ".sq-export-1-0");
        let foreign = leftover(&dir.0, "Holiday");
        let running = StagedOutput::new(&dir.0.join("deep").join("A.mp4")).unwrap();
        write_note(&journal.0, &dead).unwrap();
        write_note(&journal.0, &foreign).unwrap();
        write_note(&journal.0, &running.folder).unwrap();
        write_note(&journal.0, Path::new("/not/connected/.sq-export-1-0")).unwrap();
        sweep_notes(&journal.0);
        assert!(!dead.exists());
        assert!(foreign.join("out").join("Clip.mp4").exists(), "a folder that is not ours is never touched");
        assert!(running.folder.exists());
        assert_eq!(fs::read_dir(&journal.0).unwrap().count(), 3);
    }

    #[test]
    fn a_target_that_cannot_be_replaced_keeps_both() {
        let dir = TempDir::new();
        let target = dir.0.join("Clip.mp4");
        fs::create_dir(&target).unwrap(); // a file cannot take a folder's place, as with a file held open on Windows
        let staged = StagedOutput::new(&target).unwrap();
        fs::write(staged.path(), "new").unwrap();
        assert_eq!(staged.commit().unwrap(), dir.0.join("Clip 2.mp4"));
        assert!(target.is_dir());
    }
}
