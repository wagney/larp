//! V27 (`LARP_V27_DISPLAY_PACED`): background graphics-queue fence watcher and
//! DXGI vblank-phase sampler for GPU-completion display spacing
//! (`porto_fgpace::done_vblank`).

use std::sync::mpsc::{self, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Fence;
use windows::Win32::Graphics::Dxgi::{DXGI_FRAME_STATISTICS, IDXGISwapChain, IDXGISwapChain3};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Maximum time the watcher thread waits on a single fence target before
/// dropping that sample and moving on (bounds watcher-thread stall on a stuck
/// or torn-down fence; an expired deadline simply skips `done_vblank` and
/// leaves `adj_ms` unchanged).
const WAIT_DEADLINE: Duration = Duration::from_millis(200);

struct SendFence(ID3D12Fence);

// SAFETY: D3D12 fences are free-threaded (`GetCompletedValue` / `SetEventOnCompletion`).
unsafe impl Send for SendFence {}

struct SendSwapChain(IDXGISwapChain);

// SAFETY: DXGI 1.1+ interfaces are thread-safe when synchronized externally or
// used for read-only queries (`IDXGISwapChain::GetFrameStatistics`, per DXGI
// multithreading docs; only `GetFrameStatistics` is called here).
unsafe impl Send for SendSwapChain {}

fn qpc_freq_hz() -> f64 {
    static FREQ: OnceLock<f64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f: i64 = 0;
        // SAFETY: `f` is a valid aligned pointer to an `i64`.
        unsafe { QueryPerformanceFrequency(&mut f) };
        if f > 0 { f as f64 } else { 10_000_000.0 }
    })
}

fn qpc_now() -> i64 {
    let mut c: i64 = 0;
    // SAFETY: `c` is a valid aligned pointer to an `i64`.
    unsafe { QueryPerformanceCounter(&mut c) };
    c
}

/// Tracks the display's hardware vblank anchor and refresh period on the QPC
/// clock from `IDXGISwapChain::GetFrameStatistics`.
///
/// Returns `None` (falling back to part 1's raw GPU-gap feedback) when:
/// - `GetFrameStatistics` fails or returns zeros (no silent stale extrapolation);
/// - the latest vblank anchor is older than `MAX_ANCHOR_AGE_REFRESHES` refreshes;
/// - the measured refresh period jitter exceeds `MAX_VRR_JITTER_MS` (indicative
///   of VRR / G-SYNC / FreeSync, where there is no fixed vblank grid).
struct VblankTracker {
    origin_qpc: i64,
    prev_sync: Option<(u32, i64)>,
    refresh_ms: Option<f64>,
    jitter_ms: f64,
    anchor_ms: Option<f64>,
}

const MAX_ANCHOR_AGE_REFRESHES: f64 = 16.0;
const MAX_VRR_JITTER_MS: f64 = 0.5;

impl VblankTracker {
    fn new() -> Self {
        Self {
            origin_qpc: qpc_now(),
            prev_sync: None,
            refresh_ms: None,
            jitter_ms: 0.0,
            anchor_ms: None,
        }
    }

    fn qpc_to_ms(&self, qpc: i64) -> f64 {
        (qpc.saturating_sub(self.origin_qpc) as f64) * 1000.0 / qpc_freq_hz()
    }

    fn sample(&mut self, swap_chain: &IDXGISwapChain) -> (f64, Option<porto_fgpace::VblankGrid>) {
        let now_ms = self.qpc_to_ms(qpc_now());
        let mut stats = DXGI_FRAME_STATISTICS::default();
        // SAFETY: `swap_chain` is a live DXGI swap chain and `stats` is a valid out-pointer.
        let ok = unsafe { swap_chain.GetFrameStatistics(&mut stats) }.is_ok()
            && stats.SyncQPCTime > 0
            && stats.SyncRefreshCount > 0;
        if !ok {
            // Do not extrapolate from a stale anchor after a failed/disjoint stats call.
            self.anchor_ms = None;
            return (now_ms, None);
        }
        let sync_ms = self.qpc_to_ms(stats.SyncQPCTime);
        self.anchor_ms = Some(sync_ms);
        if let Some((prev_count, prev_qpc)) = self.prev_sync {
            let d_count = stats.SyncRefreshCount.wrapping_sub(prev_count);
            let d_qpc = stats.SyncQPCTime.saturating_sub(prev_qpc);
            if d_count > 0 && d_count < 600 && d_qpc > 0 {
                let est_ms =
                    (d_qpc as f64) * 1000.0 / qpc_freq_hz() / f64::from(d_count);
                // Accept sane display refresh periods (30 Hz..500 Hz).
                if (2.0..=33.4).contains(&est_ms) {
                    self.refresh_ms = Some(match self.refresh_ms {
                        Some(old) => {
                            let dev = (est_ms - old).abs();
                            self.jitter_ms = self.jitter_ms * 0.8 + dev * 0.2;
                            old * 0.8 + est_ms * 0.2
                        }
                        None => est_ms,
                    });
                }
            }
        }
        self.prev_sync = Some((stats.SyncRefreshCount, stats.SyncQPCTime));
        let grid = match (self.anchor_ms, self.refresh_ms) {
            (Some(anchor_ms), Some(refresh_ms))
                if (now_ms - anchor_ms).abs() <= refresh_ms * MAX_ANCHOR_AGE_REFRESHES
                    && self.jitter_ms <= MAX_VRR_JITTER_MS =>
            {
                Some(porto_fgpace::VblankGrid {
                    anchor_ms,
                    refresh_ms,
                })
            }
            _ => None,
        };
        (now_ms, grid)
    }
}

/// Watches graphics-queue fence completion for a shown picture on a small
/// background thread and reports `(kept, Instant::now(), qpc_ms, vblank_grid)`
/// to `porto_fgpace::done_vblank`.
///
/// Completion is decided solely by `fence.GetCompletedValue() >= target`, never
/// by `WaitForSingleObject`'s return value: if a previous wait timed out, its
/// still-pending `SetEventOnCompletion` registration can wake a later wait early,
/// and checking `GetCompletedValue()` inside the deadline loop ensures a stale
/// wake simply loops instead of reporting the wrong completion time.
pub(crate) fn watch_done(
    fence: &ID3D12Fence,
    value: u64,
    kept: bool,
    swap_chain: &IDXGISwapChain3,
) {
    static TX: OnceLock<SyncSender<(SendFence, u64, bool, SendSwapChain)>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<(SendFence, u64, bool, SendSwapChain)>(16);
        let _ = std::thread::Builder::new()
            .name("v27-fg-done".into())
            .spawn(move || {
                // SAFETY: Win32 auto-reset event created once for the watcher thread's lifetime.
                let Ok(event) = (unsafe {
                    windows::Win32::System::Threading::CreateEventW(None, false, false, None)
                }) else {
                    return;
                };
                let mut tracker = VblankTracker::new();
                while let Ok((SendFence(fence), target, is_kept, SendSwapChain(sc))) = rx.recv() {
                    let deadline = Instant::now() + WAIT_DEADLINE;
                    let mut registered = false;
                    loop {
                        // SAFETY: `fence` is a live D3D12 fence; `GetCompletedValue` is thread-safe.
                        if unsafe { fence.GetCompletedValue() } >= target {
                            let (done_qpc_ms, grid) = tracker.sample(&sc);
                            porto_fgpace::done_vblank(
                                is_kept,
                                Instant::now(),
                                Some(done_qpc_ms),
                                grid,
                            );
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
    let sc: IDXGISwapChain = swap_chain.clone().into();
    // Deliberate back-pressure: dropping a completion sample when the 16-entry
    // channel is full keeps the present thread non-blocking and leaves `adj_ms`
    // unchanged until the queue drains (worst-case 16 × 200 ms if every fence
    // stalls; once fences resume completing, normal feedback resumes on the
    // next accepted pair).
    let _ = tx.try_send((SendFence(fence.clone()), value, kept, SendSwapChain(sc)));
}
