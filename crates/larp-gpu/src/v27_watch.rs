//! V27 (`LARP_V27_DISPLAY_PACED`): background graphics-queue fence watcher for
//! GPU-completion display spacing (`porto_fgpace::done`).

use std::sync::mpsc::{self, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Fence;

const WAIT_DEADLINE: Duration = Duration::from_millis(200);

struct SendFence(ID3D12Fence);

// SAFETY: D3D12 fences are free-threaded (`GetCompletedValue` / `SetEventOnCompletion`).
unsafe impl Send for SendFence {}

/// Watches graphics-queue fence completion for a shown picture on a small
/// background thread and reports `(kept, Instant::now())` to `porto_fgpace::done`.
///
/// Completion is decided solely by `fence.GetCompletedValue() >= target`, never
/// by `WaitForSingleObject`'s return value: if a previous wait timed out, its
/// still-pending `SetEventOnCompletion` registration can wake a later wait early,
/// and checking `GetCompletedValue()` inside the deadline loop ensures a stale
/// wake simply loops instead of reporting the wrong completion time.
pub(crate) fn watch_done(fence: &ID3D12Fence, value: u64, kept: bool) {
    static TX: OnceLock<SyncSender<(SendFence, u64, bool)>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<(SendFence, u64, bool)>(16);
        let _ = std::thread::Builder::new()
            .name("v27-fg-done".into())
            .spawn(move || {
                // SAFETY: Win32 auto-reset event created once for the watcher thread's lifetime.
                let Ok(event) = (unsafe {
                    windows::Win32::System::Threading::CreateEventW(None, false, false, None)
                }) else {
                    return;
                };
                while let Ok((SendFence(fence), target, is_kept)) = rx.recv() {
                    let deadline = Instant::now() + WAIT_DEADLINE;
                    let mut registered = false;
                    loop {
                        // SAFETY: `fence` is a live D3D12 fence; `GetCompletedValue` is thread-safe.
                        if unsafe { fence.GetCompletedValue() } >= target {
                            porto_fgpace::done(is_kept, Instant::now());
                            break;
                        }
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        if !registered {
                            // SAFETY: `fence` and `event` are valid handles; registered once per target.
                            if unsafe { fence.SetEventOnCompletion(target, event) }.is_err() {
                                break;
                            }
                            registered = true;
                        }
                        let ms = u32::try_from(left.as_millis()).unwrap_or(200).max(1);
                        // SAFETY: `event` is a valid Win32 event handle owned by this thread.
                        unsafe {
                            windows::Win32::System::Threading::WaitForSingleObject(event, ms);
                        }
                    }
                }
            });
        tx
    });
    // Deliberate back-pressure: dropping a completion sample when the channel is full keeps the
    // present thread non-blocking and simply leaves `adj_ms` unchanged for that window.
    let _ = tx.try_send((SendFence(fence.clone()), value, kept));
}
