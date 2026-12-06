//! Native resources (layer 3, plan step N4): which resource owns a game address, when a
//! resource is born and released, and when it may be freed. Each module is one piece, with
//! one owner.

#![forbid(unsafe_code)]

pub mod address_map;
pub mod destruction;
pub mod formats;
pub mod lookup;
pub mod neutraliser;
pub mod registry;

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
