//! The joins (layer 3, plan steps N4 to N9): the other `porto-*` crates working together. It
//! depends on all of them, and none depends on it. Each module is one piece, with one owner.

#![forbid(unsafe_code)]

pub mod barriers;
pub mod calls;
pub mod completion;
pub mod draw;
pub mod lifecycle;
pub mod list_edges;
pub mod resources;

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
