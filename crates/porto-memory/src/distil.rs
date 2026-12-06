//! The page distiller on the CPU (piece P30, part of N9; porto#510).
//!
//! Converts one 64 KiB console page (`SW_64KB_S` texture macro tile, packed mip
//! tail, or page-pool buffer page) into the linear PC layout using the page
//! walk and layout rules measured in porto#459
//! (`crates/victory-gpu/src/distil_pages.rs`) and `final-memory.md` §4.3, with
//! coalesced horizontal runs in `detile_mip_from_page`. Pure Rust (`std` only),
//! no `unsafe`, and no platform graphics API types.
//!
//! Adapted and changed on 2026-12-04 from
//! <https://github.com/moesuito-dev/victory-native>, commit
//! `5bc9d866b514c8c6eb2389b6f44b89808f23bba3`, original path
//! `crates/victory-formats/src/texture.rs` (`MICRO_PATTERNS_S`,
//! `MICRO_256_2D_S`, `macro_tile_dim_64k`, `build_pattern_64k_s`, `spread`,
//! `extract_even_bits`, and the `SW_64KB_S` mip-tail coordinate math, restricted
//! here to 2D `SW_64KB_S` macro-tile and tail distillation). This file is
//! GPL-3.0-or-later.
//!
//! Upstream `texture.rs` derives its `GFX10_SW_256_S_RBPLUS` micro-tile tables
//! and addressing formulas from AMD's `addrlib` (Mesa, MIT licence), which
//! carries this notice:
//!
//! Copyright (C) 2007-2026 Advanced Micro Devices, Inc. All rights reserved.
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions: the above copyright notice and this permission
//! notice shall be included in all copies or substantial portions of the
//! Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED.

use std::sync::OnceLock;

/// Size of one console page pool page and one `SW_64KB_S` macro tile (64 KiB).
pub const PAGE_BYTES: usize = 64 << 10;

/// Row pitch alignment (in bytes) of the distilled PC image.
pub const ROW_PITCH_ALIGN: usize = 256;

/// Subresource offset alignment (in bytes) between mips of the distilled PC image.
pub const MIP_OFFSET_ALIGN: usize = 512;

const MAX_EXTENT: u32 = 1 << 14;
const MAX_MIPS: u32 = 16;
const MAX_BUFFER_BYTES: u64 = 16 << 30;
const BLOCK_LOG2_64K: u32 = 16;
const MAX_IN_TAIL_64K: u32 = BLOCK_LOG2_64K - 4; // 12

/// The 11 texture formats covered by porto#459.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    R8Unorm,
    R8G8Unorm,
    R8G8B8A8Unorm,
    R16G16B16A16Float,
    R32G32B32A32Float,
    R32Float,
    Bc1Unorm,
    Bc3Unorm,
    Bc4Unorm,
    Bc5Unorm,
    Bc7Unorm,
}

impl Format {
    /// All 11 formats measured in porto#459, in table order.
    pub const ALL: [Format; 11] = [
        Format::R8Unorm,
        Format::R8G8Unorm,
        Format::R8G8B8A8Unorm,
        Format::R16G16B16A16Float,
        Format::R32G32B32A32Float,
        Format::R32Float,
        Format::Bc1Unorm,
        Format::Bc3Unorm,
        Format::Bc4Unorm,
        Format::Bc5Unorm,
        Format::Bc7Unorm,
    ];

    /// Bytes per element (one texel, or one 4x4 block for block-compressed formats).
    pub const fn element_bytes(self) -> u32 {
        match self {
            Format::R8Unorm => 1,
            Format::R8G8Unorm => 2,
            Format::R8G8B8A8Unorm | Format::R32Float => 4,
            Format::R16G16B16A16Float | Format::Bc1Unorm | Format::Bc4Unorm => 8,
            Format::R32G32B32A32Float | Format::Bc3Unorm | Format::Bc5Unorm | Format::Bc7Unorm => {
                16
            }
        }
    }

    /// Texels per element side (`1` for uncompressed, `4` for 4x4 block compression).
    pub const fn block_side(self) -> u32 {
        match self {
            Format::Bc1Unorm
            | Format::Bc3Unorm
            | Format::Bc4Unorm
            | Format::Bc5Unorm
            | Format::Bc7Unorm => 4,
            _ => 1,
        }
    }

    /// Canonical format name from E8 / porto#459.
    pub const fn name(self) -> &'static str {
        match self {
            Format::R8Unorm => "R8_UNORM",
            Format::R8G8Unorm => "R8G8_UNORM",
            Format::R8G8B8A8Unorm => "R8G8B8A8_UNORM",
            Format::R16G16B16A16Float => "R16G16B16A16_FLOAT",
            Format::R32G32B32A32Float => "R32G32B32A32_FLOAT",
            Format::R32Float => "R32_FLOAT",
            Format::Bc1Unorm => "BC1_UNORM",
            Format::Bc3Unorm => "BC3_UNORM",
            Format::Bc4Unorm => "BC4_UNORM",
            Format::Bc5Unorm => "BC5_UNORM",
            Format::Bc7Unorm => "BC7_UNORM",
        }
    }
}

/// Texture dimension; only [`Dimension::Tex2d`] is covered by porto#459.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dimension {
    Tex1d,
    Tex2d,
    Tex3d,
}

/// Console swizzle mode (`ADDR_SW_*` numbering); only [`Swizzle::SW_64KB_S`] is covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Swizzle(pub u32);

impl Swizzle {
    pub const LINEAR: Swizzle = Swizzle(0);
    pub const SW_256B_S: Swizzle = Swizzle(1);
    pub const SW_256B_D: Swizzle = Swizzle(2);
    pub const SW_4KB_S: Swizzle = Swizzle(5);
    pub const SW_4KB_D: Swizzle = Swizzle(6);
    pub const SW_64KB_S: Swizzle = Swizzle(9);
    pub const SW_64KB_D: Swizzle = Swizzle(10);
    pub const SW_64KB_S_T: Swizzle = Swizzle(17);
    pub const SW_64KB_D_T: Swizzle = Swizzle(18);
    pub const SW_4KB_S_X: Swizzle = Swizzle(21);
    pub const SW_4KB_D_X: Swizzle = Swizzle(22);
    pub const SW_4KB_R_X: Swizzle = Swizzle(23);
    pub const SW_64KB_Z_X: Swizzle = Swizzle(24);
    pub const SW_64KB_S_X: Swizzle = Swizzle(25);
    pub const SW_64KB_D_X: Swizzle = Swizzle(26);
    pub const SW_64KB_R_X: Swizzle = Swizzle(27);
}

/// Description of a console texture to distil.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureDesc {
    pub dimension: Dimension,
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Array slices (or depth for 3D); only `1` is covered.
    pub depth_or_array: u32,
    pub mips: u32,
    /// MSAA sample count; only `1` is covered.
    pub samples: u32,
    pub format: Format,
    pub swizzle: Swizzle,
}

/// Explicit errors for unsupported layouts, sizes, or invalid distillation calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DistilError {
    /// A layout dimension, slice/sample count, or swizzle mode that #459 did not cover.
    UnsupportedLayout(&'static str),
    /// A texture or buffer size that is zero, exceeds limits, or is not whole macro tiles.
    InvalidSize(&'static str),
    /// `page_index` is outside `0..plan.page_count()`.
    InvalidPageIndex { index: usize, count: usize },
    /// Input console page slice was not `PAGE_BYTES` (64 KiB).
    InvalidPageSize { got: usize, expected: usize },
    /// Destination buffer or scratch slice is smaller than required.
    BufferTooSmall { got: usize, need: usize },
    /// Requested mip is not present or does not reside in the console mip tail.
    InvalidMip { mip: u32 },
}

impl std::fmt::Display for DistilError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DistilError::UnsupportedLayout(why) => write!(f, "unsupported layout: {why}"),
            DistilError::InvalidSize(why) => write!(f, "invalid size: {why}"),
            DistilError::InvalidPageIndex { index, count } => {
                write!(f, "page index {index} out of range (page count {count})")
            }
            DistilError::InvalidPageSize { got, expected } => {
                write!(f, "console page size {got} != expected {expected}")
            }
            DistilError::BufferTooSmall { got, need } => {
                write!(f, "buffer size {got} < needed {need}")
            }
            DistilError::InvalidMip { mip } => write!(f, "mip {mip} is invalid or not in tail"),
        }
    }
}

impl std::error::Error for DistilError {}

/// Placement and geometry of one mip level in the distilled PC image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MipInfo {
    pub mip: u32,
    pub width: u32,
    pub height: u32,
    pub element_width: u32,
    pub element_height: u32,
    pub pc_offset: usize,
    pub pc_row_pitch: usize,
    pub pc_bytes: usize,
    pub in_tail: bool,
    pub tail_x: u32,
    pub tail_y: u32,
}

/// Role of one 64 KiB console page in the resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRole {
    /// One 64 KiB macro tile of standard mip `mip` at tile grid coordinates `(tile_x, tile_y)`.
    Block { mip: u32, tile_x: u32, tile_y: u32 },
    /// Page 0 holding the packed mip tail (`first_tail_mip..mips`), distilled as one unit.
    Tail { first_mip: u32, mip_count: u32 },
    /// Identity-copied buffer page covering `[pc_offset .. pc_offset + copy_bytes]`.
    Buffer { pc_offset: usize, copy_bytes: usize },
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Block { mip: u32, tile_x: u32, tile_y: u32 },
    Tail,
}

/// Precomputed distillation plan for a single console texture or buffer.
#[derive(Clone, Debug)]
pub struct DistilPlan {
    kind: PlanKind,
    steps: Vec<Step>,
    pc_bytes: usize,
    console_bytes: u64,
}

#[derive(Clone, Debug)]
enum PlanKind {
    Texture {
        element_bytes: usize,
        macro_w: u32,
        macro_h: u32,
        first_tail_mip: u32,
        mips: Vec<MipInfo>,
        pattern: &'static SwizzlePattern,
    },
    Buffer {
        page_count: usize,
    },
}

impl DistilPlan {
    /// Builds a distillation plan for a 2D `SW_64KB_S` console texture.
    pub fn texture(desc: &TextureDesc) -> Result<Self, DistilError> {
        if desc.dimension != Dimension::Tex2d {
            return Err(DistilError::UnsupportedLayout(
                "only 2D textures are covered by #459",
            ));
        }
        if desc.depth_or_array != 1 {
            return Err(DistilError::UnsupportedLayout(
                "arrays and 3D slices are not covered by #459",
            ));
        }
        if desc.samples != 1 {
            return Err(DistilError::UnsupportedLayout(
                "multisampled textures are not covered by #459",
            ));
        }
        if desc.swizzle != Swizzle::SW_64KB_S {
            return Err(DistilError::UnsupportedLayout(
                "only SW_64KB_S is covered by #459",
            ));
        }
        if desc.width == 0
            || desc.height == 0
            || desc.width > MAX_EXTENT
            || desc.height > MAX_EXTENT
        {
            return Err(DistilError::InvalidSize(
                "width and height must be in 1..=16384",
            ));
        }
        let max_chain = 32 - desc.width.max(desc.height).leading_zeros();
        if desc.mips == 0 || desc.mips > MAX_MIPS || desc.mips > max_chain {
            return Err(DistilError::InvalidSize(
                "mip count is zero or exceeds texture chain",
            ));
        }

        let block_side = desc.format.block_side();
        if block_side == 4 && (!desc.width.is_multiple_of(4) || !desc.height.is_multiple_of(4)) {
            return Err(DistilError::InvalidSize(
                "block-compressed mip 0 must be a multiple of 4x4 texels",
            ));
        }

        let eb = desc.format.element_bytes();
        let element_log2 = eb.trailing_zeros();
        let [macro_w, macro_h] = macro_tile_dim_64k(element_log2);
        let tail_max_w = macro_w >> 1;
        let tail_max_h = macro_h;

        // Locate the first tail mip (matching addrlib / victory-formats Layout::tiled).
        let mut first_tail_mip = desc.mips;
        if desc.mips > 1 {
            for mip in 0..desc.mips {
                let ew = elem_dim(desc.width, mip, block_side);
                let eh = elem_dim(desc.height, mip, block_side);
                // Kept for parity with texture.rs (always true for 2D 64 KiB, max 9 mips).
                if ew <= tail_max_w && eh <= tail_max_h && (desc.mips - mip) <= MAX_IN_TAIL_64K {
                    first_tail_mip = mip;
                    break;
                }
            }
        }

        // Verify that every standard mip is a grid of whole 64 KiB macro tiles
        // with nothing to clip at the edge (matching distil_pages.rs).
        let mut standard_tiles: Vec<(u32, u32, u32)> = Vec::new();
        for mip in 0..first_tail_mip {
            let ew = elem_dim(desc.width, mip, block_side);
            let eh = elem_dim(desc.height, mip, block_side);
            if !ew.is_multiple_of(macro_w) || !eh.is_multiple_of(macro_h) {
                return Err(DistilError::InvalidSize(
                    "standard mip is not a whole multiple of 64 KiB macro tiles",
                ));
            }
            standard_tiles.push((mip, ew / macro_w, eh / macro_h));
        }

        // Build MipInfo records (mip 0..mips in PC order) and place pages in
        // ascending console address order (tail block at page 0, then smallest
        // standard mip up to mip 0).
        let micro = MICRO_256_2D_S[element_log2 as usize];
        let mut mips = Vec::with_capacity(desc.mips as usize);
        let mut pc_offset = 0usize;
        for mip in 0..desc.mips {
            let ew = elem_dim(desc.width, mip, block_side);
            let eh = elem_dim(desc.height, mip, block_side);
            let pc_row_pitch = (ew as usize * eb as usize).next_multiple_of(ROW_PITCH_ALIGN);
            let pc_bytes = pc_row_pitch
                .checked_mul(eh as usize)
                .ok_or(DistilError::InvalidSize("PC mip byte size overflow"))?;
            let aligned_mip_bytes = pc_bytes.next_multiple_of(MIP_OFFSET_ALIGN);

            let in_tail = mip >= first_tail_mip;
            let (tail_x, tail_y) = if in_tail {
                let m = MAX_IN_TAIL_64K - 1 - (mip - first_tail_mip);
                let offset = if m > 6 { 16u32 << m } else { m << 8 };
                let x_micro = extract_even_bits(offset >> 9);
                let y_micro = extract_even_bits(offset >> 8);
                (x_micro * micro[0], y_micro * micro[1])
            } else {
                (0, 0)
            };

            mips.push(MipInfo {
                mip,
                width: (desc.width >> mip).max(1),
                height: (desc.height >> mip).max(1),
                element_width: ew,
                element_height: eh,
                pc_offset,
                pc_row_pitch,
                pc_bytes,
                in_tail,
                tail_x,
                tail_y,
            });
            pc_offset = pc_offset
                .checked_add(aligned_mip_bytes)
                .ok_or(DistilError::InvalidSize("PC image byte size overflow"))?;
        }

        let mut steps = Vec::new();
        if first_tail_mip < desc.mips {
            steps.push(Step::Tail);
        }
        for &(mip, tiles_x, tiles_y) in standard_tiles.iter().rev() {
            for tile_y in 0..tiles_y {
                for tile_x in 0..tiles_x {
                    steps.push(Step::Block {
                        mip,
                        tile_x,
                        tile_y,
                    });
                }
            }
        }

        let console_bytes = (steps.len() as u64)
            .checked_mul(PAGE_BYTES as u64)
            .ok_or(DistilError::InvalidSize("console byte size overflow"))?;

        Ok(Self {
            kind: PlanKind::Texture {
                element_bytes: eb as usize,
                macro_w,
                macro_h,
                first_tail_mip,
                mips,
                pattern: shared_pattern_64k_s(element_log2),
            },
            steps,
            pc_bytes: pc_offset,
            console_bytes,
        })
    }

    /// Builds an identity distillation plan for a page-pool buffer of `byte_len` bytes.
    pub fn buffer(byte_len: u64) -> Result<Self, DistilError> {
        if byte_len == 0 {
            return Err(DistilError::InvalidSize(
                "buffer byte length must be non-zero",
            ));
        }
        if byte_len > MAX_BUFFER_BYTES {
            return Err(DistilError::InvalidSize(
                "buffer byte length exceeds 16 GiB limit",
            ));
        }
        let pc_bytes = usize::try_from(byte_len)
            .map_err(|_| DistilError::InvalidSize("buffer size exceeds host address space"))?;
        let page_count = pc_bytes.div_ceil(PAGE_BYTES);
        Ok(Self {
            kind: PlanKind::Buffer { page_count },
            steps: Vec::new(),
            pc_bytes,
            console_bytes: byte_len,
        })
    }

    fn buffer_page_span(
        pc_bytes: usize,
        page_count: usize,
        page_index: usize,
    ) -> Option<(usize, usize)> {
        if page_index >= page_count {
            return None;
        }
        let pc_offset = page_index * PAGE_BYTES;
        let copy_bytes = (pc_bytes - pc_offset).min(PAGE_BYTES);
        Some((pc_offset, copy_bytes))
    }

    /// Number of 64 KiB console pages in this plan.
    pub fn page_count(&self) -> usize {
        match &self.kind {
            PlanKind::Texture { .. } => self.steps.len(),
            PlanKind::Buffer { page_count } => *page_count,
        }
    }

    /// Total console size in bytes.
    pub fn console_bytes(&self) -> u64 {
        self.console_bytes
    }

    /// Minimum size (in bytes) required for the distilled PC output buffer.
    pub fn pc_bytes(&self) -> usize {
        self.pc_bytes
    }

    /// Whether this plan is a buffer (identity distil).
    pub fn is_buffer(&self) -> bool {
        matches!(self.kind, PlanKind::Buffer { .. })
    }

    /// Whether this texture packs small mips into a single mip-tail page at index 0.
    pub fn has_mip_tail(&self) -> bool {
        match &self.kind {
            PlanKind::Texture {
                first_tail_mip,
                mips,
                ..
            } => (*first_tail_mip as usize) < mips.len(),
            PlanKind::Buffer { .. } => false,
        }
    }

    /// Index of the first mip in the packed tail, `Some(mips.len())` if there is
    /// no tail, or `None` for a buffer.
    pub fn first_tail_mip(&self) -> Option<u32> {
        match &self.kind {
            PlanKind::Texture { first_tail_mip, .. } => Some(*first_tail_mip),
            PlanKind::Buffer { .. } => None,
        }
    }

    /// Per-mip PC layout information (empty for buffers).
    pub fn mips(&self) -> &[MipInfo] {
        match &self.kind {
            PlanKind::Texture { mips, .. } => mips,
            PlanKind::Buffer { .. } => &[],
        }
    }

    /// Describes what console page `page_index` contains.
    pub fn page_role(&self, page_index: usize) -> Option<PageRole> {
        match &self.kind {
            PlanKind::Buffer { page_count } => {
                let (pc_offset, copy_bytes) =
                    Self::buffer_page_span(self.pc_bytes, *page_count, page_index)?;
                Some(PageRole::Buffer {
                    pc_offset,
                    copy_bytes,
                })
            }
            PlanKind::Texture {
                first_tail_mip,
                mips,
                ..
            } => {
                let step = *self.steps.get(page_index)?;
                Some(match step {
                    Step::Block {
                        mip,
                        tile_x,
                        tile_y,
                    } => PageRole::Block {
                        mip,
                        tile_x,
                        tile_y,
                    },
                    Step::Tail => PageRole::Tail {
                        first_mip: *first_tail_mip,
                        mip_count: mips.len() as u32 - *first_tail_mip,
                    },
                })
            }
        }
    }

    /// Distils a single 64 KiB console page (`page_index`) into `out`.
    ///
    /// - For a standard block page, writes that macro tile's rows into its mip.
    /// - For the mip-tail page (`page_index == 0` when `has_mip_tail()`), distils
    ///   every tail mip as one unit.
    /// - For a buffer page, copies its bytes unchanged.
    ///
    /// Each page writes to a disjoint slice of `out`, so pages distilled in any
    /// order produce the exact same output texture.
    pub fn distil_page(
        &self,
        page_index: usize,
        console_page: &[u8],
        out: &mut [u8],
    ) -> Result<(), DistilError> {
        let mut scratch = [0u8; PAGE_BYTES];
        self.distil_page_with_scratch(page_index, console_page, out, &mut scratch)
    }

    /// Like [`DistilPlan::distil_page`], reusing a caller-supplied `PAGE_BYTES`
    /// scratch buffer instead of allocating one on the stack per call.
    pub fn distil_page_with_scratch(
        &self,
        page_index: usize,
        console_page: &[u8],
        out: &mut [u8],
        scratch: &mut [u8],
    ) -> Result<(), DistilError> {
        let count = self.page_count();
        if page_index >= count {
            return Err(DistilError::InvalidPageIndex {
                index: page_index,
                count,
            });
        }
        if console_page.len() != PAGE_BYTES {
            return Err(DistilError::InvalidPageSize {
                got: console_page.len(),
                expected: PAGE_BYTES,
            });
        }
        if out.len() < self.pc_bytes {
            return Err(DistilError::BufferTooSmall {
                got: out.len(),
                need: self.pc_bytes,
            });
        }
        if scratch.len() < PAGE_BYTES {
            return Err(DistilError::BufferTooSmall {
                got: scratch.len(),
                need: PAGE_BYTES,
            });
        }

        match &self.kind {
            PlanKind::Buffer { page_count } => {
                let (pc_offset, copy_bytes) =
                    Self::buffer_page_span(self.pc_bytes, *page_count, page_index)
                        .expect("page_index checked against page_count");
                out[pc_offset..pc_offset + copy_bytes].copy_from_slice(&console_page[..copy_bytes]);
                Ok(())
            }
            PlanKind::Texture {
                element_bytes,
                macro_w,
                macro_h,
                first_tail_mip,
                mips,
                pattern,
            } => match self.steps[page_index] {
                Step::Tail => {
                    for m in &mips[*first_tail_mip as usize..] {
                        detile_mip_from_page(
                            pattern,
                            *element_bytes,
                            console_page,
                            m.tail_x,
                            m.tail_y,
                            m.element_width,
                            m.element_height,
                            &mut out[m.pc_offset..m.pc_offset + m.pc_bytes],
                            m.pc_row_pitch,
                        );
                    }
                    Ok(())
                }
                Step::Block {
                    mip,
                    tile_x,
                    tile_y,
                } => {
                    let m = &mips[mip as usize];
                    let eb = *element_bytes;
                    let per_row = *macro_w as usize * eb;
                    detile_mip_from_page(
                        pattern,
                        eb,
                        console_page,
                        0,
                        0,
                        *macro_w,
                        *macro_h,
                        &mut scratch[..PAGE_BYTES],
                        per_row,
                    );
                    let col_byte = tile_x as usize * per_row;
                    let row_start = tile_y as usize * *macro_h as usize;
                    for row in 0..*macro_h as usize {
                        let dst = m.pc_offset + (row_start + row) * m.pc_row_pitch + col_byte;
                        out[dst..dst + per_row]
                            .copy_from_slice(&scratch[row * per_row..(row + 1) * per_row]);
                    }
                    Ok(())
                }
            },
        }
    }

    /// Distils a single mip from the packed mip-tail page (page 0) into a
    /// standalone tile buffer, for drivers that pack fewer mips than the console.
    pub fn distil_tail_mip(
        &self,
        mip: u32,
        tail_page: &[u8],
        mip_out: &mut [u8],
        row_pitch: usize,
    ) -> Result<(), DistilError> {
        let PlanKind::Texture {
            element_bytes,
            mips,
            pattern,
            ..
        } = &self.kind
        else {
            return Err(DistilError::InvalidMip { mip });
        };
        let Some(m) = mips.get(mip as usize).filter(|m| m.in_tail) else {
            return Err(DistilError::InvalidMip { mip });
        };
        if tail_page.len() != PAGE_BYTES {
            return Err(DistilError::InvalidPageSize {
                got: tail_page.len(),
                expected: PAGE_BYTES,
            });
        }
        let active_row_bytes = m.element_width as usize * *element_bytes;
        if row_pitch < active_row_bytes {
            return Err(DistilError::BufferTooSmall {
                got: row_pitch,
                need: active_row_bytes,
            });
        }
        let need = (m.element_height as usize - 1)
            .checked_mul(row_pitch)
            .and_then(|o| o.checked_add(active_row_bytes))
            .ok_or(DistilError::InvalidSize("mip output slice overflow"))?;
        if mip_out.len() < need {
            return Err(DistilError::BufferTooSmall {
                got: mip_out.len(),
                need,
            });
        }
        detile_mip_from_page(
            pattern,
            *element_bytes,
            tail_page,
            m.tail_x,
            m.tail_y,
            m.element_width,
            m.element_height,
            mip_out,
            row_pitch,
        );
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn detile_mip_from_page(
    pattern: &SwizzlePattern,
    element_bytes: usize,
    page: &[u8],
    base_x: u32,
    base_y: u32,
    elem_w: u32,
    elem_h: u32,
    linear_out: &mut [u8],
    row_pitch: usize,
) {
    let bx = base_x as usize;
    let by = base_y as usize;
    let w = elem_w as usize;

    // Coalesce contiguous horizontal runs of elements inside the 64 KiB page;
    // the row term contributes a single base offset per scanline.
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    let mut first_linear = 0usize;
    let mut first_tiled = pattern.x[bx] as usize;
    for x in 1..w {
        let tiled = pattern.x[bx + x] as usize;
        let linear = x * element_bytes;
        if tiled != first_tiled + (linear - first_linear) {
            runs.push((first_tiled, first_linear, linear - first_linear));
            first_tiled = tiled;
            first_linear = linear;
        }
    }
    runs.push((first_tiled, first_linear, w * element_bytes - first_linear));

    for y in 0..elem_h as usize {
        let tiled_row = pattern.y[by + y] as usize;
        let linear_row = y * row_pitch;
        for &(tiled_col, linear_col, len) in &runs {
            let src = tiled_row + tiled_col;
            let dst = linear_row + linear_col;
            linear_out[dst..dst + len].copy_from_slice(&page[src..src + len]);
        }
    }
}

fn elem_dim(texels: u32, mip: u32, block_side: u32) -> u32 {
    (texels >> mip).max(1).div_ceil(block_side)
}

fn macro_tile_dim_64k(element_log2: u32) -> [u32; 2] {
    let elements_log2 = BLOCK_LOG2_64K - element_log2;
    let w = elements_log2.div_ceil(2);
    [1 << w, 1 << (elements_log2 - w)]
}

fn extract_even_bits(shifted: u32) -> u32 {
    (0..6).map(|b| ((shifted >> (2 * b)) & 1) << b).sum()
}

/// 256-byte micro-tile dimensions (in elements) by log2 element size for thin S.
const MICRO_256_2D_S: [[u32; 2]; 5] = [[16, 16], [16, 8], [8, 8], [8, 4], [4, 4]];

/// 256-byte micro-tile patterns for thin S (`GFX10_SW_256_S_RBPLUS`), by log2 element size.
const MICRO_PATTERNS_S: [&[u8; 16]; 5] = [
    b"x0x1x2x3y0y1y2y3",
    b"--x0x1x2y0y1y2x3",
    b"----x0x1y0y1y2x2",
    b"------x0y0y1x1x2",
    b"--------y0y1x0x1",
];

#[derive(Debug)]
struct SwizzlePattern {
    x: Vec<u32>,
    y: Vec<u32>,
}

fn build_pattern_64k_s(element_log2: u32) -> SwizzlePattern {
    let mut axes: [Vec<u32>; 2] = Default::default();
    let micro = MICRO_PATTERNS_S[element_log2 as usize];
    for bit in 0..8u32 {
        let axis = match micro[2 * bit as usize] {
            b'x' => 0,
            b'y' => 1,
            _ => continue,
        };
        let index = usize::from(micro[2 * bit as usize + 1] - b'0');
        if axes[axis].len() <= index {
            axes[axis].resize(index + 1, 0);
        }
        axes[axis][index] = bit;
    }
    for (bit, &axis) in (8..BLOCK_LOG2_64K).zip([1usize, 0].iter().cycle()) {
        axes[axis].push(bit);
    }
    SwizzlePattern {
        x: spread(&axes[0]),
        y: spread(&axes[1]),
    }
}

fn spread(bits: &[u32]) -> Vec<u32> {
    (0..1u32 << bits.len())
        .map(|c| {
            bits.iter()
                .enumerate()
                .map(|(i, &to)| ((c >> i) & 1) << to)
                .sum()
        })
        .collect()
}

fn shared_pattern_64k_s(element_log2: u32) -> &'static SwizzlePattern {
    static PATTERNS: [OnceLock<SwizzlePattern>; 5] = [const { OnceLock::new() }; 5];
    PATTERNS[element_log2 as usize].get_or_init(|| build_pattern_64k_s(element_log2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fnv1a64(bytes: &[u8]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    /// Same deterministic synthetic byte pattern as `distil_pages.rs`.
    fn synthetic(bytes: usize) -> Vec<u8> {
        (0..bytes)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect()
    }

    fn distil_in_order(plan: &DistilPlan, console: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; plan.pc_bytes()];
        let mut scratch = [0u8; PAGE_BYTES];
        for page in 0..plan.page_count() {
            let start = page * PAGE_BYTES;
            plan.distil_page_with_scratch(
                page,
                &console[start..start + PAGE_BYTES],
                &mut out,
                &mut scratch,
            )
            .unwrap();
        }
        out
    }

    /// Done when #1: all 11 formats of porto#459 match reference FNV-1a checksums
    /// computed in the bench (`victory-formats::texture::Layout::detile`) from
    /// 512x512 10-mip synthetic textures.
    #[test]
    fn all_11_formats_match_bench_reference_checksums() {
        let expected: [(Format, usize, usize, u32, u64); 11] = [
            (Format::R8Unorm, 6, 393_216, 2, 0xfaf8_d253_af02_c099),
            (Format::R8G8Unorm, 11, 720_896, 2, 0x2af6_f5f4_9679_ebcd),
            (
                Format::R8G8B8A8Unorm,
                22,
                1_409_024,
                3,
                0xed35_1b05_54f8_d464,
            ),
            (
                Format::R16G16B16A16Float,
                43,
                2_801_664,
                3,
                0x22fc_6495_e415_f723,
            ),
            (
                Format::R32G32B32A32Float,
                86,
                5_595_136,
                4,
                0xe947_56ed_6aac_9065,
            ),
            (Format::R32Float, 22, 1_409_024, 3, 0xed35_1b05_54f8_d464),
            (Format::Bc1Unorm, 3, 181_248, 1, 0x3b1a_e223_3908_e71e),
            (Format::Bc3Unorm, 6, 353_280, 2, 0xda41_89d6_a79b_a474),
            (Format::Bc4Unorm, 3, 181_248, 1, 0x3b1a_e223_3908_e71e),
            (Format::Bc5Unorm, 6, 353_280, 2, 0xda41_89d6_a79b_a474),
            (Format::Bc7Unorm, 6, 353_280, 2, 0xda41_89d6_a79b_a474),
        ];

        for (format, pages, pc_bytes, tail_from, want_hash) in expected {
            let plan = DistilPlan::texture(&TextureDesc {
                dimension: Dimension::Tex2d,
                width: 512,
                height: 512,
                depth_or_array: 1,
                mips: 10,
                samples: 1,
                format,
                swizzle: Swizzle::SW_64KB_S,
            })
            .unwrap();
            assert_eq!(plan.page_count(), pages, "{}", format.name());
            assert_eq!(plan.pc_bytes(), pc_bytes, "{}", format.name());
            assert_eq!(plan.first_tail_mip(), Some(tail_from), "{}", format.name());
            assert!(plan.has_mip_tail(), "{}", format.name());

            let console = synthetic(plan.console_bytes() as usize);
            let got = distil_in_order(&plan, &console);
            assert_eq!(
                fnv1a64(&got),
                want_hash,
                "checksum mismatch for {}",
                format.name()
            );
        }

        // Additional sizes (256x256, 1024x1024, non-square 1024x512,
        // tail-only 64x64, single-mip 128x128).
        let extra = [
            (
                Format::R8G8B8A8Unorm,
                256,
                256,
                9,
                6,
                360_448,
                2,
                0xd51f_8926_ac3a_c6e4,
            ),
            (
                Format::Bc7Unorm,
                1024,
                1024,
                11,
                22,
                1_401_856,
                3,
                0xb6f2_32d7_0d07_e274,
            ),
            (
                Format::R8G8Unorm,
                1024,
                512,
                11,
                22,
                1_409_536,
                3,
                0x1943_1f58_a8fa_083d,
            ),
            (
                Format::Bc1Unorm,
                1024,
                512,
                11,
                6,
                353_792,
                2,
                0xcc51_4bf2_ab8d_8630,
            ),
            (
                Format::R8Unorm,
                64,
                64,
                7,
                1,
                32_768,
                0,
                0xf13a_2017_2472_3dde,
            ),
            (
                Format::R8G8B8A8Unorm,
                128,
                128,
                1,
                1,
                65_536,
                1,
                0x48b1_6f29_a7a8_a865,
            ),
        ];
        for (format, w, h, mips, pages, pc_bytes, tail_from, want_hash) in extra {
            let plan = DistilPlan::texture(&TextureDesc {
                dimension: Dimension::Tex2d,
                width: w,
                height: h,
                depth_or_array: 1,
                mips,
                samples: 1,
                format,
                swizzle: Swizzle::SW_64KB_S,
            })
            .unwrap();
            assert_eq!(
                (plan.page_count(), plan.pc_bytes(), plan.first_tail_mip()),
                (pages, pc_bytes, Some(tail_from))
            );
            let console = synthetic(plan.console_bytes() as usize);
            let got = distil_in_order(&plan, &console);
            assert_eq!(
                fnv1a64(&got),
                want_hash,
                "{} {w}x{h} m{mips}",
                format.name()
            );
        }
    }

    /// Done when #2a: the mip tail comes out as one unit when page 0 is distilled,
    /// and individual tail mips can also be extracted from the same page 0.
    #[test]
    fn mip_tail_comes_out_as_one_unit() {
        let plan = DistilPlan::texture(&TextureDesc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 512,
            depth_or_array: 1,
            mips: 10,
            samples: 1,
            format: Format::Bc7Unorm,
            swizzle: Swizzle::SW_64KB_S,
        })
        .unwrap();
        assert_eq!(
            plan.page_role(0),
            Some(PageRole::Tail {
                first_mip: 2,
                mip_count: 8,
            })
        );

        let console = synthetic(plan.console_bytes() as usize);
        let full = distil_in_order(&plan, &console);

        // Distil ONLY page 0 into a fresh zeroed buffer: all tail mips (2..10)
        // must match the full texture, while standard mips (0..2) remain untouched.
        let mut tail_only = vec![0u8; plan.pc_bytes()];
        plan.distil_page(0, &console[..PAGE_BYTES], &mut tail_only)
            .unwrap();

        let mip2 = plan.mips()[2];
        assert!(tail_only[..mip2.pc_offset].iter().all(|&b| b == 0));
        assert_eq!(tail_only[mip2.pc_offset..], full[mip2.pc_offset..]);

        // Also check extracting each tail mip individually from page 0.
        for m in &plan.mips()[2..] {
            let mut single = vec![0u8; m.pc_bytes];
            plan.distil_tail_mip(m.mip, &console[..PAGE_BYTES], &mut single, m.pc_row_pitch)
                .unwrap();
            assert_eq!(
                single,
                full[m.pc_offset..m.pc_offset + m.pc_bytes],
                "tail mip {} differs when extracted standalone",
                m.mip
            );
        }
    }

    /// Done when #2b: a buffer from the page pool comes out unchanged (identity distil),
    /// regardless of page order.
    #[test]
    fn buffer_comes_out_unchanged() {
        for size in [
            1u64,
            4096,
            PAGE_BYTES as u64,
            (3 * PAGE_BYTES + 1234) as u64,
        ] {
            let plan = DistilPlan::buffer(size).unwrap();
            assert!(plan.is_buffer());
            assert!(!plan.has_mip_tail());
            assert_eq!(plan.pc_bytes(), size as usize);
            assert_eq!(plan.console_bytes(), size);

            let input = synthetic(size as usize);
            let mut padded_pages = vec![0u8; plan.page_count() * PAGE_BYTES];
            padded_pages[..input.len()].copy_from_slice(&input);

            let mut out = vec![0u8; plan.pc_bytes()];
            for page in (0..plan.page_count()).rev() {
                let start = page * PAGE_BYTES;
                plan.distil_page(page, &padded_pages[start..start + PAGE_BYTES], &mut out)
                    .unwrap();
            }
            assert_eq!(out, input, "identity distil failed for buffer size {size}");
        }
    }

    /// Done when #3: distilling pages in any order produces the exact same texture.
    #[test]
    fn pages_in_any_order_give_the_same_texture() {
        for format in Format::ALL {
            let plan = DistilPlan::texture(&TextureDesc {
                dimension: Dimension::Tex2d,
                width: 512,
                height: 512,
                depth_or_array: 1,
                mips: 10,
                samples: 1,
                format,
                swizzle: Swizzle::SW_64KB_S,
            })
            .unwrap();
            let console = synthetic(plan.console_bytes() as usize);
            let forward = distil_in_order(&plan, &console);

            // Reverse order
            let mut reverse = vec![0u8; plan.pc_bytes()];
            for page in (0..plan.page_count()).rev() {
                let start = page * PAGE_BYTES;
                plan.distil_page(page, &console[start..start + PAGE_BYTES], &mut reverse)
                    .unwrap();
            }
            assert_eq!(reverse, forward, "{}: reverse order", format.name());

            // Seeded permutation (deterministic LCG shuffle)
            let mut order: Vec<usize> = (0..plan.page_count()).collect();
            let mut rng = 0x9e37_79b9_7f4a_7c15u64 ^ format.element_bytes() as u64;
            for i in (1..order.len()).rev() {
                rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let j = (rng as usize) % (i + 1);
                order.swap(i, j);
            }
            let mut shuffled = vec![0u8; plan.pc_bytes()];
            for page in order {
                let start = page * PAGE_BYTES;
                plan.distil_page(page, &console[start..start + PAGE_BYTES], &mut shuffled)
                    .unwrap();
            }
            assert_eq!(shuffled, forward, "{}: shuffled order", format.name());
        }
    }

    /// Done when #4: every layout and size that #459 did not cover returns an explicit error.
    #[test]
    fn unsupported_sizes_and_layouts_return_errors() {
        let valid = TextureDesc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 512,
            depth_or_array: 1,
            mips: 10,
            samples: 1,
            format: Format::R8G8B8A8Unorm,
            swizzle: Swizzle::SW_64KB_S,
        };

        // Unsupported swizzles (LINEAR, display, XOR, 4KB, 256B, unknown).
        for swizzle in [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_4KB_S,
            Swizzle::SW_64KB_D,
            Swizzle::SW_64KB_S_T,
            Swizzle::SW_64KB_S_X,
            Swizzle::SW_64KB_D_X,
            Swizzle::SW_64KB_R_X,
            Swizzle(99),
        ] {
            let err = DistilPlan::texture(&TextureDesc { swizzle, ..valid }).unwrap_err();
            assert!(
                matches!(err, DistilError::UnsupportedLayout(_)),
                "{swizzle:?} -> {err:?}"
            );
        }

        // Unsupported dimensions, arrays, and MSAA.
        for dimension in [Dimension::Tex1d, Dimension::Tex3d] {
            assert!(matches!(
                DistilPlan::texture(&TextureDesc { dimension, ..valid }),
                Err(DistilError::UnsupportedLayout(_))
            ));
        }
        assert!(matches!(
            DistilPlan::texture(&TextureDesc {
                depth_or_array: 2,
                ..valid
            }),
            Err(DistilError::UnsupportedLayout(_))
        ));
        assert!(matches!(
            DistilPlan::texture(&TextureDesc {
                samples: 4,
                ..valid
            }),
            Err(DistilError::UnsupportedLayout(_))
        ));

        // Invalid sizes: zero, over 16384, invalid mips, partial macro tiles, partial BC blocks.
        for bad in [
            TextureDesc { width: 0, ..valid },
            TextureDesc { height: 0, ..valid },
            TextureDesc {
                width: 32768,
                mips: 1,
                ..valid
            },
            TextureDesc { mips: 0, ..valid },
            TextureDesc { mips: 11, ..valid },
            TextureDesc {
                width: 300,
                height: 300,
                mips: 1,
                ..valid
            },
            TextureDesc {
                width: 64,
                height: 64,
                mips: 1,
                ..valid
            },
            TextureDesc {
                width: 192,
                height: 128,
                mips: 8,
                ..valid
            },
            TextureDesc {
                width: 1024,
                height: 512,
                mips: 11,
                format: Format::Bc7Unorm,
                ..valid
            },
            TextureDesc {
                width: 258,
                height: 256,
                mips: 1,
                format: Format::Bc7Unorm,
                ..valid
            },
        ] {
            assert!(
                matches!(DistilPlan::texture(&bad), Err(DistilError::InvalidSize(_))),
                "expected InvalidSize for {bad:?}"
            );
        }

        // Tail-only block-compressed texture whose mip 0 is not a multiple of 4x4 texels.
        assert!(matches!(
            DistilPlan::texture(&TextureDesc {
                width: 30,
                height: 30,
                mips: 2,
                format: Format::Bc7Unorm,
                ..valid
            }),
            Err(DistilError::InvalidSize(_))
        ));

        // Zero-length and oversized buffers return errors instead of allocating/aborting.
        for bad_len in [0u64, (16u64 << 30) + 1, 1u64 << 46, u64::MAX] {
            assert!(
                matches!(
                    DistilPlan::buffer(bad_len),
                    Err(DistilError::InvalidSize(_))
                ),
                "expected InvalidSize for buffer({bad_len})"
            );
        }

        // Runtime call boundary checks.
        let plan = DistilPlan::texture(&valid).unwrap();
        let page = vec![0u8; PAGE_BYTES];
        let mut out = vec![0u8; plan.pc_bytes()];
        let mut short_scratch = [0u8; PAGE_BYTES - 1];
        assert!(matches!(
            plan.distil_page(plan.page_count(), &page, &mut out),
            Err(DistilError::InvalidPageIndex { .. })
        ));
        assert!(matches!(
            plan.distil_page(0, &page[..PAGE_BYTES - 1], &mut out),
            Err(DistilError::InvalidPageSize { .. })
        ));
        assert!(matches!(
            plan.distil_page(0, &page, &mut out[..plan.pc_bytes() - 1]),
            Err(DistilError::BufferTooSmall { .. })
        ));
        assert!(matches!(
            plan.distil_page_with_scratch(0, &page, &mut out, &mut short_scratch),
            Err(DistilError::BufferTooSmall { .. })
        ));
        assert!(matches!(
            plan.distil_tail_mip(0, &page, &mut out, 256),
            Err(DistilError::InvalidMip { mip: 0 })
        ));

        // distil_tail_mip boundary checks on a real tail mip (mip 3 of 512x512 RGBA8 is 64x64,
        // active_row_bytes = 256).
        let tail_mip = plan.first_tail_mip().unwrap();
        let mut tail_out = vec![0u8; 64 * 256];
        assert!(matches!(
            plan.distil_tail_mip(tail_mip, &page[..PAGE_BYTES - 1], &mut tail_out, 256),
            Err(DistilError::InvalidPageSize { .. })
        ));
        assert!(matches!(
            plan.distil_tail_mip(tail_mip, &page, &mut tail_out, 255),
            Err(DistilError::BufferTooSmall { .. })
        ));
        assert!(matches!(
            plan.distil_tail_mip(tail_mip, &page, &mut tail_out[..64 * 256 - 1], 256),
            Err(DistilError::BufferTooSmall { .. })
        ));
    }
}
