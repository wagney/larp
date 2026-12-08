//! E26's dump (`LARP_E26_DUMP`, off by default; moesuito-dev/porto#691):
//! the title's settings block as the title applies it, so the Series S
//! profile can be diffed against the Series X one, field by field.
//!
//! Read-only. It changes no value and hooks nothing new: it is called from
//! larp's own `frame_settings_mgr_apply` hook (`apps/larp`, `settings_applied`),
//! after the function it wraps has returned, on the same thread and with the
//! same block, which the title has just made current.
//!
//! A record is appended at each apply, at [`AT_FRAME`] render frames after
//! the first apply (on the street in M26's runs), and after each of the
//! first [`RESETS`] frame resets, [`DUMPS`] records at most. The block of
//! the frame and reset records is the one the last apply made current.
//! Each record has:
//! - a header: the record's number, what it was taken at (`apply`, `frame`,
//!   `reset`), the console larp tells the title, the
//!   wall time of the apply (unix ms), to place it against the run's log;
//! - every field of larp's table that lives in the block
//!   (`larp_game::settings::SETTINGS`, `Target::Field` and
//!   `Target::OutputSize`), by key, with its offset, kind, value and the
//!   `When` the table gives it;
//! - the whole block, [`BLOCK_SIZE`] bytes, as 32-bit words, eight per line,
//!   so the bytes between and around the named fields can be diffed too;
//! - in the `frame` record only, the census of the textures the title has
//!   created with a target flag (`larp_gpu::e26targets`), by description.
//!
//! The file: `1` writes `e26-settings.txt` in the working directory, any
//! other value except `0` and empty is the path. It is appended to, so a
//! Series S run and a Series X run can share it or not. The words name no
//! field of the title's; what they are stays in porto-re.
//!
//! Off, the hook does one `OnceLock` read per apply and the log says once
//! that nothing is dumped.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use larp_game::settings::{BLOCK_SIZE, Kind, SETTINGS, Target, When};

/// The switch.
pub const SWITCH: &str = "LARP_E26_DUMP";

/// The applies dumped, from the first: the boot's, the menu's, the world's
/// and the first frame reset's fit in this, a run that keeps changing
/// settings does not fill the file.
pub const DUMPS: u32 = 12;

/// The render frame, counted from the first after the first apply, at
/// which the block is dumped again. Machine B, M26's street: about 56
/// render frames a second from boot, the scene at about 51 s and the
/// measured window from about 75 s; 1,800 frames fell in the load, 4,800
/// (about 86 s) falls in the window.
pub const AT_FRAME: u32 = 4800;

/// The frame resets after which the block is dumped again, from the first.
pub const RESETS: u32 = 2;

static SAID: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU32 = AtomicU32::new(0);
/// The block the last apply made current (0 before the first apply).
static BLOCK: AtomicUsize = AtomicUsize::new(0);
static FRAMES: AtomicU32 = AtomicU32::new(0);
static RESET_SEEN: AtomicU32 = AtomicU32::new(0);

/// Where the dump goes, or `None` when the switch is off.
fn target_of(value: Option<&str>) -> Option<PathBuf> {
    match value.map(str::trim) {
        None | Some("" | "0") => None,
        Some("1") => Some(PathBuf::from("e26-settings.txt")),
        Some(path) => Some(PathBuf::from(path)),
    }
}

fn target() -> Option<&'static PathBuf> {
    static TARGET: OnceLock<Option<PathBuf>> = OnceLock::new();
    TARGET
        .get_or_init(|| target_of(std::env::var(SWITCH).ok().as_deref()))
        .as_ref()
}

/// The title has applied `block`. Dumps it while the switch is on and
/// fewer than [`DUMPS`] records are written.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// readable on this thread for the call.
pub unsafe fn applied(block: *const u8) {
    let path = target();
    if !SAID.swap(true, Ordering::Relaxed) {
        match path {
            Some(p) => tracing::info!(
                file = %p.display(),
                "E26 dump: on ({SWITCH}): the settings block at each apply, at frame {AT_FRAME} and after the first {RESETS} frame resets, {DUMPS} records at most; read-only"
            ),
            None => tracing::info!("E26 dump: off ({SWITCH} not set); nothing is dumped"),
        }
    }
    let Some(path) = path else { return };
    if block.is_null() {
        return;
    }
    BLOCK.store(block as usize, Ordering::Relaxed);
    // SAFETY: the caller's block.
    unsafe { dump(path, block, "apply") };
}

/// A render frame begins (larp's `frame_post_frame_token` hook). At
/// [`AT_FRAME`] frames after the first apply, the current block again.
pub fn frame_begins() {
    let Some(path) = target() else { return };
    let block = BLOCK.load(Ordering::Relaxed);
    if block == 0 || FRAMES.fetch_add(1, Ordering::Relaxed) + 1 != AT_FRAME {
        return;
    }
    // SAFETY: the block the title made current at its last apply; the
    // title keeps it as its settings for the run and reads it every frame.
    unsafe { dump(path, block as *const u8, "frame") };
}

/// A frame reset runs its callbacks (larp's `frame_reset_cb_output_render_size`
/// hook, when larp has installed it): the reset's block is committed by then.
/// The current block again, for the first [`RESETS`] resets.
pub fn reset() {
    let Some(path) = target() else { return };
    let block = BLOCK.load(Ordering::Relaxed);
    if block == 0 || RESET_SEEN.fetch_add(1, Ordering::Relaxed) >= RESETS {
        return;
    }
    // SAFETY: as in `frame_begins`.
    unsafe { dump(path, block as *const u8, "reset") };
}

/// Appends one record of `block`, while fewer than [`DUMPS`] are written.
///
/// # Safety
/// `block` must be readable for [`BLOCK_SIZE`] bytes.
unsafe fn dump(path: &std::path::Path, block: *const u8, at: &str) {
    let n = DONE.fetch_add(1, Ordering::Relaxed);
    if n >= DUMPS {
        if n == DUMPS {
            tracing::info!(
                "E26 dump: {DUMPS} records written; this {at} record and any later one are skipped (said once)"
            );
        }
        return;
    }
    let mut copy = [0u8; BLOCK_SIZE];
    // SAFETY: by the caller, BLOCK_SIZE bytes; copied once, then only the
    // copy is read.
    unsafe { std::ptr::copy_nonoverlapping(block, copy.as_mut_ptr(), BLOCK_SIZE) };
    let mut text = record(n + 1, at, &copy);
    if at == "frame" {
        // The targets the title has created so far, by description.
        text.push_str(&larp_gpu::e26targets::census());
        text.push('\n');
    }
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()));
    match written {
        Ok(()) => tracing::info!(
            "E26 dump: record {} ({at}) written to {}",
            n + 1,
            path.display()
        ),
        Err(e) => tracing::warn!(file = %path.display(), "E26 dump: not written: {e}"),
    }
}

fn value(block: &[u8; BLOCK_SIZE], at: usize, kind: Kind) -> String {
    let word = |at: usize| block.get(at..at + 4).map(|b| [b[0], b[1], b[2], b[3]]);
    match kind {
        Kind::Bool => block.get(at).map_or("?".into(), |b| b.to_string()),
        Kind::U32 => word(at).map_or("?".into(), |b| u32::from_le_bytes(b).to_string()),
        Kind::I32 => word(at).map_or("?".into(), |b| i32::from_le_bytes(b).to_string()),
        Kind::F32 => word(at).map_or("?".into(), |b| format!("{}", f32::from_le_bytes(b))),
    }
}

fn when(w: When) -> String {
    match w {
        When::Now => "now".into(),
        When::Reset => "reset".into(),
        When::Start(why) => format!("start ({why})"),
    }
}

/// One record: header, named fields, whole block.
fn record(n: u32, at: &str, block: &[u8; BLOCK_SIZE]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# E26 record {n} at={at} console={} unix_ms={}",
        larp_gpu::console::current().name(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis())
    );
    let _ = writeln!(out, "## fields: key offset kind value when");
    for s in SETTINGS {
        match s.target {
            Target::Field { at, kind } => {
                let _ = writeln!(
                    out,
                    "{} +0x{at:03x} {kind:?} {} {}",
                    s.key,
                    value(block, at, kind),
                    when(s.when)
                );
            }
            Target::OutputSize {
                width_at,
                height_at,
            } => {
                for (part, at) in [("width", width_at), ("height", height_at)] {
                    let _ = writeln!(
                        out,
                        "{}.{part} +0x{at:03x} U32 {} {}",
                        s.key,
                        value(block, at, Kind::U32),
                        when(s.when)
                    );
                }
            }
            _ => {}
        }
    }
    let _ = writeln!(
        out,
        "## words: offset then eight 32-bit words, little-endian"
    );
    for (row, chunk) in block.chunks(32).enumerate() {
        let _ = write!(out, "+0x{:03x}", row * 32);
        for w in chunk.chunks(4) {
            let mut b = [0u8; 4];
            b[..w.len()].copy_from_slice(w);
            let _ = write!(out, " {:08x}", u32::from_le_bytes(b));
        }
        out.push('\n');
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_value_turns_it_on() {
        assert_eq!(target_of(None), None);
        assert_eq!(target_of(Some("")), None);
        assert_eq!(target_of(Some(" 0 ")), None);
        assert_eq!(
            target_of(Some("1")),
            Some(PathBuf::from("e26-settings.txt"))
        );
        assert_eq!(target_of(Some("x/y.txt")), Some(PathBuf::from("x/y.txt")));
    }

    #[test]
    fn a_record_names_every_block_field_and_every_word() {
        let mut block = [0u8; BLOCK_SIZE];
        for (i, b) in block.iter_mut().enumerate() {
            *b = i as u8;
        }
        let text = record(1, "apply", &block);
        let fields = SETTINGS
            .iter()
            .map(|s| match s.target {
                Target::Field { .. } => 1,
                Target::OutputSize { .. } => 2,
                _ => 0,
            })
            .sum::<usize>();
        let named = text
            .lines()
            .skip_while(|l| !l.starts_with("## fields"))
            .skip(1)
            .take_while(|l| !l.starts_with("## words"))
            .count();
        assert_eq!(named, fields);
        let words = text
            .lines()
            .skip_while(|l| !l.starts_with("## words"))
            .skip(1)
            .take_while(|l| !l.is_empty())
            .map(|l| l.split(' ').count() - 1)
            .sum::<usize>();
        assert_eq!(words, BLOCK_SIZE.div_ceil(4));
    }
}
