//! The test that two processes build the same sampler table and layout
//! (piece P10, part of N5; porto#478).
//!
//! ADR 0041 asks for the check across a process boundary, because the
//! table crosses one. The test binary runs itself as a child process, with
//! `P10_ROLE` saying what the child does:
//!
//! - `translate`: from a clean folder, meet the samplers and the pipelines
//!   in one order (`P10_ORDER`), persist the table, write every layout's
//!   bytes;
//! - `retranslate`: a third translation against the existing table, in yet
//!   another order: build the table and persist it, which must report the
//!   file unchanged (the one path that could write);
//! - `runtime`: load the table read-only, meet the pipelines in that order,
//!   write every layout's bytes to `P10_OUT`; with `P10_EXTRA=1` one
//!   pipeline also uses a sampler the table lacks, which is reported and
//!   makes no layout.
//!
//! The parent compares the children's files byte for byte.

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use porto_descriptors::binding_layout::{BindingLayout, LayoutError, Stage, StageBindings};
use porto_descriptors::static_samplers::{Persisted, SamplerState, SamplerTable};

const TABLE: &str = "samplers.bin";
const LAYOUTS: &str = "layouts.bin";

fn sampler(filter: u32, address: u32, max_lod: f32) -> SamplerState {
    SamplerState::new(filter, [address; 3], 0.0, 16, 0, 0, 0.0, max_lod)
}

/// A sampler no pipeline of the set uses.
fn absent() -> SamplerState {
    sampler(0x94, 2, 1.0)
}

/// The set: twelve pipelines over seven distinct samplers, some shared.
fn pipelines() -> Vec<Vec<StageBindings>> {
    let samplers = [
        sampler(0x55, 1, f32::MAX),
        sampler(0x15, 3, 0.0),
        sampler(0x55, 3, 4.0),
        sampler(0x00, 1, f32::MAX),
        sampler(0x01, 2, 8.0),
        sampler(0x54, 1, f32::MAX),
        sampler(0x80, 4, 0.0),
    ];
    (0..12u32)
        .map(|n| {
            let pick = |k: u32| samplers[((n * 3 + k) % 7) as usize];
            let pixel = StageBindings {
                stage: Stage::Pixel,
                user_data: Some((0, 8 + n % 3)),
                root_cbvs: vec![(0, 1), (1 + n % 2, 2)],
                root_srvs: vec![(3, 4)],
                root_uavs: vec![],
                samplers: vec![pick(1), pick(0), pick(1), pick(2)],
            };
            if n % 4 == 3 {
                let compute = StageBindings {
                    stage: Stage::Compute,
                    user_data: Some((0, 16)),
                    root_cbvs: vec![],
                    root_srvs: vec![(0, 1)],
                    root_uavs: vec![(1, 2), (2, 3)],
                    samplers: vec![pick(2)],
                };
                return vec![compute];
            }
            let vertex = StageBindings {
                stage: Stage::Vertex,
                user_data: Some((5, 4)),
                root_cbvs: vec![(0, 6)],
                root_srvs: vec![],
                root_uavs: vec![],
                samplers: vec![pick(3)],
            };
            vec![pixel, vertex]
        })
        .collect()
}

/// The pipelines in the order `order` names, each pipeline's stages
/// reordered with it. A stage's samplers are its registers, so they keep
/// their order; the table still meets them in another order, because the
/// pipelines and stages come in another order.
fn in_order(order: &str) -> Vec<(usize, Vec<StageBindings>)> {
    let mut list: Vec<(usize, Vec<StageBindings>)> = pipelines().into_iter().enumerate().collect();
    match order {
        "forward" => {}
        "backward" => {
            list.reverse();
            for (_, stages) in &mut list {
                stages.reverse();
            }
        }
        "rotated" => list.rotate_left(5),
        other => panic!("unknown order {other}"),
    }
    list
}

/// Every layout's bytes, in pipeline number order, whatever order the
/// pipelines were met in.
fn layouts(met: &[(usize, Vec<StageBindings>)], table: &SamplerTable) -> Vec<u8> {
    let mut by_number: Vec<(usize, Vec<u8>)> = met
        .iter()
        .map(|(n, stages)| (*n, BindingLayout::build(stages, table).unwrap().to_bytes()))
        .collect();
    by_number.sort_by_key(|(n, _)| *n);
    let mut out = Vec::new();
    for (_, bytes) in by_number {
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&bytes);
    }
    out
}

/// The child: runs only when the parent set `P10_ROLE`.
#[test]
fn child() {
    let Ok(role) = std::env::var("P10_ROLE") else {
        return;
    };
    let dir = PathBuf::from(std::env::var("P10_DIR").unwrap());
    let order = std::env::var("P10_ORDER").unwrap();
    let met = in_order(&order);
    match role.as_str() {
        "translate" => {
            assert!(
                !dir.join(TABLE).exists(),
                "translation starts from a clean folder"
            );
            let mut seen: Vec<_> = met
                .iter()
                .flat_map(|(_, stages)| stages.iter().flat_map(|s| s.samplers.iter().copied()))
                .collect();
            if order == "backward" {
                seen.reverse();
            }
            let table = SamplerTable::build(seen);
            assert_eq!(table.persist(&dir.join(TABLE)).unwrap(), Persisted::Written);
            fs::write(dir.join(LAYOUTS), layouts(&met, &table)).unwrap();
        }
        "retranslate" => {
            let table =
                SamplerTable::build(met.iter().flat_map(|(_, stages)| {
                    stages.iter().flat_map(|s| s.samplers.iter().copied())
                }));
            assert_eq!(
                table.persist(&dir.join(TABLE)).unwrap(),
                Persisted::Unchanged
            );
            println!("P10 UNCHANGED");
        }
        "runtime" => {
            let table = SamplerTable::load(&dir.join(TABLE)).unwrap();
            if std::env::var("P10_EXTRA").is_ok() {
                let mut stages = met[0].1.clone();
                stages[0].samplers.push(absent());
                match BindingLayout::build(&stages, &table) {
                    Err(LayoutError::Missing(m)) => println!("P10 REPORTED {m}"),
                    other => panic!("a missing sampler made {other:?}"),
                }
            }
            let out = std::env::var("P10_OUT").unwrap();
            fs::write(dir.join(out), layouts(&met, &table)).unwrap();
        }
        other => panic!("unknown role {other}"),
    }
}

/// Runs this test binary's `child` test with the role's variables.
fn run_child(dir: &Path, role: &str, order: &str, extra: bool) -> String {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "child", "--nocapture", "--test-threads=1"])
        .env("P10_ROLE", role)
        .env("P10_DIR", dir)
        .env("P10_ORDER", order)
        .env(
            "P10_OUT",
            if extra {
                "extra-layouts.bin"
            } else {
                "runtime-layouts.bin"
            },
        );
    if extra {
        cmd.env("P10_EXTRA", "1");
    } else {
        cmd.env_remove("P10_EXTRA");
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "child {role} {order} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// A clean folder, removed when dropped, also when the test fails.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Folder {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

fn clean_dir(name: &str) -> Folder {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("p10-{name}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    Folder(dir)
}

fn stamp(path: &Path) -> (Vec<u8>, SystemTime) {
    (
        fs::read(path).unwrap(),
        fs::metadata(path).unwrap().modified().unwrap(),
    )
}

#[test]
fn two_processes_in_opposite_orders_agree_and_a_third_changes_nothing() {
    if std::env::var("P10_ROLE").is_ok() {
        return;
    }
    let a = clean_dir("a");
    let b = clean_dir("b");
    run_child(&a, "translate", "forward", false);
    run_child(&b, "translate", "backward", false);

    // (a) Two clean-state processes, opposite orders: one table, one set of
    // layouts, byte for byte.
    let table_a = fs::read(a.join(TABLE)).unwrap();
    assert_eq!(
        table_a,
        fs::read(b.join(TABLE)).unwrap(),
        "the tables differ"
    );
    let layouts_a = fs::read(a.join(LAYOUTS)).unwrap();
    assert_eq!(
        layouts_a,
        fs::read(b.join(LAYOUTS)).unwrap(),
        "the layouts differ"
    );
    assert_eq!(SamplerTable::from_bytes(&table_a).unwrap().len(), 7);

    // (b) A third process against that table, in yet another order: a
    // translation that persists finds the file unchanged and leaves it
    // untouched, and a runtime load gives the same layouts.
    let before = stamp(&a.join(TABLE));
    let stdout = run_child(&a, "retranslate", "rotated", false);
    assert!(stdout.contains("P10 UNCHANGED"), "{stdout}");
    assert_eq!(
        stamp(&a.join(TABLE)),
        before,
        "the third translation touched the table"
    );
    run_child(&a, "runtime", "rotated", false);
    assert_eq!(
        stamp(&a.join(TABLE)),
        before,
        "the runtime process touched the table"
    );
    assert_eq!(fs::read(a.join("runtime-layouts.bin")).unwrap(), layouts_a);

    // A sampler missing from the table: reported with its key, the table
    // untouched, every other layout the same.
    let stdout = run_child(&a, "runtime", "rotated", true);
    let key: String = absent().key().iter().map(|b| format!("{b:02x}")).collect();
    assert!(
        stdout.contains(&format!(
            "P10 REPORTED static sampler missing from the table, key {key}"
        )),
        "the missing sampler was not reported:\n{stdout}"
    );
    assert_eq!(
        stamp(&a.join(TABLE)),
        before,
        "a missing sampler changed the table"
    );
    assert_eq!(fs::read(a.join("extra-layouts.bin")).unwrap(), layouts_a);
}

#[test]
fn a_truncated_or_older_table_file_is_refused_by_load() {
    if std::env::var("P10_ROLE").is_ok() {
        return;
    }
    let dir = clean_dir("refuse");
    let path = dir.join(TABLE);
    let good = SamplerTable::build(pipelines().into_iter().flatten().flat_map(|s| s.samplers));
    good.persist(&path).unwrap();
    let bytes = fs::read(&path).unwrap();

    fs::write(&path, &bytes[..bytes.len() - 3]).unwrap();
    assert!(
        SamplerTable::load(&path).is_err(),
        "a truncated file was loaded"
    );

    let mut older = bytes.clone();
    older[4..8].copy_from_slice(&0u32.to_le_bytes());
    fs::write(&path, &older).unwrap();
    assert!(
        SamplerTable::load(&path).is_err(),
        "an older file was loaded"
    );

    fs::write(&path, &bytes).unwrap();
    assert_eq!(SamplerTable::load(&path).unwrap(), good);
}
