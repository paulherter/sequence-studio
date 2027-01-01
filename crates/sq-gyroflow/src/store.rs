// SPDX-License-Identifier: GPL-3.0-or-later
//! Finished analyses on disk, so opening a project again reads no clip's telemetry. One file per (clip file, options):
//! everything `GyroFile` holds, as gzip (its CRC finds a damaged file) over CBOR (floats bit for bit). The name is a hash of
//! the clip's identity (path, size, time of change, its `.gcsv` log), the gyroflow revision and the format; the whole key is
//! inside too and compared. What does not fit or cannot be read is ignored and made again. Nothing here is ever the only copy.

use crate::GyroFile;
use parking_lot::{Condvar, Mutex};
use sq_core_masks::stabilize_effect::GyroflowOptions;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Raise when what is stored changes, or what `recompute` does with the same options.
const FORMAT: u32 = 1;
/// The pinned gyroflow-core (Cargo.toml): another revision may smooth differently.
const GYROFLOW: &str = "5fa0309a";
const EXTENSION: &str = "sqgyro";
/// The folder's size limit; the entries used longest ago go first.
const FOLDER_LIMIT: u64 = 512 << 20;
/// Entries of one clip file (its settings): others are smoothed from the file data of any of them.
const PER_CLIP: usize = 4;
/// Analyses of one clip that follow each other faster than this are one slider drag (one analysis, one file of megabytes per
/// value): the first is written at once, of the others only the last.
const SAVE_DELAY: Duration = Duration::from_secs(2);
/// More than any entry unpacks to; a broken file must not fill the memory.
const LARGEST: u64 = 2 << 30;

/// The clip file a `GyroFile` was read from: another file under the same name is another identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity(String);

impl Identity {
    /// `None` when the file cannot be looked at (then nothing is stored).
    pub(crate) fn of(path: &Path, log: Option<&str>) -> Option<Identity> {
        let part = |p: &Path| -> Option<String> {
            let m = std::fs::metadata(p).ok()?;
            let t = m.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?;
            Some(format!("{}|{}|{}", p.to_str()?, m.len(), t.as_nanos()))
        };
        let log = match log {
            Some(l) => part(Path::new(l))?,
            None => String::new(),
        };
        Some(Identity(format!("{FORMAT}|{GYROFLOW}|{}|{log}", part(path)?)))
    }

    fn hash(&self) -> String {
        format!("{:016x}", fnv(self.0.as_bytes()))
    }
}

/// FNV-1a: the same in every build (the standard hasher does not promise that).
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

fn options_text(o: &GyroflowOptions) -> String {
    crate::AnalysisKey::new("", o).options_bits().map(|b| format!("{b:x}")).join(",")
}

fn entry_name(id: &Identity, o: &GyroflowOptions) -> String {
    format!("{}-{:016x}.{EXTENSION}", id.hash(), fnv(options_text(o).as_bytes()))
}

struct Job {
    path: String,
    options: GyroflowOptions,
    file: Arc<GyroFile>,
}

#[derive(Default)]
struct Saver {
    /// Per clip file: when it may be written, and what.
    pending: HashMap<String, (Instant, Job)>,
    /// When a clip's analysis was last handed over.
    last: HashMap<String, Instant>,
    /// Analyses handed over and not on disk yet, without `pending`.
    writing: usize,
    running: bool,
    /// The app ends: nothing waits for its time any more.
    ending: bool,
    /// Its time is up: what is being written stops and is removed, nothing new starts.
    closed: bool,
    /// The folder whose left-over parts were removed.
    cleaned: Option<PathBuf>,
}

#[derive(Default)]
struct Shared {
    saver: Mutex<Saver>,
    changed: Condvar,
}

/// One analysis being written; dropped on every way out.
struct Writing(Arc<Shared>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.saver.lock().writing -= 1;
        self.0.changed.notify_all();
    }
}

/// Stops with an error once the store is closed.
struct UntilClosed<'a, W>(W, &'a Shared);

impl<W: Write> Write for UntilClosed<'_, W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.1.saver.lock().closed {
            return Err(std::io::Error::other("the app ended"));
        }
        self.0.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

type Folder = dyn Fn() -> Option<PathBuf> + Send + Sync;

/// The analyses' folder.
#[derive(Clone)]
pub(crate) struct Store {
    folder: Arc<Folder>,
    shared: Arc<Shared>,
    delay: Duration,
    limit: u64,
}

impl Store {
    /// `folder` is asked for at every use: the cache folder of the settings can change.
    pub(crate) fn new(folder: impl Fn() -> Option<PathBuf> + Send + Sync + 'static) -> Store {
        Store { folder: Arc::new(folder), shared: Arc::default(), delay: SAVE_DELAY, limit: FOLDER_LIMIT }
    }

    /// The stored analysis of the clip as it is now: with these options (`true`), or else with other ones of the same file
    /// (`false`: the file data is right, the smoothing is not).
    pub(crate) fn load(&self, path: &Path, options: &GyroflowOptions) -> Option<(GyroFile, bool)> {
        let id = Identity::of(path, crate::file::sidecar(path).as_deref())?;
        let folder = (self.folder)()?;
        self.clean(&folder);
        let exact = folder.join(entry_name(&id, options));
        if let Some(f) = read_entry(&exact, &id, Some(options)) {
            return Some((f, true));
        }
        let prefix = format!("{}-", id.hash());
        let others = entries(&folder).into_iter().filter(|e| e.name.starts_with(&prefix));
        others.filter(|e| e.path != exact).find_map(|e| read_entry(&e.path, &id, None)).map(|f| (f, false))
    }

    /// Takes a finished analysis over (cheap, and before anybody hears that it is finished, so an end of the app right then
    /// waits for it). The returned job writes it on the calling worker: no backlog, a crash only loses what is being
    /// written. `None`: nothing to do now; another write of the same clip (a dragged slider gives one analysis per value)
    /// waits `delay`, and only the last one is written, by a background thread.
    pub(crate) fn save_soon(
        &self,
        path: &str,
        options: &GyroflowOptions,
        file: &Arc<GyroFile>,
    ) -> Option<Box<dyn FnOnce() + Send>> {
        file.identity()?;
        let job = Job { path: path.to_string(), options: *options, file: Arc::clone(file) };
        let now = Instant::now();
        let mut s = self.shared.saver.lock();
        if s.closed {
            return None;
        }
        let before = s.last.insert(job.path.clone(), now);
        if before.is_none_or(|t| now.duration_since(t) >= self.delay) && !s.pending.contains_key(path) {
            s.writing += 1;
            let (store, writing) = (self.clone(), Writing(Arc::clone(&self.shared)));
            return Some(Box::new(move || {
                store.write(&job);
                drop(writing);
            }));
        }
        s.pending.insert(job.path.clone(), (now + self.delay, job));
        if !s.running {
            let store = self.clone();
            s.running = std::thread::Builder::new().name("sq-gyro-store".into()).spawn(move || store.run()).is_ok();
        }
        None
    }

    /// The background thread for what waits its time.
    fn run(&self) {
        sq_os::thread::set_current_thread_role(sq_os::thread::Role::Background);
        let mut s = self.shared.saver.lock();
        while let Some((path, due)) = s.pending.iter().map(|(p, (t, _))| (p.clone(), *t)).min_by_key(|(_, t)| *t) {
            if due > Instant::now() && !s.ending {
                let _ = self.shared.changed.wait_until(&mut s, due);
                continue;
            }
            let Some((_, job)) = s.pending.remove(&path) else { continue };
            s.writing += 1;
            drop(s);
            let writing = Writing(Arc::clone(&self.shared));
            self.write(&job);
            drop(writing);
            s = self.shared.saver.lock();
        }
        s.running = false;
    }

    /// An entry that cannot be written is only a slower next start.
    fn write(&self, job: &Job) {
        let save = || self.save(&job.options, &job.file);
        if let Ok(Err(e)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(save)) {
            sq_os::errln!("Stabilizer: the analysis was not stored: {e}");
        }
    }

    /// The app ends: waits until everything finished is on disk, at most `limit`. What is not done then stops and leaves no
    /// part behind. Writes nothing on the calling thread.
    pub(crate) fn finish(&self, limit: Duration) {
        let (end, last) = (Instant::now() + limit.mul_f32(0.9), Instant::now() + limit);
        let mut s = self.shared.saver.lock();
        s.ending = true;
        self.shared.changed.notify_all();
        while (s.writing > 0 || !s.pending.is_empty()) && Instant::now() < end {
            let _ = self.shared.changed.wait_until(&mut s, end);
        }
        s.closed = true;
        s.pending.clear();
        // The writers notice at their next block and remove their part.
        while s.writing > 0 && Instant::now() < last {
            let _ = self.shared.changed.wait_until(&mut s, last);
        }
    }

    /// Removes what a crash left half written, once per folder and before this start writes there.
    fn clean(&self, folder: &Path) {
        let mut s = self.shared.saver.lock();
        if s.cleaned.as_deref() == Some(folder) {
            return;
        }
        s.cleaned = Some(folder.to_path_buf());
        for e in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if e.file_name().to_str().is_some_and(is_part) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    fn save(&self, options: &GyroflowOptions, file: &GyroFile) -> std::io::Result<()> {
        let (Some(id), Some(folder)) = (file.identity(), (self.folder)()) else { return Ok(()) };
        let target = folder.join(entry_name(id, options));
        if target.is_file() {
            return Ok(()); // it was read from there, and marked as used then
        }
        std::fs::create_dir_all(&folder)?;
        self.clean(&folder);
        // Written beside and renamed: a crash leaves no half entry under the real name.
        static PART: AtomicU64 = AtomicU64::new(0);
        let n = PART.fetch_add(1, Ordering::Relaxed);
        let part = target.with_extension(format!("{}-{n}.tmp", std::process::id()));
        let written =
            write_entry(&part, id, options, file, &self.shared).and_then(|()| std::fs::rename(&part, &target));
        if written.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        prune(&folder, self.limit);
        written
    }
}

struct EntryFile {
    path: PathBuf,
    name: String,
    size: u64,
    used: SystemTime,
}

/// The folder's entries, used last first.
fn entries(folder: &Path) -> Vec<EntryFile> {
    let list = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut all: Vec<EntryFile> = list
        .filter(|e| e.path().extension().is_some_and(|x| x == EXTENSION))
        .filter_map(|e| {
            let m = e.metadata().ok().filter(std::fs::Metadata::is_file)?;
            let name = e.file_name().to_str()?.to_string();
            Some(EntryFile { path: e.path(), name, size: m.len(), used: m.modified().ok()? })
        })
        .collect();
    all.sort_by_key(|e| std::cmp::Reverse(e.used));
    all
}

/// Removes entries beyond `PER_CLIP` of one clip and beyond `limit` bytes, those used longest ago. Only our own files.
fn prune(folder: &Path, limit: u64) {
    let (mut total, mut per_clip) = (0u64, HashMap::<String, usize>::new());
    for e in entries(folder) {
        total += e.size;
        let n = per_clip.entry(e.name.split('-').next().unwrap_or_default().to_string()).or_default();
        *n += 1;
        if *n > PER_CLIP || total > limit {
            let _ = std::fs::remove_file(&e.path);
            total -= e.size;
        }
    }
}

/// `<clip hash>-<options hash>.<process>-<number>.tmp`.
fn is_part(name: &str) -> bool {
    let hash = |s: &str| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let key = name.strip_suffix(".tmp").and_then(|n| n.split('.').next()).and_then(|k| k.split_once('-'));
    key.is_some_and(|(clip, options)| hash(clip) && hash(options))
}

fn write_entry(
    at: &Path,
    id: &Identity,
    options: &GyroflowOptions,
    file: &GyroFile,
    shared: &Shared,
) -> std::io::Result<()> {
    let out = std::io::BufWriter::new(UntilClosed(std::fs::File::create(at)?, shared));
    let mut gz = flate2::write::GzEncoder::new(out, flate2::Compression::fast());
    let key = (id.0.as_str(), options_text(options));
    ciborium::into_writer(&key, &mut gz).map_err(std::io::Error::other)?;
    file.write_state(&mut gz)?;
    gz.finish()?.flush()
}

/// `options`: the entry must have been made with these. A damaged or foreign entry is removed.
fn read_entry(at: &Path, id: &Identity, options: Option<&GyroflowOptions>) -> Option<GyroFile> {
    let f = std::fs::File::open(at).ok()?;
    let read = || -> Option<GyroFile> {
        // Unpacked as a whole first: the CRC at the end is checked before anything is believed.
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(std::io::BufReader::new(f)).take(LARGEST).read_to_end(&mut bytes).ok()?;
        let mut rest = bytes.as_slice();
        let (key, made_with): (String, String) = ciborium::from_reader(&mut rest).ok()?;
        if key != id.0 || options.is_some_and(|o| options_text(o) != made_with) {
            return None;
        }
        GyroFile::from_state(rest, id.clone())
    };
    let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).ok().flatten();
    if found.is_none() {
        let _ = std::fs::remove_file(at);
    } else if let Ok(f) = std::fs::File::options().append(true).open(at) {
        let _ = f.set_modified(SystemTime::now()); // used last
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GyroBackend, GyroflowBackend};

    fn opts(smoothness: f64) -> GyroflowOptions {
        GyroflowOptions { smoothness, ..GyroflowOptions::default() }
    }

    /// A shaky 2 s clip with its log, in its own folder.
    fn clip(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("sq-gyro-store-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("shaky.mp4");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=d=2:s=320x180:r=30000/1001", "-c:v", "mpeg4"])
            .arg(&clip)
            .stdin(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "this test needs ffmpeg to build its clip");
        let mut csv = String::from(
            "GYROFLOW IMU LOG\nversion,1.1\nid,sqtest\ntscale,0.001\ngscale,0.001\nascale,0.001\nt,gx,gy,gz,ax,ay,az\n",
        );
        for t in 0..2000 {
            let s = f64::from(t);
            let (gx, gz) = ((300.0 * (s * 0.013).sin()).round(), (500.0 * (s * 0.02).sin()).round());
            csv.push_str(&format!("{t},{gx},0,{gz},0,0,1000\n"));
        }
        std::fs::write(dir.join("shaky.gcsv"), csv).unwrap();
        (dir, clip)
    }

    /// A backend as after a start of the app: it knows only the folder.
    fn started(folder: &Path) -> GyroflowBackend {
        let f = folder.to_path_buf();
        let mut store = Store::new(move || Some(f.clone()));
        store.delay = Duration::ZERO;
        GyroflowBackend::with_store(store)
    }

    fn maps(f: &GyroFile) -> Vec<Vec<[u32; 4]>> {
        let at = [0, 333_667, 1_001_000, 1_900_000];
        at.iter().map(|t| f.warp_map(*t).unwrap().texels.iter().map(|x| x.map(f32::to_bits)).collect()).collect()
    }

    fn analyze(b: &GyroflowBackend, clip: &Path, o: &GyroflowOptions) -> GyroFile {
        b.analyze(clip, o, None, &|_| ()).unwrap()
    }

    #[test]
    fn a_restart_reads_no_clip_again_and_every_map_is_bit_equal() {
        let (dir, clip) = clip("restart");
        let folder = dir.join("store");
        let first = started(&folder);
        let a = analyze(&first, &clip, &opts(50.0));
        let b = a.fork().unwrap();
        b.set_options(opts(90.0));
        b.recompute().unwrap();
        assert_eq!(first.files_read(), 1);
        first.store().unwrap().save(&opts(50.0), &a).unwrap();
        let second = started(&folder);
        let restored = analyze(&second, &clip, &opts(50.0));
        assert_eq!(second.files_read(), 0, "the clip was read again");
        assert!(maps(&restored) == maps(&a), "the restored analysis warps differently");
        assert_eq!(restored.info(), a.info());
        // Other settings of the clip: smoothed from the stored file data, also a copy of the restored one.
        let other = analyze(&second, &clip, &opts(90.0));
        assert_eq!(second.files_read(), 0);
        assert!(maps(&other) == maps(&b) && maps(&b) != maps(&a));
        let copy = restored.fork().unwrap();
        copy.set_options(opts(90.0));
        copy.recompute().unwrap();
        assert!(maps(&copy) == maps(&b));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_entry_or_a_changed_clip_is_analysed_anew() {
        let (dir, clip) = clip("damaged");
        let folder = dir.join("store");
        let first = started(&folder);
        let a = analyze(&first, &clip, &opts(50.0));
        let save = || first.store().unwrap().save(&opts(50.0), &a).unwrap();
        save();
        let entry = entries(&folder).remove(0).path;
        let whole = std::fs::read(&entry).unwrap();
        let mut flipped = whole.clone();
        let middle = flipped.len() / 2;
        flipped[middle] ^= 0x10;
        for broken in [&flipped[..], &whole[..whole.len() / 2], &[]] {
            std::fs::write(&entry, broken).unwrap();
            let b = started(&folder);
            let again = analyze(&b, &clip, &opts(50.0));
            assert_eq!(b.files_read(), 1, "a damaged entry was believed");
            assert!(maps(&again) == maps(&a));
            assert!(!entry.exists(), "the damaged entry stays");
        }
        save();
        // The log changes: another identity, the old entry is not used.
        let log = clip.with_extension("gcsv");
        let text = std::fs::read_to_string(&log).unwrap() + "2000,0,0,0,0,0,1000\n";
        std::fs::write(&log, text).unwrap();
        let b = started(&folder);
        let _ = analyze(&b, &clip, &opts(50.0));
        assert_eq!(b.files_read(), 1, "the analysis of the old log was used");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_drag_writes_its_first_and_its_last_value_and_the_end_does_not_wait_for_the_delay() {
        let (dir, clip) = clip("drag");
        let folder = dir.join("store");
        let f = folder.clone();
        let store = Store::new(move || Some(f.clone()));
        let a = Arc::new(analyze(&GyroflowBackend::default(), &clip, &opts(50.0)));
        for n in 0..10 {
            if let Some(write) = store.save_soon("/a", &opts(50.0 + f64::from(n)), &a) {
                write();
            }
        }
        assert_eq!(entries(&folder).len(), 1, "the first at once");
        let t = Instant::now();
        store.finish(Duration::from_secs(2));
        assert!(t.elapsed() < Duration::from_millis(1500), "waited for the delay");
        let id = a.identity().unwrap();
        let mut names: Vec<_> = entries(&folder).into_iter().map(|e| e.name).collect();
        let mut wanted = vec![entry_name(id, &opts(50.0)), entry_name(id, &opts(59.0))];
        names.sort();
        wanted.sort();
        assert_eq!(names, wanted);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_end_that_runs_out_of_time_returns_and_leaves_no_part() {
        let (dir, clip) = clip("late");
        let folder = dir.join("store");
        let f = folder.clone();
        let store = Store::new(move || Some(f.clone()));
        let a = Arc::new(analyze(&GyroflowBackend::default(), &clip, &opts(50.0)));
        let write = store.save_soon("/a", &opts(50.0), &a).unwrap(); // a writer that does not get on
        let t = Instant::now();
        store.finish(Duration::from_millis(200));
        assert!(t.elapsed() < Duration::from_millis(600), "the end hangs");
        write(); // it goes on after the time is up: it stops and removes its part
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        assert!(store.save_soon("/b", &opts(50.0), &a).is_none(), "nothing new starts");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_folder_keeps_its_limits_and_foreign_files() {
        let dir = std::env::temp_dir().join(format!("sq-gyro-store-limit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t0 = SystemTime::now() - Duration::from_secs(1000);
        let put = |name: &str, age_rank: u64| {
            let f = std::fs::File::create(dir.join(name)).unwrap();
            f.set_len(100).unwrap();
            f.set_modified(t0 + Duration::from_secs(age_rank)).unwrap();
        };
        put("notes.txt", 0);
        for n in 0..6 {
            put(&format!("aa-{n}.{EXTENSION}"), n);
        }
        put(&format!("bb-0.{EXTENSION}"), 1);
        let names = || entries(&dir).into_iter().map(|e| e.name).collect::<Vec<_>>();
        prune(&dir, 1 << 20);
        assert_eq!(names().len(), PER_CLIP + 1);
        assert!(!dir.join(format!("aa-0.{EXTENSION}")).exists());
        prune(&dir, 250);
        assert_eq!(names(), vec![format!("aa-5.{EXTENSION}"), format!("aa-4.{EXTENSION}")]);
        assert!(dir.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
