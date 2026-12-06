//! The hybrid mode (layer 2, plan step N3): each command list belongs to the native backend
//! or to the fallback, never to both. No graphics API type enters this crate (porto ADR
//! 0037). Each module is one piece, with one owner.

#![forbid(unsafe_code)]

pub mod eligibility;
pub mod handover;
pub mod router;
pub mod session;
pub mod state_summary;

#[cfg(test)]
mod tests {
    /// A file that `lib.rs` does not declare is never compiled, and its tests never run.
    #[test]
    fn every_source_file_is_declared() {
        let lib = include_str!("lib.rs");
        for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
            let file = entry.unwrap().file_name().into_string().unwrap();
            let module = file.trim_end_matches(".rs");
            let declared = lib.lines().any(|line| line == format!("pub mod {module};"));
            assert!(
                declared || module == "lib",
                "lib.rs does not declare {file}"
            );
        }
    }
}
