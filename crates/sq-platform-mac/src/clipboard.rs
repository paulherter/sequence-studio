//! The general pasteboard: its change count, what it offers, and a picture's data as it lies there. The main thread asks
//! (`sq_platform::clipboard` sees to that), so nothing here decodes.

use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use std::ffi::{CStr, c_char, c_void};

fn general() -> Option<*mut AnyObject> {
    let class = AnyClass::get(c"NSPasteboard")?;
    // SAFETY: `generalPasteboard` returns a live singleton (or nil).
    let board: *mut AnyObject = unsafe { msg_send![class, generalPasteboard] };
    (!board.is_null()).then_some(board)
}

/// The pasteboard's change count: it moves whenever any app copies. Cheap enough for every frame.
pub fn clipboard_token() -> Option<u64> {
    // SAFETY: a plain getter on the live singleton.
    general().map(|board| unsafe { msg_send![board, changeCount] }).map(|count: isize| count as u64)
}

/// The change count and whether files and/or a picture are on offer. `None` when the pasteboard is unreachable.
pub fn clipboard_facts() -> Option<(u64, bool, bool)> {
    let token = clipboard_token()?;
    let (files, image) = kinds_of(general()?);
    Some((token, files, image))
}

/// The copied picture's file data, PNG when there is one, else TIFF (the pasteboard makes one from other kinds).
pub fn clipboard_picture() -> Option<Vec<u8>> {
    picture_of(general()?)
}

fn kinds_of(board: *mut AnyObject) -> (bool, bool) {
    let (mut files, mut image) = (false, false);
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: `board` is a live pasteboard; `types` returns an NSArray of NSString (or nil); `count`,
        // `objectAtIndex:` and `UTF8String` are plain getters and everything lives until the pool ends.
        unsafe {
            let types: *mut AnyObject = msg_send![board, types];
            let n: usize = if types.is_null() { 0 } else { msg_send![types, count] };
            for i in 0..n {
                let ty: *mut AnyObject = msg_send![types, objectAtIndex: i];
                let raw: *const c_char = if ty.is_null() { std::ptr::null() } else { msg_send![ty, UTF8String] };
                if raw.is_null() {
                    continue;
                }
                match CStr::from_ptr(raw).to_str().unwrap_or("") {
                    "public.file-url" | "NSFilenamesPboardType" => files = true,
                    "public.png" | "public.tiff" | "public.jpeg" => image = true,
                    _ => {}
                }
            }
        }
    });
    (files, image)
}

fn picture_of(board: *mut AnyObject) -> Option<Vec<u8>> {
    let string = AnyClass::get(c"NSString")?;
    objc2::rc::autoreleasepool(|_| {
        [c"public.png", c"public.tiff"].into_iter().find_map(|kind| {
            // SAFETY: `board` is a live pasteboard; `dataForType:` returns an NSData (or nil) that lives until the pool
            // ends, and `bytes` points at `length` readable bytes for as long.
            unsafe {
                let kind: *mut AnyObject = msg_send![string, stringWithUTF8String: kind.as_ptr()];
                let data: *mut AnyObject = msg_send![board, dataForType: kind];
                if data.is_null() {
                    return None;
                }
                let (bytes, len): (*const c_void, usize) = (msg_send![data, bytes], msg_send![data, length]);
                (!bytes.is_null() && len > 0).then(|| std::slice::from_raw_parts(bytes.cast::<u8>(), len).to_vec())
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// A pasteboard of its own name: never the user's.
    fn named(name: &str) -> *mut AnyObject {
        let name = std::ffi::CString::new(name).unwrap();
        // SAFETY: class methods with valid arguments; a named pasteboard is a live object kept by the system.
        unsafe {
            let text: *mut AnyObject =
                msg_send![AnyClass::get(c"NSString").unwrap(), stringWithUTF8String: name.as_ptr()];
            msg_send![AnyClass::get(c"NSPasteboard").unwrap(), pasteboardWithName: text]
        }
    }

    fn bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
    }

    /// Another program copies a picture; how long the thread that fetches its raw data is busy. 33 MB is a 4K picture that
    /// does not compress at all, 8 MB a usual 4K screenshot.
    #[test]
    fn a_4k_picture_of_another_program_is_fetched_raw() {
        for len in [8_000_000, 33_177_600] {
            let name = format!("sq-test-{}-{len}", std::process::id());
            let copied = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "clipboard::tests::the_other_program", "--ignored"])
                .env("SQ_BOARD", &name)
                .env("SQ_BOARD_LEN", len.to_string())
                .status()
                .unwrap();
            assert!(copied.success());
            let board = named(&name);
            let t = Instant::now();
            let kinds = kinds_of(board);
            let asked = t.elapsed();
            let t = Instant::now();
            let got = picture_of(board);
            let fetched = t.elapsed();
            // SAFETY: gives the test's own pasteboard back to the system.
            let () = unsafe { msg_send![board, releaseGlobally] };
            assert_eq!(kinds, (false, true));
            assert!(got == Some(bytes(len)), "the data came over changed");
            sq_os::errln!("{len} bytes: kinds {asked:?}, raw data {fetched:?}");
        }
    }

    /// Not a test of its own: the program that copies, started by the test above.
    #[test]
    #[ignore = "started by a_4k_picture_of_another_program_is_fetched_raw"]
    fn the_other_program() {
        let (Ok(name), Ok(len)) = (std::env::var("SQ_BOARD"), std::env::var("SQ_BOARD_LEN")) else { return };
        let data = bytes(len.parse().unwrap());
        let board = named(&name);
        // SAFETY: plain calls on the test's own pasteboard; the NSData copies the bytes.
        unsafe {
            let _: isize = msg_send![board, clearContents];
            let ns: *mut AnyObject = msg_send![
                AnyClass::get(c"NSData").unwrap(),
                dataWithBytes: data.as_ptr().cast::<c_void>(),
                length: data.len()
            ];
            let kind: *mut AnyObject =
                msg_send![AnyClass::get(c"NSString").unwrap(), stringWithUTF8String: c"public.png".as_ptr()];
            let ok: bool = msg_send![board, setData: ns, forType: kind];
            assert!(ok);
        }
    }
}
