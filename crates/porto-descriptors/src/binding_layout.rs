//! The binding layout and the bytes that identify it (piece P10, part of N5;
//! porto#478).
//!
//! A pipeline's binding layout says what its translated shaders bind, per
//! stage: our root parameter for the title's user data and its size in
//! dwords; the title's root CBVs, SRVs and UAVs, each as the map from the
//! title's root parameter index (also the view's shader register) to our
//! root parameter; and the static samplers the stage uses (porto ADR 0041,
//! sections 1 and 2).
//! It is not the descriptors' contents.
//!
//! Its identity is its bytes ([`BindingLayout::to_bytes`]), not a comparison
//! of parameter arrays: two layouts are the same exactly when their bytes
//! are. The bytes are canonical, so they come out the same in every
//! process: stages in a fixed order whatever order they were given in, and
//! each stage's samplers in register order, each register naming the
//! sampler's place in the [`SamplerTable`] (one state may sit at two
//! registers, so nothing is sorted or merged). The bytes also carry the
//! table's checksum, so a layout built against another table is another
//! layout. A sampler the table lacks makes no layout: the
//! [`Missing`] error names it, and the caller keeps that pipeline out of the
//! native cache (and logs it: this crate does not log).
//!
//! **What the caller guarantees:** the root views come in the binding map's
//! order (N6 gives it), and the samplers' order is their registers.
//! **Not checked here:**
//! - the number of distinct static samplers and the 64-dword root signature
//!   budget: the D3D12 serializer, called after this piece, refuses them;
//! - one of our root parameters used twice, and compute beside graphics
//!   stages: the serializer cannot see either (an index is a position in
//!   its parameter array, and it knows no stages), so the piece that builds
//!   the signature from this layout must check them.
//!
//! The per-stage map is N6's binding map (ADR 0041, section 2); until N6
//! has its own crate, [`StageBindings`] is defined here, as the issue asks.
//! Pure Rust and std only: no graphics API type enters (ADR 0037). Written
//! for Porto from ADR 0041's text; no code is adapted from another source.

use crate::static_samplers::{Missing, SamplerState, SamplerTable};

/// The bytes' first four bytes.
pub const MAGIC: [u8; 4] = *b"PSBL";
/// The layout's byte format. A change to it changes every layout's
/// identity, so it moves with `TRANSLATOR_VERSION` (ADR 0041, section 3).
pub const VERSION: u32 = 1;

/// A shader stage, with the code its bytes use. The codes fix the order of
/// stages in the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    Vertex = 0,
    Hull = 1,
    Domain = 2,
    Geometry = 3,
    Pixel = 4,
    Amplification = 5,
    Mesh = 6,
    Compute = 7,
}

/// A root view as the binding map gives it: the title's root parameter
/// index (also the view's shader register) and our root parameter.
pub type RootView = (u32, u32);

/// What one stage of a pipeline binds, as the per-stage binding map gives
/// it. The root views come in the map's order, each with both numbers. The
/// samplers are by register: entry `n` is static sampler
/// register `s<n>` in space 0, and one state may sit at two registers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageBindings {
    pub stage: Stage,
    /// Our root parameter that holds the user data, and its size in dwords.
    pub user_data: Option<(u32, u32)>,
    pub root_cbvs: Vec<RootView>,
    pub root_srvs: Vec<RootView>,
    pub root_uavs: Vec<RootView>,
    pub samplers: Vec<SamplerState>,
}

/// Why no layout was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// A sampler the table lacks.
    Missing(Missing),
    /// The same stage given twice.
    DuplicateStage(Stage),
}

impl std::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LayoutError::Missing(m) => m.fmt(f),
            LayoutError::DuplicateStage(s) => write!(f, "stage {s:?} given twice"),
        }
    }
}

impl std::error::Error for LayoutError {}

impl From<Missing> for LayoutError {
    fn from(m: Missing) -> Self {
        LayoutError::Missing(m)
    }
}

/// One stage, its samplers replaced by their places in the table.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StageLayout {
    stage: Stage,
    user_data: Option<(u32, u32)>,
    root_cbvs: Vec<RootView>,
    root_srvs: Vec<RootView>,
    root_uavs: Vec<RootView>,
    /// By register: entry `n` is the place of register `s<n>`'s sampler.
    sampler_places: Vec<u32>,
}

/// A pipeline's binding layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingLayout {
    /// The checksum of the table the places point into.
    table: u64,
    /// Ascending by stage, each stage once.
    stages: Vec<StageLayout>,
}

impl BindingLayout {
    /// The layout of these stages, given in any order. Nothing is made if a
    /// sampler is missing from `table`; the table is never changed.
    pub fn build(stages: &[StageBindings], table: &SamplerTable) -> Result<Self, LayoutError> {
        let mut out = Vec::with_capacity(stages.len());
        for s in stages {
            let sampler_places = s
                .samplers
                .iter()
                .map(|sampler| table.place(sampler))
                .collect::<Result<Vec<u32>, Missing>>()?;
            out.push(StageLayout {
                stage: s.stage,
                user_data: s.user_data,
                root_cbvs: s.root_cbvs.clone(),
                root_srvs: s.root_srvs.clone(),
                root_uavs: s.root_uavs.clone(),
                sampler_places,
            });
        }
        out.sort_by_key(|s| s.stage);
        if let Some(w) = out.windows(2).find(|w| w[0].stage == w[1].stage) {
            return Err(LayoutError::DuplicateStage(w[0].stage));
        }
        Ok(Self {
            table: table.checksum(),
            stages: out,
        })
    }

    /// The bytes that identify the layout, little-endian: magic, version,
    /// the table's checksum (8 bytes), the stage count, then per stage its
    /// code, the user data (a flag, our root parameter and the dwords),
    /// three length-prefixed lists of root views (CBVs, SRVs, UAVs), each
    /// view as the title's index then ours, and a length-prefixed list of
    /// the sampler places by register.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC);
        put(&mut b, VERSION);
        b.extend_from_slice(&self.table.to_le_bytes());
        put_len(&mut b, self.stages.len());
        for s in &self.stages {
            put(&mut b, s.stage as u32);
            match s.user_data {
                Some((param, dwords)) => {
                    put(&mut b, 1);
                    put(&mut b, param);
                    put(&mut b, dwords);
                }
                None => {
                    put(&mut b, 0);
                    put(&mut b, 0);
                    put(&mut b, 0);
                }
            }
            for list in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
                put_len(&mut b, list.len());
                for &(title, ours) in list.iter() {
                    put(&mut b, title);
                    put(&mut b, ours);
                }
            }
            put_len(&mut b, s.sampler_places.len());
            for &place in &s.sampler_places {
                put(&mut b, place);
            }
        }
        b
    }
}

fn put(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn put_len(b: &mut Vec<u8>, n: usize) {
    put(b, u32::try_from(n).expect("a list under 2^32 entries"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(filter: u32) -> SamplerState {
        SamplerState::new(filter, [1, 1, 1], 0.0, 1, 0, 0, 0.0, f32::MAX)
    }

    fn table() -> SamplerTable {
        SamplerTable::build([sampler(0x55), sampler(0x15), sampler(0x01)])
    }

    fn stages() -> Vec<StageBindings> {
        vec![
            StageBindings {
                stage: Stage::Pixel,
                user_data: Some((0, 16)),
                root_cbvs: vec![(2, 1), (3, 2)],
                root_srvs: vec![(0, 3)],
                root_uavs: vec![],
                samplers: vec![sampler(0x55), sampler(0x01), sampler(0x01), sampler(0x15)],
            },
            StageBindings {
                stage: Stage::Vertex,
                user_data: Some((4, 8)),
                root_cbvs: vec![(1, 5)],
                root_srvs: vec![],
                root_uavs: vec![(4, 6)],
                samplers: vec![sampler(0x15)],
            },
        ]
    }

    #[test]
    fn the_order_of_stages_and_of_the_table_does_not_change_the_bytes() {
        let forward = BindingLayout::build(&stages(), &table()).unwrap();
        let mut reversed = stages();
        reversed.reverse();
        let other_table = SamplerTable::build([sampler(0x01), sampler(0x15), sampler(0x55)]);
        let backward = BindingLayout::build(&reversed, &other_table).unwrap();
        assert_eq!(forward.to_bytes(), backward.to_bytes());
    }

    #[test]
    fn the_samplers_registers_are_part_of_the_identity() {
        let bytes = |samplers: Vec<SamplerState>| {
            let mut s = stages();
            s[1].samplers = samplers;
            BindingLayout::build(&s, &table()).unwrap().to_bytes()
        };
        let (x, y) = (sampler(0x55), sampler(0x15));
        assert_ne!(bytes(vec![x, y]), bytes(vec![y, x]), "swapped registers");
        assert_ne!(
            bytes(vec![x, x]),
            bytes(vec![x]),
            "a state at two registers"
        );
        assert_eq!(bytes(vec![x, y]), bytes(vec![x, y]));
    }

    #[test]
    fn a_layout_against_another_table_is_another_layout() {
        // The extra sampler sorts last, so every used place stays the same:
        // only the table's checksum tells the two layouts apart.
        let a = BindingLayout::build(&stages(), &table()).unwrap();
        let bigger =
            SamplerTable::build([sampler(0x55), sampler(0x15), sampler(0x01), sampler(0x94)]);
        let b = BindingLayout::build(&stages(), &bigger).unwrap();
        assert_ne!(a.to_bytes(), b.to_bytes());
    }

    #[test]
    fn either_number_of_a_root_view_is_part_of_the_identity() {
        let a = BindingLayout::build(&stages(), &table()).unwrap();
        let mut title = stages();
        title[0].root_cbvs[0].0 = 7; // another register, the same parameter
        let mut ours = stages();
        ours[0].root_cbvs[0].1 = 7; // the same register, another parameter
        for other in [title, ours] {
            let b = BindingLayout::build(&other, &table()).unwrap();
            assert_ne!(a.to_bytes(), b.to_bytes());
        }
    }

    #[test]
    fn the_order_of_root_views_is_part_of_the_identity() {
        let a = BindingLayout::build(&stages(), &table()).unwrap();
        let mut other = stages();
        other[0].root_cbvs.reverse();
        let b = BindingLayout::build(&other, &table()).unwrap();
        assert_ne!(a.to_bytes(), b.to_bytes());
    }

    #[test]
    fn a_missing_sampler_makes_no_layout_and_is_named() {
        let mut with_absent = stages();
        let absent = sampler(0x94);
        with_absent[1].samplers.push(absent);
        let table = table();
        let before = table.clone();
        assert_eq!(
            BindingLayout::build(&with_absent, &table),
            Err(LayoutError::Missing(Missing(absent)))
        );
        assert_eq!(table, before);
    }

    #[test]
    fn a_stage_given_twice_is_refused() {
        let mut twice = stages();
        twice.push(twice[0].clone());
        assert_eq!(
            BindingLayout::build(&twice, &table()),
            Err(LayoutError::DuplicateStage(Stage::Pixel))
        );
    }

    #[test]
    fn no_user_data_and_a_zero_sized_user_data_differ() {
        let mut none = stages();
        none[0].user_data = None;
        let mut zero = stages();
        zero[0].user_data = Some((0, 0));
        let a = BindingLayout::build(&none, &table()).unwrap();
        let b = BindingLayout::build(&zero, &table()).unwrap();
        assert_ne!(a.to_bytes(), b.to_bytes());
    }
}
