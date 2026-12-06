//! V20's memory probe switch: lets `hostmem`'s per-pool memory line print on a
//! measured run without needing `DEBUG` in the log level, for choosing the
//! profile that fits 8 GB (ADR 0050).
//!
//! Behind `LARP_V20_STATS=1`, off by default. Off, [`on`] is `false` and
//! `hostmem::second` keeps its own gate: the line prints only under
//! `tracing::enabled!(DEBUG)`, exactly as before. On, `second` runs at its
//! own cadence and the line prints at INFO (a release build caps the
//! subscriber at INFO, so a `debug!` would be built and dropped); the per-pool
//! figures and the class split come from `hostmem` and `cardmem`, which
//! already accrue and print them — this module only opens the gate.

use std::ffi::OsStr;
use std::sync::OnceLock;

/// The switch that turns the probe on.
pub const SWITCH: &str = "LARP_V20_STATS";

/// Whether the probe is on.
#[inline]
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var_os(SWITCH).as_deref()))
}

fn switch_is_on(value: Option<&OsStr>) -> bool {
    value.and_then(|v| v.to_str()) == Some("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_is_on_only_for_one() {
        assert!(!switch_is_on(None));
        assert!(!switch_is_on(Some(OsStr::new("0"))));
        assert!(!switch_is_on(Some(OsStr::new("on"))));
        assert!(!switch_is_on(Some(OsStr::new(""))));
        assert!(switch_is_on(Some(OsStr::new("1"))));
    }
}
