//! Session-local credits for queue-write staging. Wait only outside renderer locks.
//! Each reservation also accounts for its staging bytes; only the GPU callback
//! or dropping an unused permit returns them.
//! WebGPU writes from WASM memory directly, without native staging workers.

use rune::wgpu;
use std::ops::Deref;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, Weak};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

/// Rune defers WebGPU buffer destruction across pending encoders and submissions.
pub(crate) struct OwnedBuffer(pub(crate) wgpu::Buffer);

impl Deref for OwnedBuffer {
    type Target = wgpu::Buffer;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for OwnedBuffer {
    fn drop(&mut self) {
        self.0.destroy();
    }
}

/// The sole owner of a texture. Unlike buffers, it must outlive every encoder using a view.
pub(crate) struct OwnedView(pub(crate) wgpu::TextureView);

impl Deref for OwnedView {
    type Target = wgpu::TextureView;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for OwnedView {
    fn drop(&mut self) {
        self.0.texture().destroy();
    }
}

#[cfg(not(target_arch = "wasm32"))]
const POLL_SLICE: Duration = Duration::from_millis(25);
#[cfg(not(target_arch = "wasm32"))]
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Staging bytes reserved but not yet returned by the GPU.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
type DeviceFailure = Arc<Mutex<Option<String>>>;

#[cfg(not(target_arch = "wasm32"))]
pub struct DeviceStatus {
    device: wgpu::Device,
    failure: DeviceFailure,
}

#[cfg(not(target_arch = "wasm32"))]
impl DeviceStatus {
    /// Installs the crate's uncaptured-error and device-lost handlers on
    /// `device`, taking over both callbacks. Use only for a device this crate
    /// owns; a device owned by another renderer must use [`Self::passive`].
    pub fn new(device: wgpu::Device) -> Arc<Self> {
        let status = Arc::new(Self {
            device,
            failure: Arc::new(Mutex::new(None)),
        });
        let failure = Arc::clone(&status.failure);
        status
            .device
            .on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
                fail(
                    &failure,
                    t!("graphics.device.preview_failed", error = error),
                );
            }));
        let failure = Arc::clone(&status.failure);
        status
            .device
            .set_device_lost_callback(move |reason, message| {
                fail(
                    &failure,
                    t!(
                        "graphics.device.lost",
                        reason = format_args!("{reason:?}"),
                        message = message
                    ),
                );
            });
        status
    }

    /// Tracks failures without touching the device's callbacks, for a device
    /// owned by another renderer (Rune). The owner keeps its handlers; upload
    /// waits still poll the device and report their own errors.
    pub(crate) fn passive(device: wgpu::Device) -> Arc<Self> {
        Arc::new(Self {
            device,
            failure: Arc::new(Mutex::new(None)),
        })
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        check(&self.failure)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn check(failure: &DeviceFailure) -> Result<(), String> {
    match failure.lock() {
        Ok(error) => error
            .as_ref()
            .map_or(Ok(()), |message| Err(message.clone())),
        Err(_) => Err(t!("graphics.device.state_unavailable").to_owned()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn fail(failure: &DeviceFailure, message: String) {
    if let Ok(mut error) = failure.lock()
        && error.is_none()
    {
        *error = Some(message);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Progress {
    pending: usize,
    pending_bytes: usize,
    submitted: usize,
    waiting_since: Option<Instant>,
}

#[cfg(not(target_arch = "wasm32"))]
pub struct UploadState {
    progress: Mutex<Progress>,
    changed: Condvar,
    failure: DeviceFailure,
}

#[cfg(not(target_arch = "wasm32"))]
impl UploadState {
    /// Returns the bytes and credit owned by an unused permit or GPU callback.
    fn release(&self, reserved_bytes: usize, submitted: bool) {
        if let Ok(mut progress) = self.progress.lock() {
            progress.pending -= 1;
            progress.pending_bytes -= reserved_bytes;
            if submitted {
                progress.submitted -= 1;
                progress.waiting_since = None;
            }
        }
        self.changed.notify_all();
    }
}

/// An empty window admits one oversized batch; anything else must fit in both
/// the free credit budget and the pending-byte budget.
#[cfg(not(target_arch = "wasm32"))]
fn admits(progress: &Progress, capacity: usize, bytes: usize) -> bool {
    if progress.pending >= capacity {
        return false;
    }
    match progress.pending_bytes.checked_add(bytes) {
        Some(total) => total <= MAX_PENDING_BYTES || progress.pending == 0,
        // Overflowing budget arithmetic can only pass through an empty
        // window, and an empty window cannot overflow the sum.
        None => false,
    }
}

/// Workers may hold a window for as long as they like: it never keeps the device alive.
#[cfg(not(target_arch = "wasm32"))]
pub struct UploadWindow {
    device: Weak<DeviceStatus>,
    capacity: usize,
    state: Arc<UploadState>,
}

#[cfg(not(target_arch = "wasm32"))]
impl UploadWindow {
    pub fn with_device(device: &Arc<DeviceStatus>, capacity: usize) -> Self {
        let state = Arc::new(UploadState {
            progress: Mutex::new(Progress::default()),
            changed: Condvar::new(),
            failure: Arc::clone(&device.failure),
        });
        Self {
            device: Arc::downgrade(device),
            capacity,
            state,
        }
    }

    fn device(&self) -> Result<Arc<DeviceStatus>, String> {
        self.device
            .upgrade()
            .ok_or_else(|| t!("graphics.device.released").to_owned())
    }

    /// Reserves staging capacity before taking the renderer lock or allocating GPU resources.
    /// `bytes` counts what the call will stage for the GPU. Admission waits while credits
    /// or the byte budget run out, except that one oversized batch still passes through
    /// an otherwise empty window.
    pub fn acquire(
        self: &Arc<Self>,
        bytes: usize,
        current: &impl Fn() -> Result<(), String>,
    ) -> Result<UploadPermit, String> {
        if self.capacity == 0 {
            return Err(t!("graphics.upload.no_credits").to_owned());
        }
        loop {
            current()?;
            let device = self.device()?;
            device.check()?;
            let mut progress = self
                .state
                .progress
                .lock()
                .map_err(|_| t!("graphics.upload.unavailable").to_owned())?;
            if admits(&progress, self.capacity, bytes) {
                // An admitted reservation cannot overflow: either the budget
                // check passed the exact sum, or the window was empty, where
                // the new bytes are the whole sum.
                progress.pending += 1;
                progress.pending_bytes += bytes;
                return Ok(UploadPermit {
                    device: device.device.clone(),
                    state: Some(Arc::clone(&self.state)),
                    reserved_bytes: bytes,
                });
            }
            self.wait(&device, progress, current)?;
        }
    }

    /// Waits for every reserved upload to complete; never call with the renderer locked.
    pub fn drain(&self, current: &impl Fn() -> Result<(), String>) -> Result<(), String> {
        loop {
            current()?;
            let device = self.device()?;
            device.check()?;
            let progress = self
                .state
                .progress
                .lock()
                .map_err(|_| t!("graphics.upload.unavailable").to_owned())?;
            if progress.pending == 0 {
                return Ok(());
            }
            self.wait(&device, progress, current)?;
        }
    }

    fn wait(
        &self,
        device: &DeviceStatus,
        mut progress: std::sync::MutexGuard<'_, Progress>,
        current: &impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        if progress.submitted == 0 {
            // A producer owns a credit but has not submitted it yet.
            drop(
                self.state
                    .changed
                    .wait_timeout(progress, POLL_SLICE)
                    .map_err(|_| t!("graphics.upload.unavailable").to_owned())?,
            );
        } else {
            progress.waiting_since.get_or_insert_with(Instant::now);
            drop(progress);
            match device.device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(POLL_SLICE),
            }) {
                Ok(_) => {}
                Err(wgpu::PollError::Timeout) => {
                    let progress = self
                        .state
                        .progress
                        .lock()
                        .map_err(|_| t!("graphics.upload.unavailable").to_owned())?;
                    let stalled = progress
                        .waiting_since
                        .is_some_and(|time| time.elapsed() >= STALL_TIMEOUT);
                    drop(progress);
                    if stalled {
                        fail(&device.failure, t!("graphics.upload.stalled").to_owned());
                    }
                }
                Err(error) => {
                    fail(&device.failure, t!("graphics.upload.failed", error = error));
                }
            }
        }
        current()?;
        device.check()
    }
}

/// An unused reservation returns on drop. Submitted credits, with their bytes,
/// return only from the GPU callback.
pub struct UploadPermit {
    device: wgpu::Device,
    #[cfg(not(target_arch = "wasm32"))]
    state: Option<Arc<UploadState>>,
    #[cfg(not(target_arch = "wasm32"))]
    reserved_bytes: usize,
}

impl UploadPermit {
    #[cfg(target_arch = "wasm32")]
    pub(super) fn web(device: &wgpu::Device) -> Self {
        Self {
            device: device.clone(),
        }
    }

    pub(crate) fn check(&self, device: &wgpu::Device) -> Result<(), String> {
        if &self.device != device {
            return Err(t!("graphics.upload.wrong_device").to_owned());
        }
        #[cfg(not(target_arch = "wasm32"))]
        check(&self.state.as_ref().unwrap().failure)?;
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn submit(mut self, queue: &wgpu::Queue) -> Result<(), String> {
        let state = Arc::clone(self.state.as_ref().unwrap());
        let reserved_bytes = self.reserved_bytes;
        // Queue writes become submissions even when no frame is due.
        queue.submit(std::iter::empty::<wgpu::CommandBuffer>());
        {
            let mut progress = state
                .progress
                .lock()
                .map_err(|_| t!("graphics.upload.unavailable").to_owned())?;
            progress.submitted += 1;
        }
        self.state.take();
        let completed = Arc::clone(&state);
        queue.on_submitted_work_done(move || completed.release(reserved_bytes, true));
        state.changed.notify_all();
        check(&state.failure)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for UploadPermit {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            state.release(self.reserved_bytes, false);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn progress(pending: usize, pending_bytes: usize, submitted: usize) -> Progress {
        Progress {
            pending,
            pending_bytes,
            submitted,
            waiting_since: None,
        }
    }

    fn state(progress: Progress) -> UploadState {
        UploadState {
            progress: Mutex::new(progress),
            changed: Condvar::new(),
            failure: Arc::new(Mutex::new(None)),
        }
    }

    /// Progress stored by these tests is never poisoned; keep the poisoned
    /// branch explicit instead of unwrapping the lock result directly.
    fn guarded(progress: &Mutex<Progress>) -> Result<std::sync::MutexGuard<'_, Progress>, String> {
        progress
            .lock()
            .map_err(|_| String::from("The tested window lock must stay unpoisoned."))
    }

    #[test]
    fn admission_fits_only_within_free_credits_and_the_byte_budget() {
        // A sum exactly on the budget still admits with free credits.
        assert!(admits(&progress(1, MAX_PENDING_BYTES - 1024, 1), 2, 1024));
        // One byte over the budget waits, even while credits remain.
        assert!(!admits(&progress(1, MAX_PENDING_BYTES - 1024, 1), 2, 1025));
        // An oversized batch waits behind any pending reservation...
        assert!(!admits(&progress(1, 1024, 1), 2, MAX_PENDING_BYTES + 1));
        // ...but one oversized batch passes through an empty window.
        assert!(admits(&progress(0, 0, 0), 1, MAX_PENDING_BYTES + 1));
        // A full credit budget blocks even zero-byte batches.
        assert!(!admits(&progress(2, 0, 2), 2, 0));
        // Saturated accounting never admits before arithmetic would overflow.
        assert!(!admits(&progress(1, usize::MAX, 1), 2, 1));
    }

    #[test]
    fn dropping_an_unused_permit_returns_its_bytes_and_credit_once() {
        let state = state(progress(2, 3072, 0));
        state.release(1024, false);
        let progress = guarded(&state.progress).unwrap();
        assert_eq!(progress.pending, 1);
        assert_eq!(progress.pending_bytes, 2048);
        assert_eq!(progress.submitted, 0);
        assert!(progress.waiting_since.is_none());
    }

    #[test]
    fn the_gpu_callback_release_returns_bytes_and_lifts_the_stall_clock() {
        let mut progress = progress(1, 8192, 1);
        progress.waiting_since = Some(Instant::now());
        let state = state(progress);
        state.release(8192, true);
        let progress = guarded(&state.progress).unwrap();
        assert_eq!(progress.pending, 0);
        assert_eq!(progress.pending_bytes, 0);
        assert_eq!(progress.submitted, 0);
        assert!(progress.waiting_since.is_none());
    }
}
