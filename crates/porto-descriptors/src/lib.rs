//! Native descriptors (layer 3, plan step N5): descriptors made once per record, slots never
//! reused while the card may read them, and a sampler table and a binding layout that come
//! out the same in every process. Each module is one piece, with one owner.

#![forbid(unsafe_code)]

pub mod binding_layout;
pub mod record_store;
pub mod slot_ring;
pub mod static_samplers;
pub mod tables;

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
