//! Frames without the game (plan steps N3b and N6): the file that holds a frame, and a
//! made-up street frame. Each module is one piece, with one owner.

#![forbid(unsafe_code)]

pub mod format;
pub mod street;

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
