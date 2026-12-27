//! Automatic preview worker counts and memory budgets.

use std::sync::LazyLock;

use litematica_preview_core::{PreviewOptions, max_worker_threads};

const MIB: usize = 1 << 20;

pub(crate) fn preview_options() -> PreviewOptions {
    static AVAILABLE: LazyLock<u8> = LazyLock::new(max_worker_threads);
    options_for_workers(*AVAILABLE)
}

fn options_for_workers(available: u8) -> PreviewOptions {
    let thread_count = (available >= 2).then_some(available.min(4));
    PreviewOptions {
        memory_limit_mb: None,
        chunk_size: Some(32),
        thread_count,
        speed_first: thread_count.is_some(),
    }
}

/// Soft limit for streamed terrain, excluding the resident atlas.
pub(crate) fn world_budget_bytes() -> usize {
    world_budget_for(total_bytes())
}

fn world_budget_for(total: Option<u64>) -> usize {
    let Some(bytes) = total else {
        return 128 * MIB;
    };
    (bytes / 32).clamp(64 * MIB as u64, 512 * MIB as u64) as usize
}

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

/// Resident file previews share this allowance, with the active tab taking priority.
pub(crate) fn resident_budget() -> usize {
    static BUDGET: LazyLock<usize> = LazyLock::new(|| {
        total_bytes()
            .map(|total| usize::try_from(total / 4).unwrap_or(usize::MAX))
            .unwrap_or_default()
            .max(1024 * MIB)
    });
    *BUDGET
}

pub(crate) fn total_bytes() -> Option<u64> {
    static TOTAL: LazyLock<Option<u64>> = LazyLock::new(detect_total_bytes);
    *TOTAL
}

/// Temporary mesh output awaiting upload, separate from resident scenes and GPU staging.
pub(crate) fn mesh_work_budget() -> usize {
    (resident_budget() / 16).clamp(64 * MIB, 256 * MIB)
}

#[cfg(target_os = "macos")]
fn detect_total_bytes() -> Option<u64> {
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
fn detect_total_bytes() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find(|line| line.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    kib.checked_mul(1024)
}

#[cfg(windows)]
fn detect_total_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: the struct is plain data; `dwLength` is set before the call reads it.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status` is a valid, initialized MEMORYSTATUSEX.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status.ullTotalPhys)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn detect_total_bytes() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_only_request_parallel_work_when_two_workers_are_available() {
        for (available, expected) in [
            (0, None),
            (1, None),
            (2, Some(2)),
            (3, Some(3)),
            (16, Some(4)),
        ] {
            let options = options_for_workers(available);
            assert_eq!(options.chunk_size, Some(32));
            assert_eq!(options.thread_count, expected);
            assert_eq!(options.speed_first, expected.is_some());
        }
    }

    #[test]
    fn terrain_budget_scales_with_physical_memory_in_bytes() {
        const GIB: u64 = 1 << 30;
        assert_eq!(world_budget_for(None), 128 * MIB);
        assert_eq!(world_budget_for(Some(GIB)), 64 * MIB);
        assert_eq!(world_budget_for(Some(8 * GIB)), 256 * MIB);
        assert_eq!(world_budget_for(Some(8 * GIB - 4096)), 256 * MIB - 128);
        assert_eq!(world_budget_for(Some(32 * GIB)), 512 * MIB);
    }
}
