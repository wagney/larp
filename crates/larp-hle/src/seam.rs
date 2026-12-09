//! V35 skip-capable seam dispatcher (T2 of ADR 0055; moesuito-dev/porto#716).
//!
//! Single patch per `list-wrapper` entry (Rule 10): when
//! `LARP_V35_DISPATCHER=1`, E25's and E28's probes register as consumers here
//! instead of installing their own entry hooks (`e25_hook::install` stands
//! down). A wrapper with zero registered consumers is never patched.
//!
//! Every call checks the thread-local owner token (`larp_gpu::v35::owner_held`)
//! first: when V21c's or V21d's call-site hook holds the token around its call
//! to the original wrapper, the dispatcher immediately passes the call through
//! to the trampoline without invoking any consumer.

use std::sync::atomic::{AtomicUsize, Ordering};

use larp_gpu::e25::{self, WRAPPERS};
use larp_gpu::e28;
use larp_gpu::e29;
use larp_gpu::v35;
use larp_loader::callhook::{self, Regs};

use crate::e25_hook;

/// Maximum consumers registered on a single wrapper entry.
pub const MAX_CONSUMERS: usize = 4;

/// Decision returned by a seam consumer on wrapper entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Continue to remaining consumers and then run the original wrapper.
    Continue,
    /// Skip the original wrapper and return `u64` directly to the caller (`rax`).
    Skip(u64),
}

/// Consumer callback invoked by the seam dispatcher with `(wrapper_index, regs)`.
pub type Consumer = fn(usize, &mut Regs) -> Action;

#[derive(Clone, Copy)]
struct SlotTable {
    len: usize,
    fns: [Option<Consumer>; MAX_CONSUMERS],
}

impl SlotTable {
    const EMPTY: Self = Self {
        len: 0,
        fns: [None; MAX_CONSUMERS],
    };
}

/// Per-wrapper registered consumer tables, populated once at load before any
/// title thread runs.
static mut CONSUMERS: [SlotTable; 16] = [SlotTable::EMPTY; 16];

/// Return stub address for V35's real wrapper-body nesting depth tracker.
static V35_AFTER_STUB: AtomicUsize = AtomicUsize::new(0);

/// Return stub address for E28's sampled entry-to-return timing (0 when off).
static E28_AFTER_STUB: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn v35_after(_rax: u64, slot: *mut u64) {
    // SAFETY: `callhook::after_stub` passes a valid writable return-address slot.
    unsafe { *slot = v35::on_wrapper_return() };
}

unsafe extern "C" fn e28_after(_rax: u64, slot: *mut u64) {
    // SAFETY: `callhook::after_stub` passes a valid writable return-address slot.
    unsafe { *slot = e28::on_wrapper_return() };
}

fn ensure_v35_after_stub() -> usize {
    let cur = V35_AFTER_STUB.load(Ordering::Acquire);
    if cur != 0 {
        return cur;
    }
    match callhook::after_stub(v35_after) {
        Ok(stub) => {
            V35_AFTER_STUB.store(stub, Ordering::Release);
            stub
        }
        Err(e) => {
            tracing::warn!(error = %e, "V35 seam: return stub not created; nesting depth disabled");
            0
        }
    }
}

fn e25_consumer(wrapper: usize, _regs: &mut Regs) -> Action {
    e25::note_wrapper(wrapper);
    Action::Continue
}

fn e28_consumer(wrapper: usize, regs: &mut Regs) -> Action {
    let stub = E28_AFTER_STUB.load(Ordering::Acquire);
    if stub != 0
        && let Some(next) = e28::on_wrapper_enter(wrapper, regs.ret, stub)
    {
        regs.ret = next;
    }
    Action::Continue
}

fn e29_consumer(wrapper: usize, regs: &mut Regs) -> Action {
    // SAFETY: `callhook::hook_entry_dispatch` passes saved wrapper-entry registers
    // with `rcx` holding the live recording context on the calling thread.
    unsafe { e29::on_wrapper_enter(wrapper, regs.rcx, regs.rdx, regs.r8, regs.r9) };
    Action::Continue
}

/// Registers `consumer` on `wrapper` (`0..16`) before title threads start.
///
/// # Safety
/// Must be called single-threaded during pre-launch hook installation.
pub unsafe fn register_consumer(wrapper: usize, consumer: Consumer) -> bool {
    if wrapper >= 16 {
        return false;
    }
    // SAFETY: single-threaded pre-launch initialization.
    let slot = unsafe { &mut CONSUMERS[wrapper] };
    if slot.len >= MAX_CONSUMERS {
        return false;
    }
    slot.fns[slot.len] = Some(consumer);
    slot.len += 1;
    true
}

/// Returns how many consumers are currently registered on `wrapper`.
///
/// # Safety
/// Must be called after registration finishes or single-threaded during init.
pub unsafe fn consumer_count(wrapper: usize) -> usize {
    if wrapper >= 16 {
        return 0;
    }
    // SAFETY: immutable after `install` completes.
    unsafe { CONSUMERS[wrapper].len }
}

/// Pure arm/skip decision used by [`install`]: returns only the wrapper indices
/// that have at least one registered consumer.
pub fn wrappers_to_patch(counts: &[usize; 16]) -> Vec<usize> {
    counts
        .iter()
        .enumerate()
        .filter_map(|(i, &n)| (n > 0).then_some(i))
        .collect()
}

unsafe extern "C" fn dispatch<const I: usize>(regs: *mut Regs) -> u8 {
    if v35::owner_held() {
        v35::note_owner_bypass(I);
        return 0;
    }

    let sample = v35::should_sample_cost();
    let t0 = if sample { v35::rdtsc() } else { 0 };
    let nested = v35::enter_wrapper();

    // SAFETY: `callhook::hook_entry_dispatch` passes a valid mutable `Regs`
    // pointer, and `CONSUMERS[I]` is read-only after pre-launch `install`.
    let r = unsafe { &mut *regs };
    let slot = unsafe { &CONSUMERS[I] };

    let tc0 = if sample { v35::rdtsc() } else { 0 };
    let mut skipped = false;
    for func in slot.fns.iter().take(slot.len).flatten() {
        if let Action::Skip(retval) = func(I, r) {
            r.rax = retval;
            skipped = true;
            break;
        }
    }
    let tc1 = if sample { v35::rdtsc() } else { 0 };

    if skipped {
        v35::leave_wrapper();
    } else {
        let stub = V35_AFTER_STUB.load(Ordering::Acquire);
        if stub != 0 {
            // LIFO composes cleanly with E28's return stub: if E28 already
            // replaced `r.ret`, we save E28's stub and return to it after
            // decrementing `WRAPPER_DEPTH` on real wrapper return.
            v35::push_return(r.ret);
            r.ret = stub as u64;
        } else {
            v35::leave_wrapper();
        }
    }

    v35::note_call(I, nested, skipped);
    if sample {
        let total = v35::rdtsc().saturating_sub(t0);
        let consumer = tc1.saturating_sub(tc0);
        v35::note_cost_sample(I, total.saturating_sub(consumer), consumer);
    }
    u8::from(skipped)
}

const DISPATCH: [callhook::Dispatch; 16] = [
    dispatch::<0>,
    dispatch::<1>,
    dispatch::<2>,
    dispatch::<3>,
    dispatch::<4>,
    dispatch::<5>,
    dispatch::<6>,
    dispatch::<7>,
    dispatch::<8>,
    dispatch::<9>,
    dispatch::<10>,
    dispatch::<11>,
    dispatch::<12>,
    dispatch::<13>,
    dispatch::<14>,
    dispatch::<15>,
];

/// Installs the V35 skip-capable seam dispatcher when `LARP_V35_DISPATCHER=1`.
///
/// Registers E25 and E28 consumers (when their switches are on) and patches
/// **only** wrappers returned by [`wrappers_to_patch`] (those with at least one
/// consumer) after verifying each wrapper's 32-byte entry BLAKE3 hash against
/// reference build 1.0.2.1.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    if !v35::announce() {
        return;
    }

    let _ = ensure_v35_after_stub();

    let e25_on = e25::on();
    let e28_on = e28::announce();
    let e29_on = e29::announce();
    if e28_on {
        match callhook::after_stub(e28_after) {
            Ok(stub) => E28_AFTER_STUB.store(stub, Ordering::Release),
            Err(e) => {
                tracing::warn!(error = %e, "V35 seam: E28 return stub not created; timing disabled")
            }
        }
    }

    for i in 0..WRAPPERS.len() {
        if e25_on {
            // SAFETY: single-threaded pre-launch init.
            unsafe { register_consumer(i, e25_consumer) };
        }
        if e29_on {
            // SAFETY: single-threaded pre-launch init.
            unsafe { register_consumer(i, e29_consumer) };
        }
        if e28_on {
            // SAFETY: single-threaded pre-launch init.
            unsafe { register_consumer(i, e28_consumer) };
        }
    }

    let mut counts = [0usize; 16];
    for i in 0..WRAPPERS.len() {
        // SAFETY: single-threaded pre-launch init.
        counts[i] = unsafe { consumer_count(i) };
    }
    let to_patch = wrappers_to_patch(&counts);
    let skipped_unconsumed = WRAPPERS.len().saturating_sub(to_patch.len());

    let mut armed = 0usize;
    for i in to_patch {
        let (name, _) = WRAPPERS[i];
        let Some((rva, len, hex)) = e25_hook::place_of(name) else {
            tracing::warn!(name, "V35 seam: wrapper not in place table; unarmed");
            continue;
        };
        let entry = base + rva as usize;
        // SAFETY: mapped title image; only the 32-byte hash is compared.
        let window = unsafe { std::slice::from_raw_parts(entry as *const u8, len as usize) };
        if blake3::hash(window).to_hex().as_str() != hex {
            tracing::warn!(
                name,
                "V35 seam: entry bytes are not the reference build's; unarmed"
            );
            continue;
        }
        let Some(n) = e25_hook::prologue_len(name) else {
            continue;
        };
        let prologue = window[..n].to_vec();
        // SAFETY: single-threaded pre-launch init; prologue matches reference build.
        match unsafe { callhook::hook_entry_dispatch(entry, &prologue, DISPATCH[i]) } {
            Ok(()) => {
                if e25_on {
                    e25::wrapper_armed(i);
                }
                armed += 1;
            }
            Err(e) => tracing::warn!(name, error = %e, "V35 seam: dispatcher not placed"),
        }
    }
    v35::set_armed_count(armed);
    tracing::info!(
        armed,
        skipped_unconsumed,
        of = WRAPPERS.len(),
        e25_on,
        e28_on,
        e29_on,
        "V35 seam: skip-capable wrapper dispatchers placed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    /// Allocates a tiny executable wrapper-like x86-64 function with a 6-byte
    /// register-push prologue (identical shape to the title's 6-byte prologues):
    ///   push rbx (53), push rbp (55), push rsi (56), push rdi (57), push r12 (41 54) -> 6 bytes
    ///   inc qword ptr [rcx] (48 FF 01)
    ///   mov rax, rdx (48 89 D0)
    ///   add rax, r8  (4C 01 C0)
    ///   pop r12 (41 5C), pop rdi (5F), pop rsi (5E), pop rbp (5D), pop rbx (5B), ret (C3)
    fn make_synthetic_wrapper() -> (*mut u8, Vec<u8>) {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
        };
        let code: Vec<u8> = vec![
            0x53, 0x55, 0x56, 0x57, 0x41, 0x54, // 6-byte push prologue
            0x48, 0xFF, 0x01, // inc qword ptr [rcx]
            0x48, 0x89, 0xD0, // mov rax, rdx
            0x4C, 0x01, 0xC0, // add rax, r8
            0x41, 0x5C, 0x5F, 0x5E, 0x5D, 0x5B, 0xC3, // epilogue + ret
        ];
        // SAFETY: allocates one fresh RWX page for the test function.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8
        };
        assert!(!page.is_null());
        // SAFETY: freshly allocated 4096-byte buffer.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len()) };
        (page, code[..6].to_vec())
    }

    /// Allocates a synthetic outer wrapper (6-byte push prologue) whose body
    /// invokes the function pointer passed in `r9` with `(rcx, rdx, r8)`,
    /// exercising real wrapper-inside-wrapper nesting across the return stub.
    fn make_nesting_wrapper() -> (*mut u8, Vec<u8>) {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
        };
        let code: Vec<u8> = vec![
            0x53, 0x55, 0x56, 0x57, 0x41, 0x54, // 6-byte push prologue (5 pushes = 40 B; +8 ret = 48 B)
            0x48, 0x83, 0xEC, 0x20, // sub rsp, 0x20 (shadow space, keeps 16B alignment)
            0x41, 0xFF, 0xD1, // call r9 (calls inner wrapper with rcx, rdx, r8)
            0x48, 0x83, 0xC4, 0x20, // add rsp, 0x20
            0x41, 0x5C, 0x5F, 0x5E, 0x5D, 0x5B, 0xC3, // epilogue + ret
        ];
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8
        };
        assert!(!page.is_null());
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len()) };
        (page, code[..6].to_vec())
    }

    type SynthFn = unsafe extern "C" fn(*mut u64, u64, u64) -> u64;
    type NestFn = unsafe extern "C" fn(*mut u64, u64, u64, usize) -> u64;

    static REAL_SKIP_MODE: AtomicBool = AtomicBool::new(false);
    static REAL_CONSUMER_CALLS: AtomicU64 = AtomicU64::new(0);

    fn real_test_consumer(_wrapper: usize, _regs: &mut Regs) -> Action {
        REAL_CONSUMER_CALLS.fetch_add(1, Ordering::Relaxed);
        if REAL_SKIP_MODE.load(Ordering::Relaxed) {
            Action::Skip(0xDEAD_BEEF)
        } else {
            Action::Continue
        }
    }

    fn noop_consumer(_wrapper: usize, _regs: &mut Regs) -> Action {
        Action::Continue
    }

    #[test]
    fn real_dispatcher_skip_passthrough_owner_token_and_nesting() {
        assert_ne!(ensure_v35_after_stub(), 0);

        // Register real test consumer on index 15 (inner) and 13 (outer).
        unsafe {
            register_consumer(15, real_test_consumer);
            register_consumer(13, noop_consumer);
        }

        let (inner_page, inner_pro) = make_synthetic_wrapper();
        let (outer_page, outer_pro) = make_nesting_wrapper();
        let inner_entry = inner_page as usize;
        let outer_entry = outer_page as usize;
        let inner_fn: SynthFn = unsafe { std::mem::transmute(inner_entry) };
        let outer_fn: NestFn = unsafe { std::mem::transmute(outer_entry) };

        // 1. Unpatched baseline.
        let mut orig_calls = 0u64;
        assert_eq!(unsafe { inner_fn(&mut orig_calls, 10, 32) }, 42);
        assert_eq!(orig_calls, 1);

        // 2. Patch with the REAL `DISPATCH[15]` and `DISPATCH[13]`.
        unsafe {
            callhook::hook_entry_dispatch(inner_entry, &inner_pro, DISPATCH[15])
                .expect("hook inner");
            callhook::hook_entry_dispatch(outer_entry, &outer_pro, DISPATCH[13])
                .expect("hook outer");
        }

        // 3. Pass-through through real `dispatch::<15>`.
        REAL_SKIP_MODE.store(false, Ordering::Relaxed);
        REAL_CONSUMER_CALLS.store(0, Ordering::Relaxed);
        assert_eq!(unsafe { inner_fn(&mut orig_calls, 20, 22) }, 42);
        assert_eq!(orig_calls, 2);
        assert_eq!(REAL_CONSUMER_CALLS.load(Ordering::Relaxed), 1);

        // 4. Skip through real `dispatch::<15>`: original must NOT run.
        REAL_SKIP_MODE.store(true, Ordering::Relaxed);
        assert_eq!(unsafe { inner_fn(&mut orig_calls, 100, 200) }, 0xDEAD_BEEF);
        assert_eq!(orig_calls, 2);
        assert_eq!(REAL_CONSUMER_CALLS.load(Ordering::Relaxed), 2);

        // 5. Owner token held (simulating V21c's time arm: `site_enter` + `acquire_owner`):
        //    real `dispatch::<15>` must bypass the consumer and run original.
        {
            larp_gpu::v21c::site_enter();
            let _owner = v35::acquire_owner();
            assert_eq!(unsafe { inner_fn(&mut orig_calls, 7, 8) }, 15);
            larp_gpu::v21c::site_leave();
            assert_eq!(orig_calls, 3);
            assert_eq!(
                REAL_CONSUMER_CALLS.load(Ordering::Relaxed),
                2,
                "real dispatch::<15> must not invoke consumer while owner token is held"
            );
        }

        // 6. Real wrapper nesting: outer wrapper's body calls inner wrapper while
        //    outer is still open on the stack -> inner must record `nested == 1`.
        REAL_SKIP_MODE.store(false, Ordering::Relaxed);
        let _ = v35::take_nested_count(15);
        assert_eq!(unsafe { outer_fn(&mut orig_calls, 11, 12, inner_entry) }, 23);
        assert_eq!(orig_calls, 4);
        assert_eq!(
            v35::take_nested_count(15),
            1,
            "nested call from outer wrapper body into inner wrapper must be counted"
        );
    }

    #[test]
    fn unconsumed_wrapper_is_not_patched() {
        assert!(wrappers_to_patch(&[0; 16]).is_empty());
        let mut counts = [0usize; 16];
        counts[3] = 1;
        counts[10] = 2;
        let to_patch = wrappers_to_patch(&counts);
        assert_eq!(to_patch, vec![3, 10]);
        for (i, &c) in counts.iter().enumerate() {
            if c == 0 {
                assert!(!to_patch.contains(&i));
            }
        }
    }

    /// Synthetic micro-benchmark required by V35 Scope #5b, running through the
    /// REAL `DISPATCH[14]` with a registered no-op consumer (single-thread warm,
    /// cold/`clflush`, and 4-thread parallel contention check).
    /// Run with: `cargo test -p larp-hle v35_microbench --release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn v35_microbench() {
        let cal = v35::calibrate_tsc();
        println!(
            "V35 microbench calibration: tsc_per_ns={:.3} empty_median_ns={:.2} empty_spread_ns={:.2} resolved={}",
            cal.tsc_per_ns,
            cal.empty_median_ns,
            cal.empty_spread_ns,
            cal.resolved()
        );

        assert_ne!(ensure_v35_after_stub(), 0);
        unsafe { register_consumer(14, noop_consumer) };

        let (unpatched_page, _) = make_synthetic_wrapper();
        let (patched_page, prologue) = make_synthetic_wrapper();
        unsafe { callhook::hook_entry_dispatch(patched_page as usize, &prologue, DISPATCH[14]) }
            .expect("hook_entry_dispatch");

        let unpatched_fn: SynthFn = unsafe { std::mem::transmute(unpatched_page as usize) };
        let patched_fn: SynthFn = unsafe { std::mem::transmute(patched_page as usize) };

        let run_case = |label: &str, f: SynthFn, flush_addr: Option<*const u8>, hold_owner: bool| {
            let mut sink = 0u64;
            for _ in 0..10_000 {
                let _ = unsafe { f(&mut sink, 1, 2) };
            }
            let iters: usize = if flush_addr.is_some() { 50_000 } else { 500_000 };
            let _guard = if hold_owner {
                Some(v35::acquire_owner())
            } else {
                None
            };
            let t0 = v35::rdtsc();
            for i in 0..iters {
                if let Some(ptr) = flush_addr {
                    #[cfg(target_arch = "x86_64")]
                    // SAFETY: `ptr` is a valid code page address.
                    unsafe {
                        std::arch::x86_64::_mm_clflush(ptr);
                        std::arch::x86_64::_mm_mfence();
                    }
                }
                let _ = std::hint::black_box(unsafe { f(&mut sink, i as u64, 1) });
            }
            let ticks = v35::rdtsc().saturating_sub(t0);
            let ns_per_call = cal.ticks_to_ns(ticks) / iters as f64;
            println!("| {label:<36} | {iters:>7} | {ns_per_call:>8.2} ns/call |");
        };

        println!("| Case                                 |   Iters |     Cost         |");
        println!("|---|---:|---:|");
        run_case("unpatched (warm)", unpatched_fn, None, false);
        run_case("real DISPATCH + 1 noop (warm)", patched_fn, None, false);
        run_case("real DISPATCH + owner token (warm)", patched_fn, None, true);
        run_case("unpatched (cold/clflush)", unpatched_fn, Some(unpatched_page), false);
        run_case("real DISPATCH + 1 noop (cold)", patched_fn, Some(patched_page), false);
        run_case("real DISPATCH + owner token (cold)", patched_fn, Some(patched_page), true);

        // 4-thread parallel run to verify TLS batching eliminates cross-core contention.
        let addr = patched_page as usize;
        let iters_per_thread = 250_000usize;
        let t0 = v35::rdtsc();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(move || {
                    let f: SynthFn = unsafe { std::mem::transmute(addr) };
                    let mut sink = 0u64;
                    for i in 0..iters_per_thread {
                        let _ = std::hint::black_box(unsafe { f(&mut sink, i as u64, 1) });
                    }
                });
            }
        });
        let ticks = v35::rdtsc().saturating_sub(t0);
        let ns_per_thread_call = cal.ticks_to_ns(ticks) / iters_per_thread as f64;
        println!(
            "| {:<36} | {:>7} | {:>8.2} ns/call |",
            "real DISPATCH + 1 noop (4T parallel)", iters_per_thread, ns_per_thread_call
        );
    }
}
