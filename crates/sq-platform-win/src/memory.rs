//! Resident memory of this process (`GetProcessMemoryInfo`): the working set, the number `ps -o rss` reports on the Mac and Linux.

use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The working set of this process in bytes; `None` when the system cannot say.
pub fn working_set_bytes() -> Option<u64> {
    // SAFETY: zeroed counters are a valid value of the plain C struct.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    counters.cb = size;
    // SAFETY: `GetCurrentProcess` is the pseudo handle of this process (it needs no close); `counters` is a valid out
    // structure of `size` bytes with `cb` set, as the call requires.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (ok != 0).then_some(counters.WorkingSetSize as u64)
}

/// The system's low-memory notification (`CreateMemoryResourceNotification`): signalled while available physical memory is low.
pub struct LowMemoryWatch(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: the handle is only passed to `QueryMemoryResourceNotification` and `CloseHandle`, both fine from any thread.
unsafe impl Send for LowMemoryWatch {}

impl LowMemoryWatch {
    pub fn new() -> Option<LowMemoryWatch> {
        use windows_sys::Win32::System::Memory::{CreateMemoryResourceNotification, LowMemoryResourceNotification};
        // SAFETY: plain call with an enum value; a null handle means failure.
        let h = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) };
        (!h.is_null()).then_some(LowMemoryWatch(h))
    }

    /// Whether the system reports low memory right now.
    pub fn is_low(&self) -> bool {
        use windows_sys::Win32::System::Memory::QueryMemoryResourceNotification;
        let mut state = 0;
        // SAFETY: the handle is live (closed in `drop`), `state` is a valid out value.
        let ok = unsafe { QueryMemoryResourceNotification(self.0, &mut state) };
        ok != 0 && state != 0
    }
}

impl Drop for LowMemoryWatch {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateMemoryResourceNotification` and is closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_working_set_of_the_test_process_is_known() {
        let bytes = super::working_set_bytes();
        assert!(bytes.is_some_and(|b| b > 1 << 20), "{bytes:?}");
    }
}
