//! Sizes caches against the machine's physical memory.

use std::sync::LazyLock;

const MIB: usize = 1 << 20;

/// Bytes the inactive preview cache may hold: an eighth of physical memory,
/// clamped to 512 MiB–2 GiB, or 512 MiB when the total is unknown.
pub(crate) fn parked_budget() -> usize {
    static BUDGET: LazyLock<usize> = LazyLock::new(|| {
        total_bytes()
            .and_then(|total| usize::try_from(total / 8).ok())
            .map_or(512 * MIB, |eighth| eighth.clamp(512 * MIB, 2048 * MIB))
    });
    *BUDGET
}

#[cfg(target_os = "macos")]
fn total_bytes() -> Option<u64> {
    let mut total: u64 = 0;
    let mut size = size_of::<u64>();
    // SAFETY: `hw.memsize` is a u64, and `size` describes exactly that buffer.
    let status = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut total).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && size == size_of::<u64>()).then_some(total)
}

#[cfg(target_os = "linux")]
fn total_bytes() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find(|line| line.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    kib.checked_mul(1024)
}

#[cfg(windows)]
fn total_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the struct is plain data; `dwLength` is set before the call reads it.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status` is a valid, initialized MEMORYSTATUSEX.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.ullTotalPhys)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn total_bytes() -> Option<u64> {
    None
}
