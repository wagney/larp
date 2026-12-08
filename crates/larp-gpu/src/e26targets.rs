//! E26's census of the title's targets (with `LARP_E26_DUMP`; off by default,
//! moesuito-dev/porto#691): every texture the title creates with a render
//! target, depth or unordered-access flag, counted by its description, so the
//! Series S profile's targets can be set against the Series X one's.
//!
//! Read-only: the creation calls note the description they were given and go
//! on unchanged. Off, each creation does one `OnceLock` read.
//!
//! [`census`] gives one line per distinct description, the most created
//! first; `larp-hle`'s E26 dump writes it into its frame record.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// The switch (shared with the settings dump in `larp-hle`).
const SWITCH: &str = "LARP_E26_DUMP";

const RENDER_TARGET: u32 = 0x1;
const DEPTH_STENCIL: u32 = 0x2;
const UNORDERED_ACCESS: u32 = 0x4;
const BUFFER: u32 = 1;

/// A texture's description, as counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Target {
    pub dimension: u32,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mips: u16,
    pub format: u32,
    pub samples: u32,
    /// Render target, depth and unordered-access flags only.
    pub flags: u32,
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(SWITCH).is_ok_and(|v| !matches!(v.trim(), "" | "0")))
}

static SEEN: Mutex<Option<HashMap<Target, u32>>> = Mutex::new(None);

/// The title asks for a resource of this description.
pub(crate) fn note(t: Target) {
    if !on() || t.dimension == BUFFER {
        return;
    }
    let flags = t.flags & (RENDER_TARGET | DEPTH_STENCIL | UNORDERED_ACCESS);
    if flags == 0 {
        return;
    }
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    *seen
        .get_or_insert_with(HashMap::new)
        .entry(Target { flags, ..t })
        .or_insert(0) += 1;
}

fn flags_text(flags: u32) -> String {
    let mut out = String::new();
    for (bit, name) in [
        (RENDER_TARGET, "rt"),
        (DEPTH_STENCIL, "ds"),
        (UNORDERED_ACCESS, "uav"),
    ] {
        if flags & bit != 0 {
            if !out.is_empty() {
                out.push('+');
            }
            out.push_str(name);
        }
    }
    out
}

/// The targets created so far: a header line, then one line per
/// description (`width height depth_or_array mips format samples flags
/// count`), the most created first, then the largest.
pub fn census() -> String {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows: Vec<(Target, u32)> = seen.iter().flatten().map(|(t, n)| (*t, *n)).collect();
    drop(seen);
    rows.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then(b.0.width.cmp(&a.0.width))
            .then(a.0.cmp(&b.0))
    });
    let created = rows.iter().map(|r| u64::from(r.1)).sum::<u64>();
    let mut out = format!(
        "## targets: {} descriptions, {created} created; width height depth_or_array mips format samples flags count\n",
        rows.len()
    );
    for (t, n) in rows {
        out.push_str(&format!(
            "{} {} {} {} {} {} {} {n}\n",
            t.width,
            t.height,
            t.depth_or_array,
            t.mips,
            t.format,
            t.samples,
            flags_text(t.flags)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_read_as_names() {
        assert_eq!(flags_text(RENDER_TARGET), "rt");
        assert_eq!(flags_text(DEPTH_STENCIL | UNORDERED_ACCESS), "ds+uav");
        assert_eq!(flags_text(0), "");
    }

    #[test]
    fn the_census_starts_with_its_header() {
        assert!(census().starts_with("## targets: "));
    }
}
