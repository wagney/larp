//! The table of hooks (piece P24, part of N2; porto#506; spec
//! `final-hooks-and-engine-model` sections 4.2 and 4.3).
//!
//! Adding a hook is a row to review, not code. A row holds our name for the
//! function, its offset in the title's build, the length and hash of the
//! window of bytes the hook patches, the calling convention, the switch that
//! turns it on and the failure action. Only offsets, lengths and hashes go in:
//! never the title's bytes.
//!
//! [`Table::new`] refuses a table that cannot be right: a repeated name, two
//! windows that overlap, a row with no hash. [`Table::evaluate`] says which
//! rows may be installed: another build of the title turns every row off, a
//! row whose switch is off or whose window does not match turns off alone,
//! and the others go on.
//!
//! Nothing here reads the title or installs anything: the caller hands in
//! the build check and the hash of each window it read.

use std::collections::HashSet;
use std::fmt;

use crate::guard::FailureAction;

/// A BLAKE3 hash of a window: 32 bytes. This crate only compares them.
pub type WindowHash = [u8; 32];

/// How the hook enters the function (V1's `Conv`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Conv {
    /// A function entry, Win64 calling convention.
    Win64,
    /// An interior point of a function, with every register preserved.
    Preserving,
}

/// One hooked function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Our name for the function.
    pub name: String,
    /// Offset in the title's image (RVA of the build the table is for).
    pub rva: u32,
    /// The window: the bytes that are hashed, and that the relocator takes
    /// whole instructions from. It is not what the hook moves: the hook
    /// moves fewer bytes (V2's `stolen`, 6 for most rows), and a window of 32
    /// bytes may end inside an instruction. An installer never moves
    /// `window_len` bytes.
    pub window_len: u32,
    /// The hash of those bytes in the build the table is for. A row without
    /// one is refused.
    pub window_hash: Option<WindowHash>,
    pub conv: Conv,
    /// The name of the switch that turns the row on (off by default, ADR 0013).
    pub switch: String,
    pub failure: FailureAction,
}

impl Row {
    /// The first offset after the window, or `None` if it runs past 32 bits.
    fn end(&self) -> Option<u32> {
        self.rva.checked_add(self.window_len)
    }
}

/// Why a table was refused. Each case names the rows at fault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableError {
    /// Two rows with the same name.
    RepeatedName(String),
    /// A row with no name, no switch or an empty window, or whose window runs past 32 bits.
    BadRow { name: String, why: &'static str },
    /// A row with no window hash.
    NoHash(String),
    /// Two rows whose windows share bytes.
    Overlap(String, String),
}

impl fmt::Display for TableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TableError::RepeatedName(n) => write!(f, "the name `{n}` is on more than one row"),
            TableError::BadRow { name, why } => write!(f, "row `{name}`: {why}"),
            TableError::NoHash(n) => write!(f, "row `{n}` has no window hash"),
            TableError::Overlap(a, b) => write!(f, "the windows of rows `{a}` and `{b}` overlap"),
        }
    }
}

impl std::error::Error for TableError {}

/// A table that passed the checks: its rows are in order of offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    rows: Vec<Row>,
}

impl Table {
    /// Checks the rows and orders them by offset.
    pub fn new(rows: Vec<Row>) -> Result<Table, TableError> {
        let mut names = HashSet::new();
        for row in &rows {
            if row.name.is_empty() {
                return Err(TableError::BadRow {
                    name: row.name.clone(),
                    why: "no name",
                });
            }
            if !names.insert(row.name.as_str()) {
                return Err(TableError::RepeatedName(row.name.clone()));
            }
            if row.switch.is_empty() {
                return Err(TableError::BadRow {
                    name: row.name.clone(),
                    why: "no switch",
                });
            }
            if row.window_len == 0 {
                return Err(TableError::BadRow {
                    name: row.name.clone(),
                    why: "the window is empty",
                });
            }
            if row.end().is_none() {
                return Err(TableError::BadRow {
                    name: row.name.clone(),
                    why: "the window runs past 32 bits",
                });
            }
            if row.window_hash.is_none() {
                return Err(TableError::NoHash(row.name.clone()));
            }
        }
        let mut rows = rows;
        rows.sort_by_key(|r| (r.rva, r.name.clone()));
        for pair in rows.windows(2) {
            // Sorted by offset: a window overlaps a later one only if it ends past that one's start.
            if pair[0].end().is_some_and(|end| end > pair[1].rva) {
                return Err(TableError::Overlap(
                    pair[0].name.clone(),
                    pair[1].name.clone(),
                ));
            }
        }
        Ok(Table { rows })
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn row(&self, name: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.name == name)
    }

    /// Which rows may be installed now.
    ///
    /// - `build`: whether the whole executable is the build the table is for.
    ///   Missing or different keeps every row off.
    /// - `window_hash`: the hash of the bytes now in memory at a row's window,
    ///   or `None` if they could not be read.
    /// - `switch_on`: whether a row's switch is on.
    ///
    /// The result has one entry per row, in the table's order.
    pub fn evaluate(
        &self,
        build: Build,
        window_hash: impl Fn(&Row) -> Option<WindowHash>,
        switch_on: impl Fn(&str) -> bool,
    ) -> Vec<(&Row, Verdict)> {
        self.rows
            .iter()
            .map(|row| {
                let verdict = match build {
                    Build::Missing => Verdict::Off(Why::BuildMissing),
                    Build::Different => Verdict::Off(Why::OtherBuild),
                    Build::Matches if !switch_on(&row.switch) => Verdict::Off(Why::SwitchOff),
                    Build::Matches => match window_hash(row) {
                        None => Verdict::Off(Why::WindowUnreadable),
                        Some(h) if Some(h) == row.window_hash => Verdict::On,
                        Some(_) => Verdict::Off(Why::WindowMismatch),
                    },
                };
                (row, verdict)
            })
            .collect()
    }
}

/// The result of checking the whole executable against the table's build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Build {
    /// The same build.
    Matches,
    /// Another build (a hash that does not match).
    Different,
    /// No build identity to compare with.
    Missing,
}

/// What a row may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    On,
    Off(Why),
}

/// Why a row stays off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The executable is another build: every row is off.
    OtherBuild,
    /// There is no build identity to check: every row is off.
    BuildMissing,
    /// The row's switch is off.
    SwitchOff,
    /// The bytes in memory could not be read.
    WindowUnreadable,
    /// The bytes in memory do not hash to the row's hash: this row alone is off.
    WindowMismatch,
}

/// The family of a hooked function: what V2 groups its hooks by, and so which switch a row has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Flush,
    Draw,
    Indirect,
    Barriers,
    Submission,
    Waits,
    Probe,
    Other,
}

impl Family {
    /// The switch that turns the family's rows on (off by default, ADR 0013).
    pub fn switch(self) -> &'static str {
        match self {
            Family::Flush => "VICTORY_V2_FLUSH",
            Family::Draw => "VICTORY_V2_DRAW",
            Family::Indirect => "VICTORY_V2_INDIRECT",
            Family::Barriers => "VICTORY_V2_BARRIERS",
            Family::Submission => "VICTORY_V2_SUBMIT",
            Family::Waits => "VICTORY_V2_WAITS",
            Family::Probe => "VICTORY_V2_PROBE",
            Family::Other => "VICTORY_V2_OTHER",
        }
    }
}

/// The longest window a row hashes (V2's `MAX_WINDOW`). The length each row ends up with is the
/// one its hash was taken over; until the hashes come in, every row says the longest.
pub const MAX_WINDOW: u32 = 32;

/// The title's functions the pass-through hooks go on: our name, the RVA in build 1.0.2.1 and
/// the family. From the bench's `v2_targets.rs` (V2), by hand: names and offsets only, nothing of
/// the title. The 14 functions the bench lists without a name (only on the boot path) are named
/// here by their offset.
pub const TARGETS: &[(&str, u32, Family)] = &[
    // Flush
    ("gfx_flush_state", 0x32520, Family::Flush),
    ("gfx_flush_root_params", 0x32130, Family::Flush),
    ("gfx_compute_flush_state", 0x248c2a0, Family::Flush),
    ("gfx_compute_flush_state_alt", 0x248c6b0, Family::Flush),
    ("desc_fill_table_gfx", 0x4d9efd0, Family::Flush),
    ("desc_fill_table_compute", 0x4eec8e0, Family::Flush),
    // Draw
    ("gfx_draw", 0xbfa70, Family::Draw),
    ("gfx_draw_indexed", 0x248ce00, Family::Draw),
    ("gfx_draw_indexed_alt", 0x274750, Family::Draw),
    ("gfx_dispatch", 0x56a20, Family::Draw),
    ("gfx_compute_dispatch", 0x13e340, Family::Draw),
    ("gfx_dispatch_mesh", 0x555e640, Family::Draw),
    // Indirect
    ("gfx_execute_indirect", 0x248ca90, Family::Indirect),
    ("gfx_execute_indirect_v2", 0x94360, Family::Indirect),
    ("gfx_execute_indirect_v3", 0x248cbe0, Family::Indirect),
    ("gfx_execute_indirect_v4", 0x248cd20, Family::Indirect),
    ("gfx_execute_indirect_v5", 0x248d000, Family::Indirect),
    ("gfx_execute_indirect_v6", 0x248d1b0, Family::Indirect),
    ("gfx_execute_indirect_v7", 0x248d350, Family::Indirect),
    ("gfx_execute_indirect_v8", 0x248d500, Family::Indirect),
    ("gfx_execute_indirect_v9", 0x4e33e10, Family::Indirect),
    ("gfx_execute_indirect_v10", 0x555e800, Family::Indirect),
    // Barriers
    ("gfx_flush_pending_barriers", 0x4e34010, Family::Barriers),
    ("gfx_flush_pending_barriers_body", 0x320e0, Family::Barriers),
    (
        "gfx_compute_flush_pending_barriers",
        0x4da6190,
        Family::Barriers,
    ),
    (
        "gfx_compute_flush_pending_barriers_body",
        0x4da61b0,
        Family::Barriers,
    ),
    ("gfx_build_barrier_groups", 0x95e0, Family::Barriers),
    ("gfx_resolve_transitions", 0x4dbf3c0, Family::Barriers),
    // Submission
    ("gfx_acquire_list", 0x188430, Family::Submission),
    ("gfx_compute_acquire_list", 0x2474a90, Family::Submission),
    ("gfx_bind_descriptor_heaps", 0x4e4ca80, Family::Submission),
    (
        "gfx_compute_bind_descriptor_heaps",
        0x4e89d80,
        Family::Submission,
    ),
    ("gfx_close_list", 0x7270, Family::Submission),
    ("gfx_compute_close_list", 0x10e0b0, Family::Submission),
    ("gfx_list_reset", 0x2474cc0, Family::Submission),
    ("gfx_submit_enqueue", 0x1f6330, Family::Submission),
    ("gfx_timeline_flush", 0x50bb280, Family::Submission),
    ("gfx_submit_prerecorded_list", 0x2482660, Family::Submission),
    ("gfx_frame_end", 0x24846d0, Family::Submission),
    ("gfx_submit_thread", 0x2481e90, Family::Submission),
    // Waits
    ("gfx_frame_end_gate", 0x2474740, Family::Waits),
    ("gfx_wait_sync_point_loop", 0x4fb0ad0, Family::Waits),
    ("gfx_chunk_wait", 0x49b0, Family::Waits),
    ("gfx_compute_chunk_wait", 0x31b90, Family::Waits),
    ("gfx_frame_slot_wait", 0x569f0, Family::Waits),
    // Probe
    ("frame_end_callee_4fd22c0", 0x4fd22c0, Family::Probe),
    ("frame_end_callee_2484a70", 0x2484a70, Family::Probe),
    ("frame_end_callee_4fb0540", 0x4fb0540, Family::Probe),
    ("frame_end_callee_4fafe10", 0x4fafe10, Family::Probe),
    ("frame_end_callee_4d9c130", 0x4d9c130, Family::Probe),
    ("frame_end_callee_2484a90", 0x2484a90, Family::Probe),
    ("frame_wait_caller_2a42d0", 0x2a42d0, Family::Probe),
    ("frame_wait_55ac400", 0x55ac400, Family::Probe),
    // Other
    ("res_create_buffer", 0x6dc20, Family::Other),
    ("desc_create_srv_record", 0x164ee0, Family::Other),
    ("res_texture_alloc_info", 0x343e80, Family::Other),
    ("gfx_copy_region", 0x4f4210, Family::Other),
    ("gfx_write_frame_stamp", 0x6c6630, Family::Other),
    ("gfx_compute_write_frame_stamp", 0x7d2150, Family::Other),
    ("gfx_copy_memory", 0x979650, Family::Other),
    ("desc_create_buffer_uav", 0xa71de0, Family::Other),
    ("res_texture_alloc_info_v2", 0xabfae0, Family::Other),
    ("desc_create_rtv", 0xcc2960, Family::Other),
    ("rt_compute_restore_bvh_batch", 0xea6c60, Family::Other),
    ("stream_build_remap_batch", 0xf2c470, Family::Other),
    ("rt_compute_build_bvh_batch", 0xfe4e50, Family::Other),
    ("gfx_pipeline_sync", 0x1560960, Family::Other),
    ("desc_create_uav_record", 0x16475f0, Family::Other),
    ("res_create_back_buffers", 0x193de10, Family::Other),
    ("desc_create_context_heap", 0x1c744f0, Family::Other),
    ("mem_create_page_pool", 0x1e6c110, Family::Other),
    ("mem_create_heap32", 0x1e86440, Family::Other),
    ("pso_create_graphics", 0x24774c0, Family::Other),
    ("gfx_init_device", 0x2478440, Family::Other),
    ("pso_build_stream", 0x2479760, Family::Other),
    ("pso_create_compute", 0x247fd30, Family::Other),
    ("pso_create_compute_inner", 0x2480050, Family::Other),
    ("res_create_query_readback", 0x2481aa0, Family::Other),
    ("gfx_collect_frame_stats", 0x24826a0, Family::Other),
    ("gfx_query_timestamp", 0x2482ae0, Family::Other),
    ("gfx_frame_gpu_timing_begin", 0x2484180, Family::Other),
    ("gfx_query_resolve", 0x2484330, Family::Other),
    ("gfx_gpu_wait_value", 0x2484ad0, Family::Other),
    ("gfx_copy_resource", 0x248c230, Family::Other),
    ("gfx_compute_gpu_wait_value", 0x248ff40, Family::Other),
    ("desc_create_buffer_srv", 0x4d9dce0, Family::Other),
    ("desc_write_inline_data", 0x4d9f200, Family::Other),
    ("desc_write_constants", 0x4d9f510, Family::Other),
    ("gfx_set_constant_buffer", 0x4da8e70, Family::Other),
    (
        "desc_create_compute_buffer_view_a",
        0x4e31bb0,
        Family::Other,
    ),
    (
        "desc_create_compute_buffer_view_b",
        0x4e32500,
        Family::Other,
    ),
    ("gfx_compute_set_constant_buffer", 0x4e6d0a0, Family::Other),
    ("desc_create_view_generic", 0x4ecc800, Family::Other),
    ("desc_flush_record_lines", 0x4ecc830, Family::Other),
    ("gfx_write_progress_marker", 0x4ed4670, Family::Other),
    (
        "desc_create_compute_buffer_view_c",
        0x4eecb40,
        Family::Other,
    ),
    ("desc_write_constants_compute", 0x4eeccb0, Family::Other),
    ("gfx_query_begin_end", 0x4f55040, Family::Other),
    ("desc_write_record", 0x4fd2b50, Family::Other),
    ("desc_write_cbv_record", 0x4fd2bf0, Family::Other),
    ("desc_write_uav_record", 0x4fd2c60, Family::Other),
    ("gfx_clear_targets", 0x50a5eb0, Family::Other),
    ("desc_create_gfx_buffer_uav_b", 0x511f160, Family::Other),
    ("desc_write_texture_srv", 0x555eb70, Family::Other),
    ("res_create_texture_object", 0x56f7fc0, Family::Other),
    ("mem_size_heap32_regions", 0x5c5ff00, Family::Other),
    ("boot_only_fa09f0", 0xfa09f0, Family::Other),
    ("boot_only_12b9800", 0x12b9800, Family::Other),
    ("boot_only_14a6940", 0x14a6940, Family::Other),
    ("boot_only_161d080", 0x161d080, Family::Other),
    ("boot_only_17f6ba0", 0x17f6ba0, Family::Other),
    ("boot_only_17f6cf0", 0x17f6cf0, Family::Other),
    ("boot_only_1a0dc40", 0x1a0dc40, Family::Other),
    ("boot_only_1cf3280", 0x1cf3280, Family::Other),
    ("boot_only_1d0b2b0", 0x1d0b2b0, Family::Other),
    ("boot_only_1f75d10", 0x1f75d10, Family::Other),
    ("boot_only_1f75f60", 0x1f75f60, Family::Other),
    ("boot_only_247ab10", 0x247ab10, Family::Other),
    ("boot_only_2481ca0", 0x2481ca0, Family::Other),
    ("boot_only_5cabb00", 0x5cabb00, Family::Other),
];

/// The rows of the V2 targets, with the hash of each window from `hashes` (by row name). A row
/// `hashes` knows nothing about has no hash, and [`Table::new`] refuses it: the table stays
/// closed until the hashes are in. Every row is `Win64` and `PassThrough` until V2's check says
/// otherwise for a row.
pub fn v2_rows(hashes: impl Fn(&str) -> Option<WindowHash>) -> Vec<Row> {
    TARGETS
        .iter()
        .map(|&(name, rva, family)| Row {
            name: name.to_owned(),
            rva,
            window_len: MAX_WINDOW,
            window_hash: hashes(name),
            conv: Conv::Win64,
            switch: family.switch().to_owned(),
            failure: FailureAction::PassThrough,
        })
        .collect()
}

/// What the V2 check (`victory-loader`, `v2_targets`, `the_targets_over_the_title`) found at each
/// target in build 1.0.2.1: the RVA, the length of the window it hashed and the BLAKE3 hash of
/// those bytes (hex). Offsets, lengths and hashes only. A target the check rejected has no entry.
///
/// Anyone with the game can print these values again:
/// `V2_TITLE_EXE=<the .exe> cargo test -p victory-loader the_targets_over_the_title -- --ignored --nocapture`.
pub const WINDOWS: &[(u32, u32, &str)] = &[
    (
        0x32520,
        32,
        "73daf442b96ce7c12194cd4a0076da6b3f0e60d120718590f20fc42baf093c51",
    ),
    (
        0x32130,
        32,
        "aee3615248ca6ca3ab02274e6a4bff88824ee4805a9244b10a33b82dea5b2cc4",
    ),
    (
        0x248c2a0,
        32,
        "6cd3e2538504665433ea47c91ebeb96478f1c5a08e4143231ec91baaee2904bb",
    ),
    (
        0x248c6b0,
        32,
        "c688ef29bec024dbe1cdf47d39680fbc9a3c9a2b921f15a66f581e052ecc045b",
    ),
    (
        0x4d9efd0,
        32,
        "871bbb1bf4944726f55adfc25d9d93f82b1fd3510e0b9a6ee02dc96c6816dd82",
    ),
    (
        0x4eec8e0,
        32,
        "be3fe2e8bcd80b935ac3f054cba12c4080db5e3ebe976c3674665817a27c4595",
    ),
    (
        0xbfa70,
        32,
        "459e5f1074c5f524867b8c290b94048e9a90e46037be2bcc3ae6b3f36ff647ab",
    ),
    (
        0x248ce00,
        32,
        "6bd711d4b348df6056a17b3119a2825fc2314e7930f3ab85055dedb6e4f32b4a",
    ),
    (
        0x274750,
        32,
        "87746426832cf511e1bc8d670c70272fff4a764f10e699ec2d7a577ad23817f6",
    ),
    (
        0x56a20,
        32,
        "b1365e9044f5519cae50aa2117d539db6023e7afbf69870d631260974b96ccdf",
    ),
    (
        0x13e340,
        32,
        "86484873292d33478e9db34c2ef762d5c451ff4a95dd30a5b351b6155de8a01e",
    ),
    (
        0x555e640,
        32,
        "24f65ac7a809e07532ce11895383bfbf788e68b5d2f999302c2f8f74f31651d7",
    ),
    (
        0x248ca90,
        32,
        "3a5da1a8239aed9a5590feb2e5ce22557646954a27685c083f0ba2f4538aa783",
    ),
    (
        0x94360,
        32,
        "98dc87670e8b31a252e2243ffe757830e4bfe2f50df76be3aab6ea18fe428ab1",
    ),
    (
        0x248cbe0,
        32,
        "cc3c00ee3b0dc98453b4d8e00202abbd5c6d6c528c1c31dbc7c79974f002b38c",
    ),
    (
        0x248cd20,
        32,
        "08f0316155297043dafa6166d01580e36df01d54b7f08c632e08a69deba6ee88",
    ),
    (
        0x248d000,
        32,
        "15cad36664658bd922e5e33ac57b96040ad777ab067d00ef5526b9675c1a1dad",
    ),
    (
        0x248d1b0,
        32,
        "be773b5f9952b3fbf7acf3c2015f5cd5ff7f974c884f595a30b07afd620f9411",
    ),
    (
        0x248d350,
        32,
        "15cad36664658bd922e5e33ac57b96040ad777ab067d00ef5526b9675c1a1dad",
    ),
    (
        0x248d500,
        32,
        "be773b5f9952b3fbf7acf3c2015f5cd5ff7f974c884f595a30b07afd620f9411",
    ),
    (
        0x4e33e10,
        32,
        "15cad36664658bd922e5e33ac57b96040ad777ab067d00ef5526b9675c1a1dad",
    ),
    (
        0x555e800,
        32,
        "be773b5f9952b3fbf7acf3c2015f5cd5ff7f974c884f595a30b07afd620f9411",
    ),
    (
        0x4e34010,
        32,
        "8b4d1bd8c684e29f82bbf103cc8b7accc1c0fcd08bc4639b2aed25bd398d9ad5",
    ),
    (
        0x320e0,
        32,
        "fad1097c3931161faafc901faeb3cf7d849ebba5909075f5ade6c2465d6e7e25",
    ),
    (
        0x4da6190,
        32,
        "9752f1767b01fbf8171d9ba56f29a184b525062ed3399ec6aaf36319740f76b0",
    ),
    (
        0x4da61b0,
        32,
        "75ea4a21ed652463996151f2ad4efc28c3aeb3efa84326c842fb1103d54c0ea1",
    ),
    (
        0x95e0,
        32,
        "c09e3a6f4734467a56e7ff6bddbbe43451beabcf4c2993b26cbcfdb1e6684a40",
    ),
    (
        0x4dbf3c0,
        32,
        "dddd24301ba0e626a5b7d3a1acb077ef54aaeaf92feee5fe1aef32a41f706f95",
    ),
    (
        0x188430,
        32,
        "eca4ad0c11023b3b0654b47bd7698e57e8697963624c744050862dfb953b8ed3",
    ),
    (
        0x2474a90,
        32,
        "7a53e96cd714ba51bfe41c0fcaa71c151cddb20271acbc335549e5ce89f9d533",
    ),
    (
        0x4e4ca80,
        32,
        "f4763acfbfa3ee1e78896a4cd3e55e0977b0b93f89ba851f11dc5cb2745554de",
    ),
    (
        0x4e89d80,
        32,
        "6cf0fdcc2c632c2011b6862cbe3dde89c8ca958edb0286579866b61968e9b284",
    ),
    (
        0x7270,
        32,
        "493c55982f696746000afaa65ba7198bde1c2b6b605c0527d6c960121bd1e13c",
    ),
    (
        0x10e0b0,
        32,
        "21f423dc29ef885db5831532580035b30355c58b610d0e2d759c7822cfe2f91c",
    ),
    (
        0x2474cc0,
        32,
        "c8339f2c10146d3eb570febe6d5942767732026b714cc578399db0a6dfd55519",
    ),
    (
        0x1f6330,
        32,
        "1a2537d94c8684874e5ce62a2bcb343a7a5809722274763d5c78eb0ac3fa92fa",
    ),
    (
        0x50bb280,
        32,
        "77b216ee39ef6f821b8cfa87681bf3f74d024e969319434b4302a4d6a9b0024a",
    ),
    (
        0x2482660,
        32,
        "b28709407b6323ce48fc3e3ac30f47fa1266e17955d3f4d0b443c09711a57de6",
    ),
    (
        0x24846d0,
        19,
        "8403486594c6eac042ecf49d41b8ad7d459229613dba4e68fb3ae331d7eda1a8",
    ),
    (
        0x2481e90,
        32,
        "3b2282b5532d179cfe1416c5808a576cf1138080f6ad803774f432c2dfd6921c",
    ),
    (
        0x2474740,
        14,
        "72ee6f5a91e5a391bc06faf96676979b18c1c3de78da26c72190252e5c8795a8",
    ),
    (
        0x4fb0ad0,
        32,
        "633a74dd5c7cb50cdc1f7fa093d07473f8c5c987d1eaf22d4a6228878fc6e541",
    ),
    (
        0x49b0,
        32,
        "4daa4ede73c4e8812b1d8453e41c49883a5963750f7336e2d7c71deb62336dfc",
    ),
    (
        0x31b90,
        32,
        "4daa4ede73c4e8812b1d8453e41c49883a5963750f7336e2d7c71deb62336dfc",
    ),
    (
        0x569f0,
        32,
        "183db596a4eea2c9eaf94163dccc1080e31fcf7dd52ccdbc978717a979a5567e",
    ),
    (
        0x4fd22c0,
        16,
        "c4a55aab1bd830dccdb02763f50706d54e45feae8e7295f3915bc9bb04ed3d8a",
    ),
    (
        0x2484a70,
        32,
        "da6b93af2c8ffe16522ef8da7b8155d490430679d93f1fede826847a231434a1",
    ),
    (
        0x4fb0540,
        32,
        "fa062b7625ea6386dcdc2a1ded1b31331e44a402ed8bd9c9244d2e586bd02c9d",
    ),
    (
        0x4fafe10,
        32,
        "a71034dfee34f7e07e3aefec659af36c854b7ea5462e18a9bf517e27c9589426",
    ),
    (
        0x4d9c130,
        32,
        "147368b4c6f1cdfc4debc57eff51f74ccfb4bdeabbc476a117c9577640a15bb2",
    ),
    (
        0x2484a90,
        16,
        "ab3f86d010e38daf6126da2b6084ef81491af241e91946f652d4f0aec0208687",
    ),
    (
        0x55ac400,
        32,
        "f2ee557da444a8b387eb7a5fae76c2d87bd0f5e5148e4337011d2b5708c0697b",
    ),
    (
        0x6dc20,
        32,
        "057be6a4f5838b08908794e0befd38cb404ec7ca2f6b68d57c1228d655d8c821",
    ),
    (
        0x164ee0,
        32,
        "9da0157f043ac56b6ff8261ff23060cb9aa7900b4de4a36352d8d7efc1d13348",
    ),
    (
        0x343e80,
        32,
        "9db4995f36469b2379070d042702e69b570f7a23a1e7d6f742e9023125b1ac38",
    ),
    (
        0x4f4210,
        32,
        "eff2608c84fe6ae99bf126f4d4b32baef0639866d34c87fa0a60dbc1febc7bc0",
    ),
    (
        0x6c6630,
        32,
        "fc168baf69ad730d888a9f63ce94b304d0bb0045d0e25742988d61ca21a53381",
    ),
    (
        0x7d2150,
        32,
        "a1f97840ec17038b06d92c829087bbdbc709686866e6c4c50d553380947152fd",
    ),
    (
        0x979650,
        32,
        "64f3a27248a94ff7484074ed447da0e217ddf637d9d86aacd554f343a8d7190c",
    ),
    (
        0xa71de0,
        32,
        "3de4b9f2b628eae3bd9b3578708f75faac897c0c79a1913d94417de1a40b59a3",
    ),
    (
        0xabfae0,
        32,
        "aec66dbcb7419f72fd998d9c70284e31cd34b346fdac71346741a73370f00b09",
    ),
    (
        0xcc2960,
        32,
        "0117443f15985a8f9d43432a5f4019605c105711d1c70cb3e71725d4c5e89e59",
    ),
    (
        0xea6c60,
        32,
        "ebc81bdd88ac11c126f71f9b28767bc22518ba6de07da5f3c8d163e823716d45",
    ),
    (
        0xf2c470,
        32,
        "7f7a6346956b3875b8460b30055ce81db9f856680fddda6898c90da56c46d2c5",
    ),
    (
        0xfe4e50,
        32,
        "e6c7e0f4d20dfc79cc62d569c862f41fefefe56077609acd932a40d385c216fe",
    ),
    (
        0x1560960,
        32,
        "623776077fa9e331cab6786871829753fcc8e3210bee2cd0d706c7d48d079819",
    ),
    (
        0x16475f0,
        32,
        "e6981e9d7ea70a9852154bd3d23406c536554816d97216ea6aa10d2e2cecc9bf",
    ),
    (
        0x193de10,
        32,
        "31c44a5035dbc2d8a1043e79f2735a599b6d9c34710ec37523b5a78d95328ace",
    ),
    (
        0x1c744f0,
        32,
        "141066a5346ef28cb915b6f7e48cf9d97a9c498c8733dcac6adeca67d2759d6a",
    ),
    (
        0x1e6c110,
        32,
        "abd4f1799b9a434981910deb14fcf36c85991dedcf761f5e1e9b46e53e65a3e8",
    ),
    (
        0x1e86440,
        32,
        "9cb29584ca1d4131104fa1a5d9a028a858b8e515ded166b64ea9d576d98a041b",
    ),
    (
        0x24774c0,
        32,
        "06f01e52a7db8fbe2992a1e7944368c11be8ed11e45bb9856f80aaba7e603aff",
    ),
    (
        0x2478440,
        32,
        "6977fb08105b25dd56c476816b6d24bd62843bb0f6f5e67e613ba2d3e4da8886",
    ),
    (
        0x2479760,
        32,
        "8f1fa21b20488ad5a7c17cc4485b0064ab35a52af4d26ddbf5cd36debb771b61",
    ),
    (
        0x247fd30,
        32,
        "3a289ecb2087625b61736956f6dfb56936e9397f7788d6b6ff56c01da37121c2",
    ),
    (
        0x2480050,
        32,
        "7c08e1a9e0680c9d70ac650c3cc79f25df58eb1592a64388eb490bd6484c3617",
    ),
    (
        0x2481aa0,
        32,
        "e8ec2b3fbdcafb245f474752911a28a8793c560e38676951a92b83f06096b12c",
    ),
    (
        0x24826a0,
        32,
        "938469288e00f18c1c66be474ee60502c200d94de017ed3268e5c916403449e1",
    ),
    (
        0x2482ae0,
        32,
        "c6e289fa0f33fe156f47879da8218265493bc826146ab8469260564b7b22b416",
    ),
    (
        0x2484180,
        32,
        "de90599e517a12873e96fbce03eebffe2a19f549f29eb9b54b398016233e2edb",
    ),
    (
        0x2484330,
        32,
        "ab209a0f3962647997e236e051d04d107032d2eab9a1a63555743af251746935",
    ),
    (
        0x2484ad0,
        32,
        "9acea4ab906c71ef61a56be942f86a730b35fecd8cf38d62825dae3b88e0d83b",
    ),
    (
        0x248c230,
        32,
        "5307897cdfac59904e2e96ea0d6826c86853658d75fafbd047ba405ba5fd2502",
    ),
    (
        0x248ff40,
        32,
        "9fbee81fcbfcc46a8ec9d4c23f2cc6c26d16b7fe383051a9df4cba946b87a0f2",
    ),
    (
        0x4d9dce0,
        32,
        "cea30ecc7118159b5b6da70ca56e1c9ee9a84bf574f12f7229fb27c44c6ba834",
    ),
    (
        0x4d9f200,
        32,
        "a93f4942914a2a685b39449f3406bbfe1616a6f1ed5c9b568f26c8ad2ebad4bf",
    ),
    (
        0x4d9f510,
        32,
        "9ffd36136fdf93a578e615d2e24df1d8878ab41a1d9bf1b9fd63f2a4d0c09a16",
    ),
    (
        0x4da8e70,
        32,
        "455f19e95ef49ec005d789bb729f003d1d3b1bf3f2154077396a44a76ac15630",
    ),
    (
        0x4e31bb0,
        21,
        "7e0d0287a4c332de644f893d2e95e023d176e94124bc37b04c1963795a2e188a",
    ),
    (
        0x4e32500,
        32,
        "124986dce59e6bbacd5cdf4e1764aaf0f1cbcaed836ae9b9b8f37ff1440c2b23",
    ),
    (
        0x4e6d0a0,
        32,
        "455f19e95ef49ec005d789bb729f003d1d3b1bf3f2154077396a44a76ac15630",
    ),
    (
        0x4ecc800,
        32,
        "2c69803aec50efccc1002ec776efdf05a7ac645162cd680dbed57bf96fecd8c6",
    ),
    (
        0x4ecc830,
        32,
        "bed75df43993298ed3efc4e9281487d0d91de2f63f6d65b48b27af21312ebb3d",
    ),
    (
        0x4ed4670,
        32,
        "a266ed9339f40c7a2d4ebde25d2c09d3dab3a74755bd9be9de573b8278d1f9cd",
    ),
    (
        0x4eecb40,
        32,
        "2780ae804e8e936f8472021d3ce4feedf43c74c5fc072c8248e4b09a34bdd891",
    ),
    (
        0x4eeccb0,
        32,
        "4d86e53fcb7804521a5a769b4c2a07d5f42a09153a52431ec16dbb5ccd51224e",
    ),
    (
        0x4f55040,
        32,
        "07ca5c6ee56361a96a6e777b59fbef5a1b6d76613eceebc79273a5128b5af71a",
    ),
    (
        0x4fd2b50,
        32,
        "118c357d82c1d825b91146ff0b97ac7f1ceee4e9756d84745f6b454478bbc004",
    ),
    (
        0x4fd2bf0,
        32,
        "cfea156fded631f7e046af2b53692420cd5f4958be8af478f45651750d9f70c0",
    ),
    (
        0x4fd2c60,
        32,
        "3a0aeb335efc2dec5911ee51563fe02460b445fefee7bf91beecd47cc77b1db8",
    ),
    (
        0x50a5eb0,
        32,
        "6225e0785b0f707885ce8b3f0f22ca0680f46990906bcbd3b5ddaf57ccb12bec",
    ),
    (
        0x511f160,
        32,
        "eebbfa9589cfee06f707c12d8968c72010d0d62d4784995e02e8f8e0658c6357",
    ),
    (
        0x555eb70,
        32,
        "9259b7f168f2e7db9a0acaddd240485f1941b79c163661f1014e5e3633b73e87",
    ),
    (
        0x56f7fc0,
        32,
        "a139649cc264c2325a39d8068d862298ceca1140da053ccf8e4e48f799880f65",
    ),
    (
        0x5c5ff00,
        32,
        "a2b33f8941f6d582b684046dff1db522a403e0367c9f050ac112621c6d47695e",
    ),
    (
        0xfa09f0,
        32,
        "7a12a9c7b3f6956ceffb35e945a818b1d2edf7f4143e3a19fa079679b12e0979",
    ),
    (
        0x12b9800,
        32,
        "a04fb33127db8c729a24ad45cc025a308a6fe39184680a8231e9fab6db2a751f",
    ),
    (
        0x14a6940,
        32,
        "5c6b103e2cbffce50ca3ca25c4d0fff1b0f7c8aafaea003a9c326db2ebba433b",
    ),
    (
        0x161d080,
        32,
        "e98e14bf120f661554c703f4c956ca6f9a65be87e1561cc114fc75ca7c9d29bf",
    ),
    (
        0x17f6ba0,
        32,
        "6a49c8fcd5e872e7a0e0d395bd63d31dd287c3aa89f516711835c5fff8ac5391",
    ),
    (
        0x17f6cf0,
        32,
        "fd68080662e9c084a55857efc5df47500c7bc227ac7f78fed361fa2f202df77f",
    ),
    (
        0x1a0dc40,
        32,
        "3dbca4f6d56785cf871dde37178940cfb2060f69b7681ba4987a88b64a051cd4",
    ),
    (
        0x1cf3280,
        32,
        "249aae2ed5c609ff62d94f77e3f03b5db11876ca43fe187f1e83b4510e366da3",
    ),
    (
        0x1d0b2b0,
        32,
        "3a6e12dcd3ede1f4b63850394b6fbb05081f10272e070a1110bbeafe8602ac4b",
    ),
    (
        0x1f75d10,
        32,
        "543130215bdbdd50e78c134f5966efd0913e869cd93a47793fbf66bd3083a46b",
    ),
    (
        0x1f75f60,
        32,
        "b7c7ac7fabf7ff6f69b86d2633cff4128cca7cb7c575d782047bf544cfa5b94e",
    ),
    (
        0x247ab10,
        32,
        "a665e7c7cd768d112f88df4e73551b62ff1da0ab15e70d1dc3b0a46e295a66f0",
    ),
    (
        0x2481ca0,
        32,
        "0bfb78e5117a1f273e68ed3f532944eb40d2ee4ede31be52241c4fc0225edc30",
    ),
    (
        0x5cabb00,
        32,
        "a8132ef5fc4d0a9dbc6cb46ebcdd96d9fe0ae36d4da14893b94c5d2751b2753e",
    ),
];

/// The targets the check rejected: they stay out of the table.
pub const REJECTED: &[&str] = &["frame_wait_caller_2a42d0"];

fn from_hex(hex: &str) -> Option<WindowHash> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The rows of the V2 targets with their windows and hashes, without the rejected targets.
pub fn v2_table() -> Result<Table, TableError> {
    let rows = v2_rows(|_| None)
        .into_iter()
        .filter(|r| !REJECTED.contains(&r.name.as_str()))
        .map(|mut r| {
            if let Some(&(_, len, hex)) = WINDOWS.iter().find(|w| w.0 == r.rva) {
                r.window_len = len;
                r.window_hash = from_hex(hex);
            }
            r
        })
        .collect();
    Table::new(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(n: u8) -> WindowHash {
        [n; 32]
    }

    fn row(name: &str, rva: u32, len: u32, h: u8) -> Row {
        Row {
            name: name.to_owned(),
            rva,
            window_len: len,
            window_hash: Some(hash(h)),
            conv: Conv::Win64,
            switch: format!("VICTORY_{}", name.to_uppercase()),
            failure: FailureAction::PassThrough,
        }
    }

    #[test]
    fn a_good_table_is_ordered_by_offset() {
        let t = Table::new(vec![row("b", 0x200, 16, 2), row("a", 0x100, 16, 1)]).unwrap();
        let names: Vec<_> = t.rows().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(t.row("b").unwrap().rva, 0x200);
        assert!(t.row("c").is_none());
    }

    #[test]
    fn a_repeated_name_is_refused() {
        let err = Table::new(vec![row("a", 0x100, 16, 1), row("a", 0x200, 16, 2)]).unwrap_err();
        assert_eq!(err, TableError::RepeatedName("a".to_owned()));
    }

    #[test]
    fn overlapping_windows_are_refused_and_touching_ones_are_not() {
        let err = Table::new(vec![row("a", 0x100, 0x20, 1), row("b", 0x110, 0x20, 2)]).unwrap_err();
        assert_eq!(err, TableError::Overlap("a".to_owned(), "b".to_owned()));
        // The same offset overlaps too, whichever order the rows came in.
        assert!(matches!(
            Table::new(vec![row("b", 0x100, 4, 2), row("a", 0x100, 4, 1)]),
            Err(TableError::Overlap(..))
        ));
        // A window that holds another one whole.
        assert!(matches!(
            Table::new(vec![row("a", 0x100, 0x100, 1), row("b", 0x140, 4, 2)]),
            Err(TableError::Overlap(..))
        ));
        // `b` starts where `a` ends: no shared byte.
        assert!(Table::new(vec![row("a", 0x100, 0x10, 1), row("b", 0x110, 0x10, 2)]).is_ok());
    }

    #[test]
    fn a_row_with_no_hash_is_refused() {
        let mut r = row("a", 0x100, 16, 1);
        r.window_hash = None;
        assert_eq!(
            Table::new(vec![r]).unwrap_err(),
            TableError::NoHash("a".to_owned())
        );
    }

    #[test]
    fn rows_that_cannot_be_right_are_refused() {
        let mut empty = row("a", 0x100, 16, 1);
        empty.window_len = 0;
        assert!(matches!(
            Table::new(vec![empty]),
            Err(TableError::BadRow {
                why: "the window is empty",
                ..
            })
        ));
        assert!(matches!(
            Table::new(vec![row("a", u32::MAX - 3, 16, 1)]),
            Err(TableError::BadRow {
                why: "the window runs past 32 bits",
                ..
            })
        ));
        let mut no_switch = row("a", 0x100, 16, 1);
        no_switch.switch.clear();
        assert!(matches!(
            Table::new(vec![no_switch]),
            Err(TableError::BadRow {
                why: "no switch",
                ..
            })
        ));
        let mut no_name = row("a", 0x100, 16, 1);
        no_name.name.clear();
        assert!(matches!(
            Table::new(vec![no_name]),
            Err(TableError::BadRow { why: "no name", .. })
        ));
    }

    fn sample() -> Table {
        Table::new(vec![
            row("a", 0x100, 16, 1),
            row("b", 0x200, 16, 2),
            row("c", 0x300, 16, 3),
        ])
        .unwrap()
    }

    /// Memory that matches the table, for every row.
    fn same(r: &Row) -> Option<WindowHash> {
        r.window_hash
    }

    fn verdicts(v: Vec<(&Row, Verdict)>) -> Vec<(String, Verdict)> {
        v.into_iter().map(|(r, v)| (r.name.clone(), v)).collect()
    }

    #[test]
    fn another_build_turns_every_row_off() {
        let t = sample();
        for (build, why) in [
            (Build::Different, Why::OtherBuild),
            (Build::Missing, Why::BuildMissing),
        ] {
            // Even with every switch on and every window matching.
            let out = verdicts(t.evaluate(build, same, |_| true));
            assert_eq!(out.len(), 3);
            assert!(out.iter().all(|(_, v)| *v == Verdict::Off(why)));
        }
    }

    #[test]
    fn one_bad_window_turns_off_only_its_own_row() {
        let t = sample();
        let out = verdicts(t.evaluate(
            Build::Matches,
            |r| {
                if r.name == "b" {
                    Some(hash(99))
                } else {
                    r.window_hash
                }
            },
            |_| true,
        ));
        assert_eq!(
            out,
            [
                ("a".to_owned(), Verdict::On),
                ("b".to_owned(), Verdict::Off(Why::WindowMismatch)),
                ("c".to_owned(), Verdict::On),
            ]
        );
    }

    #[test]
    fn a_window_that_cannot_be_read_and_a_switch_that_is_off_each_turn_off_their_row() {
        let t = sample();
        let out = verdicts(t.evaluate(
            Build::Matches,
            |r| if r.name == "a" { None } else { r.window_hash },
            |s| s != "VICTORY_C",
        ));
        assert_eq!(out[0].1, Verdict::Off(Why::WindowUnreadable));
        assert_eq!(out[1].1, Verdict::On);
        assert_eq!(out[2].1, Verdict::Off(Why::SwitchOff));
    }

    #[test]
    fn a_switch_off_row_is_never_hashed() {
        let t = sample();
        let out = t.evaluate(
            Build::Matches,
            |_| panic!("no window is read for a row that is off"),
            |_| false,
        );
        assert!(out.iter().all(|(_, v)| *v == Verdict::Off(Why::SwitchOff)));
    }

    #[test]
    fn the_v2_targets_are_all_rows_and_form_a_good_table_once_they_have_hashes() {
        assert_eq!(TARGETS.len(), 120);
        let boot_only = TARGETS
            .iter()
            .filter(|t| t.0.starts_with("boot_only_"))
            .count();
        assert_eq!((TARGETS.len() - boot_only, boot_only), (106, 14));
        // No hash yet: the table is refused, at the first row.
        assert!(matches!(
            Table::new(v2_rows(|_| None)),
            Err(TableError::NoHash(_))
        ));
        // With a hash for each name: names are one each, no two windows share a byte.
        let t = Table::new(v2_rows(|_| Some([7; 32]))).expect("the targets form a good table");
        assert_eq!(t.rows().len(), 120);
        assert!(
            t.rows()
                .iter()
                .all(|r| r.window_len == MAX_WINDOW && r.switch.starts_with("VICTORY_V2_"))
        );
        assert_eq!(t.row("gfx_flush_state").map(|r| r.rva), Some(0x32520));
        assert_eq!(t.row("boot_only_fa09f0").map(|r| r.rva), Some(0xfa09f0));
    }

    #[test]
    fn the_v2_table_with_its_hashes_is_a_good_table() {
        let t = v2_table().expect("the V2 targets, with their hashes, form a good table");
        assert_eq!(t.rows().len(), TARGETS.len() - REJECTED.len());
        assert_eq!(WINDOWS.len(), t.rows().len());
        assert!(
            t.rows()
                .iter()
                .all(|r| r.window_hash.is_some() && (1..=MAX_WINDOW).contains(&r.window_len))
        );
        assert!(
            t.row("frame_wait_caller_2a42d0").is_none(),
            "a rejected target is not a row"
        );
        let r = t.row("gfx_flush_state").unwrap();
        assert_eq!((r.rva, r.window_len), (0x32520, 32));
        assert_eq!(r.window_hash.unwrap()[..2], [0x73, 0xda]);
    }
}
