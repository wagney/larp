//! The engine model (layer 2, plan step N2): the game's render state, decoded from the
//! bytes of its contexts into our own types. No graphics API type enters this crate
//! (porto ADR 0037). Each module is one piece, with one owner.

#![forbid(unsafe_code)]

pub mod barrier_records;
pub mod compute_state;
pub mod dirty;
pub mod flush_snapshot;
pub mod flush_writes;
pub mod input_assembly;
pub mod output_state;
pub mod pipeline_state;
pub mod reader;
pub mod render_targets;
pub mod resource_object;
pub mod root_bindings;
pub mod viewport_scissor;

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
