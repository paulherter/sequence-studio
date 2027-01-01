//! The one door to the system clipboard. It is shut until the windowed app opens it with [`use_system`]; until then every
//! call answers from a small clipboard of its own thread. Tests, command-line runs and benches therefore never see or
//! change what the user has copied, and a test that opens the door fails.
//!
//! On the Mac the door also needs the main thread: `NSPasteboard` read by two threads at once crashes.
//!
//! [`clipboard_token`] is one counter, for every frame (the Paste menu rule); [`clipboard_facts`] also looks at the kinds on
//! offer and is asked when the counter moved. Neither reads or decodes data.
//! Mac: `NSPasteboard` change count and type names. Windows: `GetClipboardSequenceNumber` and
//! `IsClipboardFormatAvailable`. Linux has no cheap, portable owner-change signal without a display connection of our
//! own (arboard hides it), so it answers `None` and the caller falls back to a timed read.
// shortcut: Linux answers None (timed full read in sq-app-hosts); upgrade with the offered MIME types of the Wayland
// data-device / X11 selection targets.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// What the clipboard offers right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardFacts {
    /// Changes whenever any app puts new content on the clipboard.
    pub token: u64,
    /// File paths are offered.
    pub files: bool,
    /// A picture is offered.
    pub image: bool,
}

/// A picture as rows of RGBA8 without padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// Pixels per row.
    pub width: usize,
    /// Rows.
    pub height: usize,
    /// `width * height * 4` bytes.
    pub rgba: Vec<u8>,
}

/// A copied picture as it was fetched. On the Mac this is the raw file data, so the main thread only fetches; a worker
/// decodes it.
#[derive(Clone, Debug)]
pub struct FetchedPicture(Fetched);

#[derive(Clone, Debug)]
enum Fetched {
    Pixels(Picture),
    #[cfg(target_os = "macos")]
    File(Vec<u8>),
}

impl FetchedPicture {
    /// The pixels; `None` when the data is no picture.
    pub fn decode(self) -> Option<Picture> {
        match self.0 {
            Fetched::Pixels(p) => Some(p),
            #[cfg(target_os = "macos")]
            Fetched::File(data) => {
                let image = image::load_from_memory(&data).ok()?.into_rgba8();
                let (width, height) = (image.width() as usize, image.height() as usize);
                Some(Picture { width, height, rgba: image.into_raw() })
            }
        }
    }
}

/// What a thread has on its own clipboard while the door is shut.
#[derive(Clone, Debug, Default)]
struct Own {
    token: u64,
    text: Option<String>,
    files: Vec<PathBuf>,
    picture: Option<Picture>,
}

static SYSTEM: AtomicBool = AtomicBool::new(false);

thread_local! {
    static OWN: RefCell<Own> = RefCell::default();
}

/// Opens the door: from now on the calls here mean the user's clipboard. Only the windowed app and the installer do this.
///
/// # Panics
/// In a test program, so that no test can read or change what the user has copied.
pub fn use_system() {
    let exe = std::env::current_exe().unwrap_or_default();
    assert!(!is_test_program(&exe), "a test reached for the user's clipboard");
    SYSTEM.store(true, Ordering::Release);
}

/// Cargo puts test programs into `deps`; the app and the installer never run from there.
fn is_test_program(exe: &Path) -> bool {
    exe.parent().and_then(Path::file_name).is_some_and(|dir| dir == "deps")
}

/// Where a call goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Door {
    Own,
    System,
    /// The Mac's clipboard asked from a worker thread: nothing is read or written.
    WrongThread,
}

fn door_for(open: bool, needs_main: bool, on_main: bool) -> Door {
    match (open, needs_main && !on_main) {
        (false, _) => Door::Own,
        (true, true) => Door::WrongThread,
        (true, false) => Door::System,
    }
}

fn door() -> Door {
    #[cfg(target_os = "macos")]
    // SAFETY: takes no argument and only reads which thread is asking.
    let on_main = unsafe { libc::pthread_main_np() } == 1;
    #[cfg(not(target_os = "macos"))]
    let on_main = true;
    let door = door_for(SYSTEM.load(Ordering::Acquire), cfg!(target_os = "macos"), on_main);
    debug_assert_ne!(door, Door::WrongThread, "the Mac's clipboard belongs to the main thread");
    door
}

/// Puts files and a picture on this thread's own clipboard, as a copy in another app would. Never the user's clipboard.
pub fn put_on_own(files: Vec<PathBuf>, picture: Option<Picture>) {
    OWN.with_borrow_mut(|o| *o = Own { token: o.token + 1, text: None, files, picture });
}

/// A counter that moves whenever anything is copied, or `None` when this system cannot tell cheaply.
pub fn clipboard_token() -> Option<u64> {
    match door() {
        Door::Own => Some(OWN.with_borrow(|o| o.token)),
        Door::WrongThread => None,
        #[cfg(target_os = "macos")]
        Door::System => sq_platform_mac::clipboard_token(),
        #[cfg(not(target_os = "macos"))]
        Door::System => clipboard_facts().map(|f| f.token), // Windows: four calls without a round trip; Linux: none
    }
}

/// The clipboard's facts, or `None` when this system cannot tell cheaply.
pub fn clipboard_facts() -> Option<ClipboardFacts> {
    match door() {
        Door::Own => Some(OWN.with_borrow(|o| ClipboardFacts {
            token: o.token,
            files: !o.files.is_empty(),
            image: o.picture.is_some(),
        })),
        Door::WrongThread => None,
        Door::System => {
            #[cfg(target_os = "macos")]
            let raw = sq_platform_mac::clipboard_facts();
            #[cfg(windows)]
            let raw = sq_platform_win::clipboard_facts();
            #[cfg(not(any(target_os = "macos", windows)))]
            let raw: Option<(u64, bool, bool)> = None;
            raw.map(|(token, files, image)| ClipboardFacts { token, files, image })
        }
    }
}

/// The copied text.
pub fn read_text() -> Option<String> {
    match door() {
        Door::Own => OWN.with_borrow(|o| o.text.clone()),
        Door::WrongThread => None,
        Door::System => arboard::Clipboard::new().ok()?.get_text().ok(),
    }
}

/// Copies `text`; the error says why the system refused.
pub fn write_text(text: String) -> Result<(), String> {
    match door() {
        Door::Own => {
            OWN.with_borrow_mut(|o| *o = Own { token: o.token + 1, text: Some(text), ..Own::default() });
            Ok(())
        }
        Door::WrongThread => Err("asked from a worker thread".to_string()),
        Door::System => arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).map_err(|e| e.to_string()),
    }
}

/// The copied files (Windows CF_HDROP, Mac file URLs, Linux `text/uri-list`).
pub fn read_files() -> Vec<PathBuf> {
    match door() {
        Door::Own => OWN.with_borrow(|o| o.files.clone()),
        Door::WrongThread => Vec::new(),
        Door::System => arboard::Clipboard::new().ok().and_then(|mut c| c.get().file_list().ok()).unwrap_or_default(),
    }
}

/// The copied picture (Windows CF_DIB/PNG, Mac PNG/TIFF, Linux `image/png`), not yet decoded on the Mac.
pub fn fetch_picture() -> Option<FetchedPicture> {
    match door() {
        Door::Own => OWN.with_borrow(|o| o.picture.clone()).map(|p| FetchedPicture(Fetched::Pixels(p))),
        Door::WrongThread => None,
        #[cfg(target_os = "macos")]
        Door::System => sq_platform_mac::clipboard_picture().map(|data| FetchedPicture(Fetched::File(data))),
        #[cfg(not(target_os = "macos"))]
        Door::System => {
            let image = arboard::Clipboard::new().ok()?.get_image().ok()?;
            let picture = Picture { width: image.width, height: image.height, rgba: image.bytes.into_owned() };
            Some(FetchedPicture(Fetched::Pixels(picture)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "a test reached for the user's clipboard")]
    fn a_test_that_opens_the_door_fails() {
        use_system();
    }

    #[test]
    fn a_shut_door_answers_from_the_threads_own_clipboard() {
        assert_eq!((read_text(), read_files()), (None, Vec::new()));
        assert!(fetch_picture().is_none());
        write_text("mine".to_string()).unwrap();
        assert_eq!(read_text().as_deref(), Some("mine"));
        assert_eq!(std::thread::spawn(read_text).join().unwrap(), None, "another test sees nothing of it");
        let before = clipboard_facts().unwrap();
        put_on_own(vec!["/a.mov".into()], None);
        let after = clipboard_facts().unwrap();
        assert!(after.files && !after.image && after.token != before.token && read_text().is_none());
    }

    /// What a program copies as PNG or TIFF comes out with the same pixels, also half transparent ones.
    #[cfg(target_os = "macos")]
    #[test]
    fn raw_picture_data_decodes_to_the_copied_pixels() {
        let pixels = vec![1, 2, 3, 255, 200, 100, 50, 128, 0, 0, 0, 0, 255, 255, 255, 255];
        let image = image::RgbaImage::from_raw(2, 2, pixels.clone()).unwrap();
        for format in [image::ImageFormat::Png, image::ImageFormat::Tiff] {
            let mut data = std::io::Cursor::new(Vec::new());
            image.write_to(&mut data, format).unwrap();
            let got = FetchedPicture(Fetched::File(data.into_inner())).decode();
            assert_eq!(got, Some(Picture { width: 2, height: 2, rgba: pixels.clone() }), "{format:?}");
        }
        assert!(FetchedPicture(Fetched::File(b"no picture".to_vec())).decode().is_none());
    }

    #[test]
    fn an_open_door_on_the_mac_needs_the_main_thread() {
        assert_eq!(door_for(true, true, false), Door::WrongThread);
        assert_eq!(door_for(true, true, true), Door::System);
        assert_eq!(door_for(true, false, false), Door::System);
        assert_eq!(door_for(false, true, false), Door::Own);
    }

    #[test]
    fn only_test_programs_lie_in_deps() {
        assert!(is_test_program(Path::new("/x/target/debug/deps/sq_app_hosts-1f")));
        for app in
            ["/x/target/loop/sequence-studio", "/Applications/Sequence Studio.app/Contents/MacOS/sequence-studio"]
        {
            assert!(!is_test_program(Path::new(app)));
        }
    }

    /// Every crate goes through this file: no source talks to the system clipboard itself, and only the two programs with
    /// a window open the door.
    #[test]
    fn nothing_goes_around_the_door() {
        fn walk(dir: &Path, found: &mut Vec<String>, seen: &mut usize) {
            for p in std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()) {
                if p.is_dir() {
                    walk(&p, found, seen);
                } else if p.extension().is_some_and(|e| e == "rs") {
                    *seen += 1;
                    let text = std::fs::read_to_string(&p).unwrap();
                    let name = p.to_string_lossy().replace('\\', "/");
                    let door =
                        ["/sq-platform/", "/sq-platform-mac/", "/sq-platform-win/"].iter().any(|d| name.contains(d));
                    if !door && ["arboard::", "NSPasteboard\"", "OpenClipboard"].iter().any(|n| text.contains(n)) {
                        found.push(name.clone());
                    }
                    let opens = ["/sequence-studio/src/main.rs", "/sq-installer/src/app.rs"];
                    if !door && text.contains("use_system()") && !opens.iter().any(|o| name.ends_with(o)) {
                        found.push(format!("{name} opens the door"));
                    }
                }
            }
        }
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let (mut found, mut seen) = (Vec::new(), 0);
        for krate in std::fs::read_dir(crates).unwrap().flatten() {
            for part in ["src", "tests"] {
                let dir = krate.path().join(part);
                if dir.is_dir() {
                    walk(&dir, &mut found, &mut seen);
                }
            }
        }
        assert!(seen > 500, "only {seen} files looked at");
        assert!(found.is_empty(), "use sq_platform::clipboard instead: {found:#?}");
    }
}
