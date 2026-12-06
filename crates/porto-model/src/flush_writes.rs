//! What a draw writes back on the engine's context (piece P40, part of N6; porto#538; spec
//! `command-recorder` section 4.4, over the E2 studies it names).
//!
//! When we record instead of the game, the game's own notes must end up as if it had
//! recorded: the caches and shadow copies its flushes keep on the **engine context**, and the
//! 32 bytes it copies into the list wrapper. These are pure functions that turn **one flush**
//! into the list of writes it makes (an offset and bytes), in the order the original makes
//! them. Nothing here touches the game's memory: the caller applies the writes.
//!
//! Three flushes: [`graphics_state_flush`] (E2a, E2b, E2c, E2e, E2f), [`graphics_root_flush`]
//! (E2b) and [`compute_flush_on_graphics`] (E2d), plus [`after_draw`] and [`after_dispatch`],
//! the callers' own updates after them (E2b, E2d).
//!
//! Every [`Write`] names its study and the evidence level of the study's claim. A flush that
//! meets a dirty bit the studies do not name, or a field the image does not hold, **writes
//! nothing at all**: it returns an error, and the caller keeps that flush on the original
//! function (G2's failure rule).
//!
//! Not here: decoding the groups' fields (P02 to P04), the dirty words themselves (P25), and
//! the writes the game's allocators make while a flush runs (the ring-chunk fields, whose
//! values belong to the allocator). `list+0x141`, which E2d lists for a pipeline change, is
//! not here either: its value is not stated.
//!
//! **What stays on the original function.** Dirty bits 8 to 11, 34, 35 and 39 up are named by
//! no study, so a flush that meets one is refused. The dirty word that a list acquire or a
//! compute pipeline change leaves (`0x3ff_fffd_ffff`) has them all, so the first draw after
//! either still goes to the original flush (E2d, E2b §1).

use std::collections::BTreeMap;

/// The offsets of the engine context that the flushes read and write (build 1.0.2.1).
pub mod at {
    /// E2b: the shader program override (8 bytes).
    pub const PSO_OVERRIDE: u32 = 0x12330;
    /// E2b: the cached active `pso_entry*` (8 bytes).
    pub const PSO_ENTRY_CACHE: u32 = 0x123b0;
    /// E2b and E2d: the cached pipeline object (8 bytes).
    pub const PSO_OBJECT_CACHE: u32 = 0x32148;
    /// E2d: the cached compute root signature (8 bytes).
    pub const ROOT_SIGNATURE_CACHE: u32 = 0x32150;
    /// E2b: the table override of stage `s` is at `STAGE_OVERRIDES + s * 8`.
    pub const STAGE_OVERRIDES: u32 = 0x32160;
    /// E2b: the cached GPU table handle of stage `s` is at `STAGE_TABLES + s * 8`.
    pub const STAGE_TABLES: u32 = 0x32180;
    /// E2d: the cached compute table handle of group `s` is at `COMPUTE_TABLES + s * 8`.
    pub const COMPUTE_TABLES: u32 = 0x479e0;
    /// E2e: the pixel-shader depth-order shadow (1 byte).
    pub const PS_DEPTH_ORDER: u32 = 0x47a88;
    /// E2e: the slot `0x470` mask (8 bytes, `-1` when unset) and its shadow.
    pub const SLOT_470: u32 = 0x12360;
    pub const SLOT_470_SHADOW: u32 = 0x123e0;
    /// E2e: the stencil reference (4 bytes) and its shadow.
    pub const STENCIL_REF: u32 = 0x12368;
    pub const STENCIL_REF_SHADOW: u32 = 0x123e8;
    /// E2e: the blend factor (4 floats) and its shadow.
    pub const BLEND_FACTOR: u32 = 0x12310;
    pub const BLEND_FACTOR_SHADOW: u32 = 0x12390;
    /// E2e: the depth bounds (2 floats) and its shadow.
    pub const DEPTH_BOUNDS: u32 = 0x12370;
    pub const DEPTH_BOUNDS_SHADOW: u32 = 0x123f0;
    /// E2e: the packed shading-rate word (4 bytes) and its shadow.
    pub const SHADING_RATE: u32 = 0x12380;
    pub const SHADING_RATE_SHADOW: u32 = 0x12400;
    /// E2c: the topology (1 byte) and its shadow, the last value sent to the list.
    pub const TOPOLOGY: u32 = 0x1237d;
    pub const TOPOLOGY_SHADOW: u32 = 0x123fd;
    /// E2a: the depth-stencil state ID (2 bytes) and its shadow.
    pub const DEPTH_STENCIL_ID: u32 = 0x1236e;
    pub const DEPTH_STENCIL_SHADOW: u32 = 0x123ee;
    /// E2a: state tracking is on when this byte is 1.
    pub const TRACKING: u32 = 0x1220c;
    /// E2a and E2b: the barrier flag (1 byte).
    pub const BARRIER_FLAG: u32 = 0x121a4;
    /// E2b: the lower dirty half (the graphics bits).
    pub const DIRTY_LOW: u32 = 0x12520;
    /// E2d: the upper dirty half.
    pub const DIRTY_HIGH: u32 = 0x12528;
    /// E2d: the byte of the upper half that holds bits 32 to 39 (the root bits 36 to 38).
    pub const DIRTY_HIGH_BYTE4: u32 = 0x1252c;
    /// E2f: the viewport (6 floats, 24 bytes) and its shadow.
    pub const VIEWPORT: u32 = 0x12338;
    pub const VIEWPORT_SHADOW: u32 = 0x123b8;
    /// E2f: the raw scissor, `(x, y, width, height)` as 4 `i32`, and its shadow.
    pub const SCISSOR: u32 = 0x12350;
    pub const SCISSOR_SHADOW: u32 = 0x123d0;
    /// The list wrapper: where the 32 bytes of the pipeline object are copied.
    pub const LIST_PSO_COPY: u32 = 0x544;
}

/// The study that names a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Study {
    /// Render targets (`E02a-render-targets`).
    E2a,
    /// Pipeline state and root (`E02b-pipeline-state-and-root`).
    E2b,
    /// Input assembly (`E02c-input-assembly`).
    E2c,
    /// The compute flush (`E02d-compute-flush`).
    E2d,
    /// The remaining graphics state (`E02e-remaining-graphics-state`).
    E2e,
    /// The viewport and the scissor (`E02f-viewport-and-scissor`).
    E2f,
}

/// The evidence level of the claim that the write is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Measured at run time, or read in the code with constants that match.
    A,
    /// Strong by structure.
    B,
    /// A guess.
    C,
}

/// Where a write lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The engine context.
    Context,
    /// The list wrapper (`list+offset`).
    List,
}

/// One write: bytes at an offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub place: Place,
    pub offset: u32,
    pub bytes: Vec<u8>,
    pub study: Study,
    pub level: Level,
    /// The rule, in a few words.
    pub why: &'static str,
}

/// Why a flush wrote nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlushError {
    /// The context image has no byte at this offset.
    MissingField(u32),
    /// Dirty bits that no study names for this flush.
    UnnamedBits(u64),
    /// Inputs that cannot be (the text says which).
    Inconsistent(&'static str),
}

impl std::fmt::Display for FlushError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlushError::MissingField(o) => write!(f, "the context image has no field at +{o:#x}"),
            FlushError::UnnamedBits(b) => write!(f, "dirty bits {b:#x} are named by no study"),
            FlushError::Inconsistent(why) => write!(f, "inconsistent input: {why}"),
        }
    }
}

impl std::error::Error for FlushError {}

/// Where an [`Image`] keeps its bytes inline, as `[start, end)`: the list wrapper's pipeline
/// copy, and the three blocks of the context that hold every field [`at`] names. The state
/// block runs on to the end of the command list's pointer (`+0x127c8`, E2d §3), so that a
/// draw's copy (P37 and P56, `flush_snapshot`), which also takes the decoders' fields there,
/// fits in it whole. Sorted by start.
const WINDOWS: [(u32, u32); 4] = [
    (at::LIST_PSO_COPY, at::LIST_PSO_COPY + 32),
    (at::BARRIER_FLAG, 0x127d0),
    (at::PSO_OBJECT_CACHE, at::STAGE_TABLES + 32),
    (at::COMPUTE_TABLES, at::PS_DEPTH_ORDER + 1),
];

/// Where each window starts in [`Image`]'s bytes.
const BASES: [usize; WINDOWS.len()] = {
    let mut bases = [0; WINDOWS.len()];
    let mut i = 1;
    while i < WINDOWS.len() {
        bases[i] = bases[i - 1] + (WINDOWS[i - 1].1 - WINDOWS[i - 1].0) as usize;
        i += 1;
    }
    bases
};

/// Bytes the windows hold.
const DENSE: usize = BASES[WINDOWS.len() - 1]
    + (WINDOWS[WINDOWS.len() - 1].1 - WINDOWS[WINDOWS.len() - 1].0) as usize;

/// Where the byte at `offset` sits in the windows.
fn dense(offset: u32) -> Option<usize> {
    let mut i = 0;
    while i < WINDOWS.len() {
        let (start, end) = WINDOWS[i];
        if start <= offset && offset < end {
            return Some(BASES[i] + (offset - start) as usize);
        }
        i += 1;
    }
    None
}

/// Where `len` bytes from `offset` sit, when one window holds them all.
fn dense_run(offset: u32, len: usize) -> Option<usize> {
    let end = u64::from(offset) + len as u64;
    let mut i = 0;
    while i < WINDOWS.len() {
        let (start, stop) = WINDOWS[i];
        if start <= offset && end <= u64::from(stop) {
            return Some(BASES[i] + (offset - start) as usize);
        }
        i += 1;
    }
    None
}

/// An image of the engine context (or of the list wrapper): the bytes the caller read, by
/// offset.
///
/// A byte in one of the windows (`WINDOWS`), which hold every field [`at`] names, is kept
/// inline with a bit that says it is there; any other offset goes to a short list sorted by
/// offset. So making, cloning and reading an image of the fields walks no tree and, while
/// every byte is in the windows, touches no heap: `Run::new`'s clone is one copy of about
/// 2 KB. An absent byte is always zero inline, so two images are equal when they hold the
/// same bytes at the same offsets.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    bytes: [u8; DENSE],
    present: [u64; DENSE.div_ceil(64)],
    /// The bytes outside the windows, sorted by offset.
    rest: Vec<(u32, u8)>,
}

impl Default for Image {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Image {
    /// As a map of offset to byte, in offset order.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let held: BTreeMap<u32, u8> = self.iter().collect();
        f.debug_tuple("Image").field(&held).finish()
    }
}

impl Image {
    pub fn new() -> Self {
        Image {
            bytes: [0; DENSE],
            present: [0; DENSE.div_ceil(64)],
            rest: Vec::new(),
        }
    }

    /// Puts `bytes` at `offset`. When one window (`WINDOWS`) holds the whole run, that is one
    /// copy. Any other run goes in a byte at a time, and a byte outside the windows goes to
    /// the sorted list: a search, and an insert that moves every byte after it. That is slow
    /// for a long run, so callers keep to the windows; every field [`at`] names and a draw's
    /// copy do (`every_field_and_a_draw_s_copy_lie_in_the_windows`).
    pub fn set(&mut self, offset: u32, bytes: &[u8]) {
        if let Some(at) = dense_run(offset, bytes.len()) {
            self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
            self.mark(at, at + bytes.len());
            return;
        }
        for (i, b) in bytes.iter().enumerate() {
            self.put(offset + i as u32, *b);
        }
    }

    pub fn set_u8(&mut self, offset: u32, v: u8) {
        self.set(offset, &[v]);
    }

    pub fn set_u16(&mut self, offset: u32, v: u16) {
        self.set(offset, &v.to_le_bytes());
    }

    pub fn set_u32(&mut self, offset: u32, v: u32) {
        self.set(offset, &v.to_le_bytes());
    }

    pub fn set_u64(&mut self, offset: u32, v: u64) {
        self.set(offset, &v.to_le_bytes());
    }

    pub fn bytes(&self, offset: u32, len: u32) -> Result<Vec<u8>, FlushError> {
        (0..len)
            .map(|i| {
                let at = offset + i;
                self.get(at).ok_or(FlushError::MissingField(at))
            })
            .collect()
    }

    pub fn u8(&self, offset: u32) -> Result<u8, FlushError> {
        Ok(self.array::<1>(offset)?[0])
    }

    pub fn u16(&self, offset: u32) -> Result<u16, FlushError> {
        Ok(u16::from_le_bytes(self.array(offset)?))
    }

    pub fn u32(&self, offset: u32) -> Result<u32, FlushError> {
        Ok(u32::from_le_bytes(self.array(offset)?))
    }

    pub fn u64(&self, offset: u32) -> Result<u64, FlushError> {
        Ok(u64::from_le_bytes(self.array(offset)?))
    }

    /// Puts the writes of one place into the image, in order.
    pub fn apply(&mut self, writes: &[Write], place: Place) {
        for w in writes.iter().filter(|w| w.place == place) {
            self.set(w.offset, &w.bytes);
        }
    }

    /// The `N` bytes at `offset`, or the first of them that is missing.
    fn array<const N: usize>(&self, offset: u32) -> Result<[u8; N], FlushError> {
        let mut out = [0; N];
        if let Some(at) = dense_run(offset, N) {
            if let Some(i) = (0..N).find(|&i| !self.has(at + i)) {
                return Err(FlushError::MissingField(offset + i as u32));
            }
            out.copy_from_slice(&self.bytes[at..at + N]);
            return Ok(out);
        }
        for (i, b) in out.iter_mut().enumerate() {
            let at = offset + i as u32;
            *b = self.get(at).ok_or(FlushError::MissingField(at))?;
        }
        Ok(out)
    }

    fn get(&self, offset: u32) -> Option<u8> {
        match dense(offset) {
            Some(at) => self.has(at).then_some(self.bytes[at]),
            None => self
                .rest
                .binary_search_by_key(&offset, |&(o, _)| o)
                .ok()
                .map(|i| self.rest[i].1),
        }
    }

    fn put(&mut self, offset: u32, b: u8) {
        if let Some(at) = dense(offset) {
            self.bytes[at] = b;
            self.mark(at, at + 1);
            return;
        }
        match self.rest.binary_search_by_key(&offset, |&(o, _)| o) {
            Ok(i) => self.rest[i].1 = b,
            Err(i) => self.rest.insert(i, (offset, b)),
        }
    }

    /// Whether the window byte at `at` is there.
    fn has(&self, at: usize) -> bool {
        self.present[at / 64] >> (at % 64) & 1 == 1
    }

    /// Marks the window bytes `[from, to)` as there, a word at a time.
    fn mark(&mut self, from: usize, to: usize) {
        let mut at = from;
        while at < to {
            let bit = at % 64;
            let n = (64 - bit).min(to - at);
            let bits = if n == 64 {
                u64::MAX
            } else {
                ((1 << n) - 1) << bit
            };
            self.present[at / 64] |= bits;
            at += n;
        }
    }

    /// Every byte held, with its offset: the windows' in order, then the others'.
    fn iter(&self) -> impl Iterator<Item = (u32, u8)> + '_ {
        WINDOWS
            .iter()
            .zip(BASES)
            .flat_map(move |(&(start, end), base)| {
                (start..end).filter_map(move |offset| {
                    let at = base + (offset - start) as usize;
                    self.has(at).then(|| (offset, self.bytes[at]))
                })
            })
            .chain(self.rest.iter().copied())
    }
}

/// The running state of one flush: the writes so far and the context as the flush leaves it,
/// so that a later step reads what an earlier one wrote (as the original does).
struct Run {
    ctx: Image,
    out: Vec<Write>,
}

impl Run {
    fn new(ctx: &Image) -> Self {
        Run {
            ctx: ctx.clone(),
            out: Vec::new(),
        }
    }

    fn ctx(&mut self, offset: u32, bytes: &[u8], study: Study, why: &'static str) {
        self.ctx.set(offset, bytes);
        self.out.push(Write {
            place: Place::Context,
            offset,
            bytes: bytes.to_vec(),
            study,
            level: Level::A,
            why,
        });
    }

    fn list(&mut self, offset: u32, bytes: &[u8], study: Study, why: &'static str) {
        self.out.push(Write {
            place: Place::List,
            offset,
            bytes: bytes.to_vec(),
            study,
            level: Level::A,
            why,
        });
    }
}

/// The bits of the lower dirty word that the studies name for the graphics flushes: 0 to 7
/// and 12 to 15 (the stage tables), 16 to 31 (E2a to E2f), 32 (set by the depth setter, not
/// read by the flush, E2a), 33 (barriers queued: the draw only goes to the state flush, E2d),
/// 36 to 38 (the root views and constants) and 40 to 41 (the callback, E2b: not read by the
/// flush). Bits 8 to 11, 34, 35 and 39 up are named by none, so a flush that meets one
/// (the first draw after a list is acquired, or after a compute pipeline change, has all of
/// them) is refused and stays on the original function.
pub const GRAPHICS_BITS: u64 =
    0xff | 0xf000 | 0xffff_0000 | (0x3 << 32) | (0x7 << 36) | (0x3 << 40);

/// The bits of the upper dirty word that E2d names: the tables (`0x1011 << s`), bit 17, bit 33
/// (barriers queued: a dispatch with only those still runs the flush), the root views and
/// constants (36 to 38) and 40 to 41 (the callback: not read by the flush). With them, the
/// upper half's reset word `0x372_0002_f0ff` is accepted.
pub const COMPUTE_BITS: u64 = (0x1011 * 0xf) | (1 << 17) | (1 << 33) | (0x7 << 36) | (0x3 << 40);

#[cfg(test)]
const BIT_16: u64 = 1 << 16;
#[cfg(test)]
const BIT_20: u64 = 1 << 20;
const BIT_21: u64 = 1 << 21;
const BIT_22: u64 = 1 << 22;
const BIT_25: u64 = 1 << 25;
const BIT_26: u64 = 1 << 26;
const BIT_27: u64 = 1 << 27;
const BIT_28: u64 = 1 << 28;
#[cfg(test)]
const BIT_30: u64 = 1 << 30;
/// The gate of the PSO block: bits 16, 18, 19 to 23 and 31.
const PSO_GATE: u64 = 0x80fd_0000;
/// The root bits that the flush injects after a pipeline change: 16 and 36 to 38.
const PSO_INJECT: u64 = 0x70_0001_0000;
/// Bits 20 and 22: the target block.
const TARGET_GATE: u64 = 0x50_0000;
/// Bits 20, 22 and 30: the depth bounds.
const DEPTH_BOUNDS_GATE: u64 = 0x4050_0000;
/// A compute pipeline change marks the whole lower half dirty (E2d).
const ALL_GRAPHICS_DIRTY: u64 = 0x3ff_fffd_ffff;

/// A pipeline the flush has resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pipeline {
    /// The `pso_entry*`, cached at `ctx+0x123b0`.
    pub entry: u64,
    /// The pipeline object, `[entry+0x38]`, cached at `ctx+0x32148`.
    pub object: u64,
    /// The 32 bytes at `[object+0x10..0x2f]`, copied into the list wrapper.
    pub object_bytes: [u8; 32],
}

/// What the caller found in the game's objects for the graphics state flush: things the
/// context image does not hold.
#[derive(Clone, Copy, Debug)]
pub struct GraphicsInputs {
    /// The lower dirty word the flush is called with.
    pub dirty_lo: u64,
    /// The pipeline the lookup of E2b resolves (no override). `None` for a flush that does
    /// not enter the block or follows the override.
    pub lookup: Option<Pipeline>,
    /// The pipeline the override names, when `ctx+0x12330` is not null and differs from the
    /// cached entry.
    pub override_entry: Option<Pipeline>,
    /// The pixel shader's depth-order flag: `((ps+0x55) & 0x40) >> 6`, 0 with no shader.
    pub ps_depth_flag: u8,
    /// Whether the active depth-stencil entry has depth bounds enabled (`entry+0x44 != 0`).
    pub depth_bounds_enabled: bool,
    /// Whether one of the targets has a valid tracker id (E2a).
    pub tracked_target: bool,
}

fn check_bits(bits: u64, named: u64) -> Result<(), FlushError> {
    match bits & !named {
        0 => Ok(()),
        extra => Err(FlushError::UnnamedBits(extra)),
    }
}

fn f32_at(b: &[u8], i: usize) -> f32 {
    f32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}

/// The writes of `gfx_flush_state` on this context (E2a, E2b, E2c, E2e, E2f), in the order the
/// original makes them.
pub fn graphics_state_flush(ctx: &Image, input: &GraphicsInputs) -> Result<Vec<Write>, FlushError> {
    check_bits(input.dirty_lo, GRAPHICS_BITS)?;
    let mut r = Run::new(ctx);
    let mut dirty = input.dirty_lo;

    // The topology shadow: stored when the topology changes (E2c, A).
    let topology = r.ctx.u8(at::TOPOLOGY)?;
    if topology != r.ctx.u8(at::TOPOLOGY_SHADOW)? {
        r.ctx(
            at::TOPOLOGY_SHADOW,
            &[topology],
            Study::E2c,
            "the topology shadow, when it changes",
        );
    }

    // The shading rate: no dirty bit. Byte 0, or bytes 1 and 2, differ from the shadow
    // (byte 3 is masked out): the whole word is stored (E2e, A).
    let value = r.ctx.u32(at::SHADING_RATE)?;
    let shadow = r.ctx.u32(at::SHADING_RATE_SHADOW)?;
    if (value & 0xff) != (shadow & 0xff) || ((value ^ shadow) & 0x00ff_ff00) != 0 {
        r.ctx(
            at::SHADING_RATE_SHADOW,
            &value.to_le_bytes(),
            Study::E2e,
            "the shading-rate shadow, when byte 0, 1 or 2 differs",
        );
    }

    // The pipeline block (E2b, A): entered on an override miss, or with no override when
    // one of the gate's bits is set.
    let override_now = r.ctx.u64(at::PSO_OVERRIDE)?;
    let cached_entry = r.ctx.u64(at::PSO_ENTRY_CACHE)?;
    let enters = if override_now != 0 {
        override_now != cached_entry
    } else {
        dirty & PSO_GATE != 0
    };
    if enters {
        let (pipeline, entry) = if override_now != 0 {
            let p = input.override_entry.ok_or(FlushError::Inconsistent(
                "an override miss needs the override's pipeline",
            ))?;
            if p.entry != override_now {
                return Err(FlushError::Inconsistent(
                    "the override's pipeline is not the entry at ctx+0x12330",
                ));
            }
            (p, override_now)
        } else {
            let p = input.lookup.ok_or(FlushError::Inconsistent(
                "the pipeline block needs the lookup's pipeline",
            ))?;
            (p, p.entry)
        };
        r.ctx(
            at::PSO_ENTRY_CACHE,
            &entry.to_le_bytes(),
            Study::E2b,
            "the cached pipeline entry",
        );
        r.ctx(
            at::PSO_OBJECT_CACHE,
            &pipeline.object.to_le_bytes(),
            Study::E2b,
            "the cached pipeline object, [entry+0x38]",
        );
        if pipeline.object != 0 {
            r.list(
                at::LIST_PSO_COPY,
                &pipeline.object_bytes,
                Study::E2b,
                "the 32 bytes of the pipeline object, into the list wrapper",
            );
        }
        dirty |= PSO_INJECT;
        if r.ctx.u64(at::SLOT_470)? != u64::MAX {
            // A pipeline switch makes slot 0x470 send again.
            dirty |= BIT_21;
            r.ctx(
                at::SLOT_470_SHADOW,
                &u64::MAX.to_le_bytes(),
                Study::E2b,
                "the slot 0x470 shadow, reset to -1 after a pipeline change",
            );
        }
        // The pixel-shader depth order: no bit of its own, at the end of the block (E2e, A).
        if r.ctx.u8(at::PS_DEPTH_ORDER)? != input.ps_depth_flag {
            r.ctx(
                at::PS_DEPTH_ORDER,
                &[input.ps_depth_flag],
                Study::E2e,
                "the pixel-shader depth-order shadow, when the flag differs",
            );
        }
    }

    // The stencil reference (bit 25): stored to its shadow as it is sent (E2e, A).
    if dirty & BIT_25 != 0 {
        let v = r.ctx.bytes(at::STENCIL_REF, 4)?;
        r.ctx(
            at::STENCIL_REF_SHADOW,
            &v,
            Study::E2e,
            "the stencil-reference shadow, with bit 25",
        );
    }

    // Slot 0x470 (bit 21, which the pipeline block may have injected): sent unless the mask
    // equals its shadow (E2e, A).
    if dirty & BIT_21 != 0 {
        let mask = r.ctx.u64(at::SLOT_470)?;
        if mask != r.ctx.u64(at::SLOT_470_SHADOW)? {
            r.ctx(
                at::SLOT_470_SHADOW,
                &mask.to_le_bytes(),
                Study::E2e,
                "the slot 0x470 shadow, when the mask differs",
            );
        }
    }

    // The blend factor (bit 26): the 16 bytes go to the shadow (E2e, A).
    if dirty & BIT_26 != 0 {
        let v = r.ctx.bytes(at::BLEND_FACTOR, 16)?;
        r.ctx(
            at::BLEND_FACTOR_SHADOW,
            &v,
            Study::E2e,
            "the blend-factor shadow, with bit 26",
        );
    }

    // The target block (bits 20 or 22): the barrier flag when a tracked target is moved, and
    // the depth-stencil shadow at the end (E2a, A).
    if dirty & TARGET_GATE != 0 {
        if input.tracked_target && r.ctx.u8(at::TRACKING)? == 1 {
            r.ctx(
                at::BARRIER_FLAG,
                &[1],
                Study::E2a,
                "the barrier flag, when a tracked target is moved",
            );
        }
        let id = r.ctx.bytes(at::DEPTH_STENCIL_ID, 2)?;
        r.ctx(
            at::DEPTH_STENCIL_SHADOW,
            &id,
            Study::E2a,
            "the depth-stencil shadow, with bit 20 or 22",
        );
    }

    // The depth bounds (bits 20, 22 or 30): the active bounds, or the default (0, 1) when the
    // depth-stencil entry has none; bit 22 sends them whatever the shadow holds (E2e, A).
    if dirty & DEPTH_BOUNDS_GATE != 0 {
        let wanted = if input.depth_bounds_enabled {
            r.ctx.bytes(at::DEPTH_BOUNDS, 8)?
        } else {
            let mut d = Vec::with_capacity(8);
            d.extend_from_slice(&0.0f32.to_le_bytes());
            d.extend_from_slice(&1.0f32.to_le_bytes());
            d
        };
        let shadow = r.ctx.bytes(at::DEPTH_BOUNDS_SHADOW, 8)?;
        // An unordered compare (a NaN differs from everything) counts as a mismatch.
        let eq = |i| {
            f32_at(&wanted, i).partial_cmp(&f32_at(&shadow, i)) == Some(std::cmp::Ordering::Equal)
        };
        if dirty & BIT_22 != 0 || !eq(0) || !eq(4) {
            r.ctx(
                at::DEPTH_BOUNDS_SHADOW,
                &wanted,
                Study::E2e,
                "the depth-bounds shadow, when sent",
            );
        }
    }

    // The scissor (bits 27 or 28), then the viewport (bit 27), after the depth bounds: each
    // shadow takes the raw live value as it is sent (E2f, A). The scissor goes first, so a
    // viewport-only change re-sends the scissor too.
    if dirty & (BIT_27 | BIT_28) != 0 {
        let v = r.ctx.bytes(at::SCISSOR, 16)?;
        r.ctx(
            at::SCISSOR_SHADOW,
            &v,
            Study::E2f,
            "the scissor shadow, the raw rectangle, with bit 27 or 28",
        );
    }
    if dirty & BIT_27 != 0 {
        let v = r.ctx.bytes(at::VIEWPORT, 24)?;
        r.ctx(
            at::VIEWPORT_SHADOW,
            &v,
            Study::E2f,
            "the viewport shadow, with bit 27",
        );
    }
    Ok(r.out)
}

/// What the caller found for one table group of a root flush (E2b graphics, E2d compute).
#[derive(Clone, Copy, Debug, Default)]
pub struct Group {
    /// The root index of the group in the program: `0xff` when the group is not used.
    pub root_index: u8,
    /// How many descriptors the group's layout holds; 0 allocates nothing.
    pub descriptors: u32,
    /// The GPU handle of a table the caller has allocated and filled for this flush (the
    /// allocator's result), used when the group is rebuilt and has no override.
    pub allocated: Option<u64>,
}

/// The table handle a rebuilt group ends up with, or `None` when it is skipped.
fn rebuilt_handle(over: u64, g: &Group) -> Result<Option<u64>, FlushError> {
    if over != 0 {
        Ok(Some(over))
    } else if g.descriptors == 0 {
        Ok(None)
    } else {
        g.allocated.map(Some).ok_or(FlushError::Inconsistent(
            "a rebuilt group needs the table the caller allocated",
        ))
    }
}

/// The writes of `gfx_flush_root_params` (E2b): the cached stage table handle of each group
/// the flush rebuilds. A group is rebuilt when one of its bits (`0x1011 << s`) is set or no
/// table is cached; it takes the override at `ctx+0x32160+s*8` when that is not null, else the
/// table the caller allocated. A group with root index `0xff`, or no descriptors and no
/// override, is skipped. Re-binding a cached handle (bit 16) writes nothing.
pub fn graphics_root_flush(
    ctx: &Image,
    dirty_lo: u64,
    groups: &[Group; 4],
) -> Result<Vec<Write>, FlushError> {
    check_bits(dirty_lo, GRAPHICS_BITS)?;
    let mut r = Run::new(ctx);
    for (s, g) in groups.iter().enumerate() {
        let s = s as u32;
        if g.root_index == 0xff {
            continue;
        }
        let cached = r.ctx.u64(at::STAGE_TABLES + s * 8)?;
        if (dirty_lo >> s) & 0x1011 == 0 && cached != 0 {
            continue;
        }
        let over = r.ctx.u64(at::STAGE_OVERRIDES + s * 8)?;
        if let Some(handle) = rebuilt_handle(over, g)? {
            r.ctx(
                at::STAGE_TABLES + s * 8,
                &handle.to_le_bytes(),
                Study::E2b,
                "the cached stage table handle, when the group is rebuilt",
            );
        }
    }
    Ok(r.out)
}

/// What the caller found in the bound compute program, for the compute flush on the graphics
/// context.
#[derive(Clone, Copy, Debug)]
pub struct ComputeProgram {
    /// `[program+0x120]`: the pipeline object, and the 32 bytes at `[object+0x10..0x2f]`.
    pub pso: u64,
    pub pso_bytes: [u8; 32],
    /// The 2-bit field at `[program+0x50]` bits 56 to 57; the pipeline change is skipped when
    /// it is 2 (E2d, A; its meaning is C).
    pub pso_gate_field: u8,
    /// `[program+0x118]`: the root signature.
    pub root_signature: u64,
    /// The four table groups.
    pub groups: [Group; 4],
}

/// The writes of `gfx_compute_flush_state` on the graphics context (E2d), with the upper
/// dirty word the flush is called with: the compute pipeline and root-signature caches, the
/// compute table caches, the cross-invalidation of the graphics state, and the clearing of
/// the upper half.
///
/// **The cross-invalidation:** a compute pipeline change overwrites E2b's pipeline-object
/// cache `ctx+0x32148`, clears `ctx+0x123b0` and marks the whole lower half dirty
/// (`ctx+0x12520`), so that the next graphics flush sends the graphics state again.
pub fn compute_flush_on_graphics(
    ctx: &Image,
    dirty_hi: u64,
    program: &ComputeProgram,
) -> Result<Vec<Write>, FlushError> {
    check_bits(dirty_hi, COMPUTE_BITS)?;
    if program.pso_gate_field > 3 {
        return Err(FlushError::Inconsistent(
            "the program's pipeline gate is a 2-bit field",
        ));
    }
    let mut r = Run::new(ctx);

    // The pipeline: changed when it differs from the cache and the 2-bit field is not 2.
    if r.ctx.u64(at::PSO_OBJECT_CACHE)? != program.pso && program.pso_gate_field != 2 {
        r.ctx(
            at::PSO_OBJECT_CACHE,
            &program.pso.to_le_bytes(),
            Study::E2d,
            "the pipeline-object cache, overwritten by a compute pipeline",
        );
        r.list(
            at::LIST_PSO_COPY,
            &program.pso_bytes,
            Study::E2d,
            "the 32 bytes of the compute pipeline object, into the list wrapper",
        );
        r.ctx(
            at::PSO_ENTRY_CACHE,
            &0u64.to_le_bytes(),
            Study::E2d,
            "the cached pipeline entry, cleared: the graphics state is sent again",
        );
        r.ctx(
            at::DIRTY_LOW,
            &ALL_GRAPHICS_DIRTY.to_le_bytes(),
            Study::E2d,
            "the lower half, all dirty",
        );
    }

    // The root signature: changed when it differs from the cache; it sets bits 36 to 38.
    if r.ctx.u64(at::ROOT_SIGNATURE_CACHE)? != program.root_signature {
        r.ctx(
            at::ROOT_SIGNATURE_CACHE,
            &program.root_signature.to_le_bytes(),
            Study::E2d,
            "the compute root-signature cache",
        );
        let byte = r.ctx.u8(at::DIRTY_HIGH_BYTE4)? | 0x70;
        r.ctx(
            at::DIRTY_HIGH_BYTE4,
            &[byte],
            Study::E2d,
            "bits 36 to 38 of the upper half, after a root-signature change",
        );
    }

    // The tables, skipped entirely when the program's root indices are all `0xff`.
    if program.groups.iter().any(|g| g.root_index != 0xff) {
        for (s, g) in program.groups.iter().enumerate() {
            let s = s as u32;
            if g.root_index == 0xff {
                continue;
            }
            let cached = r.ctx.u64(at::COMPUTE_TABLES + s * 8)?;
            if (dirty_hi >> s) & 0x1011 == 0 && cached != 0 {
                continue;
            }
            let over = r.ctx.u64(at::STAGE_OVERRIDES + s * 8)?;
            if let Some(handle) = rebuilt_handle(over, g)? {
                r.ctx(
                    at::COMPUTE_TABLES + s * 8,
                    &handle.to_le_bytes(),
                    Study::E2d,
                    "the cached compute table handle, when the group is rebuilt",
                );
            }
        }
    }

    // The upper half is cleared (E2d, A).
    r.ctx(
        at::DIRTY_HIGH,
        &0u64.to_le_bytes(),
        Study::E2d,
        "the upper dirty half, cleared",
    );
    Ok(r.out)
}

/// The root bits that a draw puts back into the upper half (and a dispatch into the lower
/// half) after its flush: the tables, the root views and the constants.
pub const ROOT_RESTORE: u64 = 0x70_0000_f0ff;

/// What the caller of a **draw** does after its flush (E2b §1): `ctx+0x12528 |= 0x70_0000f0ff`
/// when the word it merged before the flush (`initial_dirty`) had any of those bits, and always
/// `ctx+0x121a4 = 1` before the barrier flush.
pub fn after_draw(ctx: &Image, initial_dirty: u64) -> Result<Vec<Write>, FlushError> {
    let mut r = Run::new(ctx);
    if initial_dirty & ROOT_RESTORE != 0 {
        let upper = r.ctx.u64(at::DIRTY_HIGH)? | ROOT_RESTORE;
        r.ctx(
            at::DIRTY_HIGH,
            &upper.to_le_bytes(),
            Study::E2b,
            "the root bits, put back into the upper half",
        );
    }
    r.ctx(
        at::BARRIER_FLAG,
        &[1],
        Study::E2b,
        "the barrier flag, set after every draw flush",
    );
    Ok(r.out)
}

/// What the caller of a **dispatch** does after its flush (E2d §1, §6): `ctx+0x12520 |=
/// 0x70_0000f0ff` when the **upper** half it flushed (`flushed_upper`, the word as the flush
/// was called with) had any of those bits, so the next draw re-binds its own root bindings.
/// No study says the dispatch caller sets `ctx+0x121a4`, so nothing else is written.
pub fn after_dispatch(ctx: &Image, flushed_upper: u64) -> Result<Vec<Write>, FlushError> {
    let mut r = Run::new(ctx);
    if flushed_upper & ROOT_RESTORE != 0 {
        let lower = r.ctx.u64(at::DIRTY_LOW)? | ROOT_RESTORE;
        r.ctx(
            at::DIRTY_LOW,
            &lower.to_le_bytes(),
            Study::E2d,
            "the root bits, put back into the lower half",
        );
    }
    Ok(r.out)
}

/// Whether a draw goes ahead after its flush: with no pipeline object the original skips it
/// (E2b, A), and so does the recorder.
pub fn draw_goes_ahead(ctx: &Image) -> Result<bool, FlushError> {
    Ok(ctx.u64(at::PSO_OBJECT_CACHE)? != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OBJECT: u64 = 0x7000_1000;
    const ENTRY: u64 = 0x7000_2000;

    fn bytes32(seed: u8) -> [u8; 32] {
        std::array::from_fn(|i| seed.wrapping_add(i as u8))
    }

    /// A context in which everything the graphics flush reads is present and quiet: every
    /// shadow equals its value, no override, nothing cached.
    fn quiet() -> Image {
        let mut c = Image::new();
        c.set_u8(at::TOPOLOGY, 4);
        c.set_u8(at::TOPOLOGY_SHADOW, 4);
        c.set_u32(at::SHADING_RATE, 0x0001_0203);
        c.set_u32(at::SHADING_RATE_SHADOW, 0x0001_0203);
        c.set_u64(at::PSO_OVERRIDE, 0);
        c.set_u64(at::PSO_ENTRY_CACHE, 0);
        c.set_u64(at::PSO_OBJECT_CACHE, 0);
        c.set_u64(at::SLOT_470, u64::MAX);
        c.set_u64(at::SLOT_470_SHADOW, u64::MAX);
        c.set_u32(at::STENCIL_REF, 7);
        c.set_u32(at::STENCIL_REF_SHADOW, 7);
        c.set(at::BLEND_FACTOR, &[1; 16]);
        c.set(at::BLEND_FACTOR_SHADOW, &[1; 16]);
        c.set(at::DEPTH_BOUNDS, &[0; 8]);
        c.set(at::DEPTH_BOUNDS_SHADOW, &[0; 8]);
        c.set_u16(at::DEPTH_STENCIL_ID, 0x0102);
        c.set_u16(at::DEPTH_STENCIL_SHADOW, 0x0102);
        c.set_u8(at::PS_DEPTH_ORDER, 0xff);
        c.set_u8(at::TRACKING, 1);
        c.set_u8(at::BARRIER_FLAG, 0);
        c
    }

    fn inputs(dirty_lo: u64) -> GraphicsInputs {
        GraphicsInputs {
            dirty_lo,
            lookup: Some(Pipeline {
                entry: ENTRY,
                object: OBJECT,
                object_bytes: bytes32(0x40),
            }),
            override_entry: None,
            ps_depth_flag: 1,
            depth_bounds_enabled: false,
            tracked_target: true,
        }
    }

    fn after(before: &Image, writes: &[Write]) -> Image {
        let mut i = before.clone();
        i.apply(writes, Place::Context);
        i
    }

    fn default_bounds() -> Vec<u8> {
        let mut d = 0.0f32.to_le_bytes().to_vec();
        d.extend_from_slice(&1.0f32.to_le_bytes());
        d
    }

    #[test]
    fn a_quiet_flush_writes_nothing() {
        assert_eq!(
            graphics_state_flush(&quiet(), &inputs(0)).unwrap(),
            Vec::new()
        );
    }

    #[test]
    fn the_topology_and_shading_rate_shadows_follow_their_values() {
        let mut c = quiet();
        c.set_u8(at::TOPOLOGY, 6);
        c.set_u32(at::SHADING_RATE, 0x0900_0a0b);
        let w = graphics_state_flush(&c, &inputs(0)).unwrap();
        let mut want = c.clone();
        want.set_u8(at::TOPOLOGY_SHADOW, 6);
        want.set_u32(at::SHADING_RATE_SHADOW, 0x0900_0a0b);
        assert_eq!(after(&c, &w), want);
        // Byte 3 alone is masked out: no write.
        let mut c = quiet();
        c.set_u32(at::SHADING_RATE, 0xff01_0203);
        assert!(graphics_state_flush(&c, &inputs(0)).unwrap().is_empty());
        // Byte 1 alone: written, with the whole word.
        c.set_u32(at::SHADING_RATE, 0x0001_ff03);
        let w = graphics_state_flush(&c, &inputs(0)).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(
            (w[0].offset, w[0].bytes.clone()),
            (
                at::SHADING_RATE_SHADOW,
                0x0001_ff03u32.to_le_bytes().to_vec()
            )
        );
    }

    #[test]
    fn a_draw_that_changes_the_pipeline_leaves_the_words_the_studies_describe() {
        // Dirty bit 16 with the pipeline looked up; slot 0x470 is set, so the pipeline block
        // injects bit 21 and resets its shadow to -1, which then sends it.
        let mut c = quiet();
        c.set_u64(at::SLOT_470, 0x00ff_00ff_00ff_00ff);
        c.set_u64(at::SLOT_470_SHADOW, 0x1111);
        let w = graphics_state_flush(&c, &inputs(BIT_16)).unwrap();
        let mut want = c.clone();
        want.set_u64(at::PSO_ENTRY_CACHE, ENTRY);
        want.set_u64(at::PSO_OBJECT_CACHE, OBJECT);
        want.set_u8(at::PS_DEPTH_ORDER, 1);
        want.set_u64(at::SLOT_470_SHADOW, 0x00ff_00ff_00ff_00ff);
        assert_eq!(after(&c, &w), want);
        // The list wrapper got the 32 bytes.
        let mut list = Image::new();
        list.apply(&w, Place::List);
        assert_eq!(list.bytes(at::LIST_PSO_COPY, 32).unwrap(), bytes32(0x40));
        // The shadow was written twice, in this order: reset, then sent.
        let shadow: Vec<_> = w
            .iter()
            .filter(|x| x.offset == at::SLOT_470_SHADOW)
            .collect();
        assert_eq!(shadow.len(), 2);
        assert_eq!(shadow[0].bytes, u64::MAX.to_le_bytes());
        assert_eq!(shadow[0].study, Study::E2b);
        assert_eq!(shadow[1].study, Study::E2e);
    }

    #[test]
    fn the_override_path_caches_the_override_and_a_hit_skips_the_block() {
        let mut c = quiet();
        c.set_u64(at::PSO_OVERRIDE, 0x9000);
        let mut inp = inputs(0);
        inp.override_entry = Some(Pipeline {
            entry: 0x9000,
            object: OBJECT,
            object_bytes: bytes32(1),
        });
        inp.lookup = None;
        let w = graphics_state_flush(&c, &inp).unwrap();
        assert_eq!(after(&c, &w).u64(at::PSO_ENTRY_CACHE).unwrap(), 0x9000);
        assert_eq!(after(&c, &w).u64(at::PSO_OBJECT_CACHE).unwrap(), OBJECT);
        // Cached already: the fast path skips the lookup and the emission, even with dirty
        // bits in the gate.
        c.set_u64(at::PSO_ENTRY_CACHE, 0x9000);
        let w = graphics_state_flush(&c, &inputs(BIT_16)).unwrap();
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn a_missing_pipeline_is_an_error_not_a_guess() {
        let c = quiet();
        let mut inp = inputs(BIT_16);
        inp.lookup = None;
        assert!(matches!(
            graphics_state_flush(&c, &inp),
            Err(FlushError::Inconsistent(_))
        ));
    }

    #[test]
    fn stencil_blend_and_slot_470_shadows_are_written_with_their_bits() {
        let mut c = quiet();
        c.set_u32(at::STENCIL_REF, 9);
        c.set(at::BLEND_FACTOR, &[2; 16]);
        c.set_u64(at::SLOT_470, 5);
        let w = graphics_state_flush(&c, &inputs(BIT_25 | BIT_26 | BIT_21)).unwrap();
        let mut want = c.clone();
        want.set_u32(at::STENCIL_REF_SHADOW, 9);
        want.set(at::BLEND_FACTOR_SHADOW, &[2; 16]);
        want.set_u64(at::SLOT_470_SHADOW, 5);
        // Bit 21 is in the pipeline block's gate, so that block runs too.
        want.set_u64(at::PSO_ENTRY_CACHE, ENTRY);
        want.set_u64(at::PSO_OBJECT_CACHE, OBJECT);
        want.set_u8(at::PS_DEPTH_ORDER, 1);
        assert_eq!(after(&c, &w), want);
        // With the mask equal to its shadow and the block skipped (the override is cached),
        // nothing is written for it.
        c.set_u64(at::SLOT_470_SHADOW, 5);
        c.set_u64(at::PSO_OVERRIDE, 0x9000);
        c.set_u64(at::PSO_ENTRY_CACHE, 0x9000);
        // The override fast path skips the block, and bit 21 alone then finds mask == shadow.
        assert!(
            graphics_state_flush(&c, &inputs(BIT_21))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_target_block_copies_the_depth_stencil_id_and_sets_the_barrier_flag() {
        let mut c = quiet();
        c.set_u16(at::DEPTH_STENCIL_ID, 0x0a0b);
        let w = graphics_state_flush(&c, &inputs(BIT_20)).unwrap();
        let a = after(&c, &w);
        assert_eq!(a.u16(at::DEPTH_STENCIL_SHADOW).unwrap(), 0x0a0b);
        assert_eq!(a.u8(at::BARRIER_FLAG).unwrap(), 1);
        // Tracking off: the flag is left alone, the shadow is still copied.
        c.set_u8(at::TRACKING, 0);
        let a = after(&c, &graphics_state_flush(&c, &inputs(BIT_22)).unwrap());
        assert_eq!(a.u8(at::BARRIER_FLAG).unwrap(), 0);
        assert_eq!(a.u16(at::DEPTH_STENCIL_SHADOW).unwrap(), 0x0a0b);
    }

    #[test]
    fn depth_bounds_go_to_their_shadow_with_the_default_when_the_entry_has_none() {
        let mut c = quiet();
        c.set(
            at::DEPTH_BOUNDS,
            &[&0.25f32.to_le_bytes()[..], &0.75f32.to_le_bytes()[..]].concat(),
        );
        let mut inp = inputs(BIT_30);
        inp.depth_bounds_enabled = true;
        let w = graphics_state_flush(&c, &inp).unwrap();
        assert_eq!(
            after(&c, &w).bytes(at::DEPTH_BOUNDS_SHADOW, 8).unwrap(),
            c.bytes(at::DEPTH_BOUNDS, 8).unwrap()
        );
        // No bounds in the entry: the default (0, 1), whatever the context holds.
        inp.depth_bounds_enabled = false;
        let w = graphics_state_flush(&c, &inp).unwrap();
        assert_eq!(
            after(&c, &w).bytes(at::DEPTH_BOUNDS_SHADOW, 8).unwrap(),
            default_bounds()
        );
        // Equal to the shadow: nothing, unless bit 22 sends it anyway.
        c.set(at::DEPTH_BOUNDS_SHADOW, &default_bounds());
        assert!(graphics_state_flush(&c, &inp).unwrap().is_empty());
        let w = graphics_state_flush(&c, &inputs(BIT_22)).unwrap();
        assert!(w.iter().any(|x| x.offset == at::DEPTH_BOUNDS_SHADOW));
    }

    #[test]
    fn a_flush_with_a_bit_no_study_names_writes_nothing_at_all() {
        let mut c = quiet();
        c.set_u8(at::TOPOLOGY, 6); // would be written
        for bit in [8u32, 11, 34, 35, 39, 42, 63] {
            assert_eq!(
                graphics_state_flush(&c, &inputs(1u64 << bit)),
                Err(FlushError::UnnamedBits(1u64 << bit)),
                "bit {bit}"
            );
        }
        // Named bits together with an unnamed one: refused whole.
        assert!(graphics_state_flush(&c, &inputs(BIT_25 | (1 << 9))).is_err());
        // A field the image does not hold is an error too, not a guess.
        let mut empty = Image::new();
        empty.set_u8(at::TOPOLOGY, 1);
        assert_eq!(
            graphics_state_flush(&empty, &inputs(0)),
            Err(FlushError::MissingField(at::TOPOLOGY_SHADOW))
        );
    }

    fn root_ctx() -> Image {
        let mut c = Image::new();
        for s in 0..4 {
            c.set_u64(at::STAGE_TABLES + s * 8, 0);
            c.set_u64(at::STAGE_OVERRIDES + s * 8, 0);
            c.set_u64(at::COMPUTE_TABLES + s * 8, 0);
        }
        c
    }

    fn group(allocated: u64) -> Group {
        Group {
            root_index: 0,
            descriptors: 4,
            allocated: Some(allocated),
        }
    }

    #[test]
    fn the_root_flush_caches_the_handle_of_each_group_it_rebuilds() {
        let mut c = root_ctx();
        // Group 0 rebuilt (its bit), group 1 unused, group 2 has an override, group 3 is
        // cached and clean.
        c.set_u64(at::STAGE_OVERRIDES + 16, 0xabc0);
        c.set_u64(at::STAGE_TABLES + 24, 0xdef0);
        let groups = [
            group(0x1100),
            Group {
                root_index: 0xff,
                ..group(0x2200)
            },
            group(0x3300),
            group(0x4400),
        ];
        let w = graphics_root_flush(&c, 0x1, &groups).unwrap();
        let mut want = c.clone();
        want.set_u64(at::STAGE_TABLES, 0x1100);
        want.set_u64(at::STAGE_TABLES + 16, 0xabc0);
        assert_eq!(after(&c, &w), want);
        // With bit 16 only, a cached group is re-bound, which writes nothing.
        let all_cached = [group(1), group(2), group(3), group(4)];
        let mut cached = root_ctx();
        for s in 0..4 {
            cached.set_u64(at::STAGE_TABLES + s * 8, 0x10 + s as u64);
        }
        assert!(
            graphics_root_flush(&cached, BIT_16, &all_cached)
                .unwrap()
                .is_empty()
        );
        // A group that has no cache is built even with no bit set.
        let w = graphics_root_flush(&c, 0, &groups).unwrap();
        assert!(w.iter().any(|x| x.offset == at::STAGE_TABLES));
        // A group with no descriptors and no override writes nothing.
        let empty = [Group {
            root_index: 0,
            descriptors: 0,
            allocated: None,
        }; 4];
        assert!(
            graphics_root_flush(&root_ctx(), 0xf, &empty)
                .unwrap()
                .is_empty()
        );
    }

    fn compute_ctx() -> Image {
        let mut c = root_ctx();
        c.set_u64(at::PSO_OBJECT_CACHE, OBJECT);
        c.set_u64(at::PSO_ENTRY_CACHE, ENTRY);
        c.set_u64(at::ROOT_SIGNATURE_CACHE, 0x500);
        c.set_u64(at::DIRTY_LOW, 0);
        c.set_u64(at::DIRTY_HIGH, 0x1);
        c
    }

    fn program(pso: u64, root_signature: u64) -> ComputeProgram {
        let unused = Group {
            root_index: 0xff,
            ..group(0)
        };
        ComputeProgram {
            pso,
            pso_bytes: bytes32(0x80),
            pso_gate_field: 0,
            root_signature,
            groups: [group(0x10), group(0x20), unused, unused],
        }
    }

    #[test]
    fn a_compute_pipeline_change_marks_the_graphics_state_to_be_sent_again() {
        let c = compute_ctx();
        let w = compute_flush_on_graphics(&c, 0x1, &program(0xc0c0, 0x500)).unwrap();
        let a = after(&c, &w);
        assert_eq!(a.u64(at::PSO_OBJECT_CACHE).unwrap(), 0xc0c0);
        assert_eq!(a.u64(at::PSO_ENTRY_CACHE).unwrap(), 0);
        assert_eq!(a.u64(at::DIRTY_LOW).unwrap(), 0x3ff_fffd_ffff);
        // The upper half is cleared at the end, and the group 0 table (bit 0) is cached.
        assert_eq!(a.u64(at::DIRTY_HIGH).unwrap(), 0);
        assert_eq!(a.u64(at::COMPUTE_TABLES).unwrap(), 0x10);
        let mut list = Image::new();
        list.apply(&w, Place::List);
        assert_eq!(list.bytes(at::LIST_PSO_COPY, 32).unwrap(), bytes32(0x80));
        // The same pipeline again leaves the graphics state alone.
        let w = compute_flush_on_graphics(&c, 0x1, &program(OBJECT, 0x500)).unwrap();
        assert!(
            w.iter()
                .all(|x| x.offset != at::DIRTY_LOW && x.offset != at::PSO_ENTRY_CACHE)
        );
        // The 2-bit field at 2 skips the change.
        let mut p = program(0xc0c0, 0x500);
        p.pso_gate_field = 2;
        let w = compute_flush_on_graphics(&c, 0x1, &p).unwrap();
        assert!(w.iter().all(|x| x.offset != at::PSO_OBJECT_CACHE));
    }

    #[test]
    fn a_root_signature_change_sets_bits_36_to_38_and_a_dispatch_puts_the_root_bits_back() {
        let mut c = compute_ctx();
        c.set_u8(at::DIRTY_HIGH_BYTE4, 0);
        let w = compute_flush_on_graphics(&c, 0, &program(OBJECT, 0x600)).unwrap();
        let sig = w
            .iter()
            .position(|x| x.offset == at::ROOT_SIGNATURE_CACHE)
            .unwrap();
        let byte = w
            .iter()
            .position(|x| x.offset == at::DIRTY_HIGH_BYTE4)
            .unwrap();
        assert!(sig < byte);
        assert_eq!(w[byte].bytes, vec![0x70]);
        assert_eq!(after(&c, &w).u64(at::DIRTY_HIGH).unwrap(), 0);
        // A draw's caller puts the root bits back into the upper half and sets the barrier
        // flag (E2b).
        c.set_u64(at::DIRTY_HIGH, 0);
        c.set_u64(at::DIRTY_LOW, 0);
        c.set_u8(at::BARRIER_FLAG, 0);
        let a = after(&c, &after_draw(&c, 0x1).unwrap());
        assert_eq!(a.u64(at::DIRTY_HIGH).unwrap(), ROOT_RESTORE);
        assert_eq!(a.u64(at::DIRTY_LOW).unwrap(), 0);
        assert_eq!(a.u8(at::BARRIER_FLAG).unwrap(), 1);
        // With none of those bits in the word it merged, only the flag is set.
        let w = after_draw(&c, 1 << 20).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].offset, at::BARRIER_FLAG);
        // A dispatch's caller puts them into the LOWER half, and sets no flag (E2d).
        let a = after(&c, &after_dispatch(&c, 0x1).unwrap());
        assert_eq!(a.u64(at::DIRTY_LOW).unwrap(), ROOT_RESTORE);
        assert_eq!(a.u64(at::DIRTY_HIGH).unwrap(), 0);
        assert_eq!(a.u8(at::BARRIER_FLAG).unwrap(), 0);
        assert!(after_dispatch(&c, 1 << 17).unwrap().is_empty());
    }

    #[test]
    fn the_compute_flush_refuses_bits_no_study_names() {
        let c = compute_ctx();
        for bit in [8u32, 16, 18, 20, 31, 32, 34, 39, 42] {
            assert_eq!(
                compute_flush_on_graphics(&c, 1u64 << bit, &program(OBJECT, 0x500)),
                Err(FlushError::UnnamedBits(1u64 << bit)),
                "bit {bit}"
            );
        }
        for bit in [0u32, 4, 12, 17, 33, 36, 38, 40, 41] {
            assert!(
                compute_flush_on_graphics(&c, 1u64 << bit, &program(OBJECT, 0x500)).is_ok(),
                "bit {bit}"
            );
        }
    }

    #[test]
    fn a_draw_a_dispatch_and_another_draw_leave_the_words_the_studies_describe() {
        let mut c = quiet();
        c.set_u64(at::DIRTY_LOW, 0);
        c.set_u64(at::DIRTY_HIGH, 0);
        c.set_u64(at::ROOT_SIGNATURE_CACHE, 0x500);
        for s in 0..4 {
            c.set_u64(at::COMPUTE_TABLES + s * 8, 0);
            c.set_u64(at::STAGE_OVERRIDES + s * 8, 0);
        }
        let apply = |c: &mut Image, w: &[Write]| c.apply(w, Place::Context);

        // Draw 1: the pipeline is looked up, the caches are set, the draw goes ahead.
        let w = graphics_state_flush(&c, &inputs(BIT_16)).unwrap();
        apply(&mut c, &w);
        let w = after_draw(&c, BIT_16).unwrap();
        apply(&mut c, &w);
        assert!(draw_goes_ahead(&c).unwrap());
        assert_eq!(c.u64(at::PSO_OBJECT_CACHE).unwrap(), OBJECT);
        assert_eq!(c.u64(at::PSO_ENTRY_CACHE).unwrap(), ENTRY);

        // The dispatch: a compute pipeline replaces the cache; the graphics half is all dirty.
        let w = compute_flush_on_graphics(&c, 0, &program(0xc0c0, 0x500)).unwrap();
        apply(&mut c, &w);
        let w = after_dispatch(&c, 0x1).unwrap();
        apply(&mut c, &w);
        assert_eq!(c.u64(at::PSO_OBJECT_CACHE).unwrap(), 0xc0c0);
        assert_eq!(c.u64(at::PSO_ENTRY_CACHE).unwrap(), 0);
        assert_eq!(c.u64(at::DIRTY_LOW).unwrap(), 0x3ff_fffd_ffff);
        assert_eq!(c.u64(at::DIRTY_HIGH).unwrap(), 0);

        // Draw 2: the lower half is dirty, with bits that no study names (8 to 11, 34, 35, 39):
        // the flush is refused, and the draw stays on the original function.
        let dirty = c.u64(at::DIRTY_LOW).unwrap();
        assert_eq!(
            graphics_state_flush(&c, &inputs(dirty)),
            Err(FlushError::UnnamedBits(dirty & !GRAPHICS_BITS))
        );
        assert_eq!(dirty & !GRAPHICS_BITS, 0x8c_0000_0f00);
        // With the named bits alone (what the original's flush would have been given), the
        // pipeline is looked up again and the entry cache holds the graphics pipeline once more.
        // Bits 27 and 28 are in it: the viewport and scissor the setters left are copied.
        c.set(at::VIEWPORT, &[1; 24]);
        c.set(at::SCISSOR, &[2; 16]);
        let w = graphics_state_flush(&c, &inputs(dirty & GRAPHICS_BITS)).unwrap();
        apply(&mut c, &w);
        assert_eq!(c.u64(at::PSO_OBJECT_CACHE).unwrap(), OBJECT);
        assert_eq!(c.u64(at::PSO_ENTRY_CACHE).unwrap(), ENTRY);
        assert!(draw_goes_ahead(&c).unwrap());
    }

    #[test]
    fn no_pipeline_no_draw() {
        let mut c = quiet();
        assert!(!draw_goes_ahead(&c).unwrap());
        c.set_u64(at::PSO_OBJECT_CACHE, 1);
        assert!(draw_goes_ahead(&c).unwrap());
    }

    #[test]
    fn every_write_names_its_study_and_level() {
        let mut c = quiet();
        c.set_u8(at::TOPOLOGY, 6);
        c.set_u32(at::STENCIL_REF, 3);
        let mut all = graphics_state_flush(
            &c,
            &inputs(BIT_16 | BIT_20 | BIT_22 | BIT_25 | BIT_26 | BIT_30),
        )
        .unwrap();
        all.extend(
            compute_flush_on_graphics(&compute_ctx(), 0x1, &program(0xc0c0, 0x600)).unwrap(),
        );
        assert!(all.len() > 10);
        for w in &all {
            assert!(!w.why.is_empty() && !w.bytes.is_empty(), "{w:?}");
            assert_eq!(w.level, Level::A, "{w:?}");
        }
        let studies: std::collections::HashSet<_> =
            all.iter().map(|w| format!("{:?}", w.study)).collect();
        assert!(studies.len() >= 4, "{studies:?}");
    }

    #[test]
    fn viewport_and_scissor_shadows_follow_bits_27_and_28_scissor_first() {
        let mut c = quiet();
        c.set(at::SCISSOR, &[3; 16]);
        c.set(at::VIEWPORT, &[5; 24]);
        // Bit 28 alone: only the scissor.
        let w = graphics_state_flush(&c, &inputs(BIT_28)).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!((w[0].offset, w[0].study), (at::SCISSOR_SHADOW, Study::E2f));
        assert_eq!(w[0].bytes, vec![3; 16]);
        // Bit 27: the scissor too (a viewport-only change re-sends it), scissor first.
        let w = graphics_state_flush(&c, &inputs(BIT_27)).unwrap();
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].offset, at::SCISSOR_SHADOW);
        assert_eq!(
            (w[1].offset, w[1].bytes.clone()),
            (at::VIEWPORT_SHADOW, vec![5; 24])
        );
        // They come after the depth bounds.
        let w = graphics_state_flush(&c, &inputs(BIT_30 | BIT_27)).unwrap();
        let bounds = w.iter().position(|x| x.offset == at::DEPTH_BOUNDS_SHADOW);
        let scissor = w.iter().position(|x| x.offset == at::SCISSOR_SHADOW);
        assert!(bounds.unwrap() < scissor.unwrap());
        // The shadow is written even when it already holds the value (the flush does not compare).
        c.set(at::SCISSOR_SHADOW, &[3; 16]);
        assert_eq!(graphics_state_flush(&c, &inputs(BIT_28)).unwrap().len(), 1);
        // Missing live fields are an error, not a guess.
        assert!(matches!(
            graphics_state_flush(&quiet(), &inputs(BIT_28)),
            Err(FlushError::MissingField(_))
        ));
    }

    #[test]
    fn bits_the_studies_name_but_the_flush_does_not_read_are_accepted() {
        let c = quiet();
        for bit in [32u32, 33, 40, 41] {
            assert_eq!(
                graphics_state_flush(&c, &inputs(1u64 << bit)).unwrap(),
                Vec::new(),
                "bit {bit}"
            );
        }
        // The upper half's reset word is accepted by the compute flush.
        let reset = 0x372_0002_f0ff;
        assert!(compute_flush_on_graphics(&compute_ctx(), reset, &program(OBJECT, 0x500)).is_ok());
    }

    #[test]
    fn a_pipeline_gate_field_over_two_bits_and_a_wrong_override_entry_are_errors() {
        let c = compute_ctx();
        for field in [0u8, 1, 2, 3] {
            let mut p = program(OBJECT, 0x500);
            p.pso_gate_field = field;
            assert!(
                compute_flush_on_graphics(&c, 0, &p).is_ok(),
                "field {field}"
            );
        }
        for field in [4u8, 7, 255] {
            let mut p = program(0xc0c0, 0x500);
            p.pso_gate_field = field;
            assert!(
                matches!(
                    compute_flush_on_graphics(&c, 0, &p),
                    Err(FlushError::Inconsistent(_))
                ),
                "field {field}"
            );
        }
        // An override miss whose pipeline names another entry than ctx+0x12330.
        let mut c = quiet();
        c.set_u64(at::PSO_OVERRIDE, 0x9000);
        let mut inp = inputs(0);
        inp.lookup = None;
        inp.override_entry = Some(Pipeline {
            entry: 0x9001,
            object: OBJECT,
            object_bytes: bytes32(1),
        });
        assert!(matches!(
            graphics_state_flush(&c, &inp),
            Err(FlushError::Inconsistent(_))
        ));
    }

    /// Every offset and mask, pinned to the literal the study gives. The flushes and the
    /// other tests use the constants, so a constant that moved would move both sides of those
    /// tests: this one does not use them to build its expectations.
    #[test]
    fn every_offset_and_mask_is_pinned_to_the_studys_literal() {
        let rows: &[(&str, u64, u64, &str)] = &[
            ("PSO_OVERRIDE", at::PSO_OVERRIDE as u64, 0x12330, "E2b"),
            (
                "PSO_ENTRY_CACHE",
                at::PSO_ENTRY_CACHE as u64,
                0x123b0,
                "E2b",
            ),
            (
                "PSO_OBJECT_CACHE",
                at::PSO_OBJECT_CACHE as u64,
                0x32148,
                "E2b, E2d",
            ),
            (
                "ROOT_SIGNATURE_CACHE",
                at::ROOT_SIGNATURE_CACHE as u64,
                0x32150,
                "E2d",
            ),
            (
                "STAGE_OVERRIDES",
                at::STAGE_OVERRIDES as u64,
                0x32160,
                "E2b",
            ),
            ("STAGE_TABLES", at::STAGE_TABLES as u64, 0x32180, "E2b"),
            ("COMPUTE_TABLES", at::COMPUTE_TABLES as u64, 0x479e0, "E2d"),
            ("PS_DEPTH_ORDER", at::PS_DEPTH_ORDER as u64, 0x47a88, "E2e"),
            ("SLOT_470", at::SLOT_470 as u64, 0x12360, "E2e"),
            (
                "SLOT_470_SHADOW",
                at::SLOT_470_SHADOW as u64,
                0x123e0,
                "E2e",
            ),
            ("STENCIL_REF", at::STENCIL_REF as u64, 0x12368, "E2e"),
            (
                "STENCIL_REF_SHADOW",
                at::STENCIL_REF_SHADOW as u64,
                0x123e8,
                "E2e",
            ),
            ("BLEND_FACTOR", at::BLEND_FACTOR as u64, 0x12310, "E2e"),
            (
                "BLEND_FACTOR_SHADOW",
                at::BLEND_FACTOR_SHADOW as u64,
                0x12390,
                "E2e",
            ),
            ("DEPTH_BOUNDS", at::DEPTH_BOUNDS as u64, 0x12370, "E2e"),
            (
                "DEPTH_BOUNDS_SHADOW",
                at::DEPTH_BOUNDS_SHADOW as u64,
                0x123f0,
                "E2e",
            ),
            ("SHADING_RATE", at::SHADING_RATE as u64, 0x12380, "E2e"),
            (
                "SHADING_RATE_SHADOW",
                at::SHADING_RATE_SHADOW as u64,
                0x12400,
                "E2e",
            ),
            ("TOPOLOGY", at::TOPOLOGY as u64, 0x1237d, "E2c"),
            (
                "TOPOLOGY_SHADOW",
                at::TOPOLOGY_SHADOW as u64,
                0x123fd,
                "E2c",
            ),
            (
                "DEPTH_STENCIL_ID",
                at::DEPTH_STENCIL_ID as u64,
                0x1236e,
                "E2a",
            ),
            (
                "DEPTH_STENCIL_SHADOW",
                at::DEPTH_STENCIL_SHADOW as u64,
                0x123ee,
                "E2a",
            ),
            ("TRACKING", at::TRACKING as u64, 0x1220c, "E2a"),
            ("BARRIER_FLAG", at::BARRIER_FLAG as u64, 0x121a4, "E2a, E2b"),
            ("DIRTY_LOW", at::DIRTY_LOW as u64, 0x12520, "E2b"),
            ("DIRTY_HIGH", at::DIRTY_HIGH as u64, 0x12528, "E2d"),
            (
                "DIRTY_HIGH_BYTE4",
                at::DIRTY_HIGH_BYTE4 as u64,
                0x1252c,
                "E2d",
            ),
            ("VIEWPORT", at::VIEWPORT as u64, 0x12338, "E2f"),
            (
                "VIEWPORT_SHADOW",
                at::VIEWPORT_SHADOW as u64,
                0x123b8,
                "E2f",
            ),
            ("SCISSOR", at::SCISSOR as u64, 0x12350, "E2f"),
            ("SCISSOR_SHADOW", at::SCISSOR_SHADOW as u64, 0x123d0, "E2f"),
            ("LIST_PSO_COPY", at::LIST_PSO_COPY as u64, 0x544, "E2b"),
            ("PSO_GATE", PSO_GATE, 0x80fd_0000, "E2b"),
            ("PSO_INJECT", PSO_INJECT, 0x70_0001_0000, "E2b"),
            ("TARGET_GATE", TARGET_GATE, 0x50_0000, "E2a, E2b"),
            ("DEPTH_BOUNDS_GATE", DEPTH_BOUNDS_GATE, 0x4050_0000, "E2e"),
            (
                "ALL_GRAPHICS_DIRTY",
                ALL_GRAPHICS_DIRTY,
                0x3ff_fffd_ffff,
                "E2d",
            ),
            ("ROOT_RESTORE", ROOT_RESTORE, 0x70_0000_f0ff, "E2b, E2d"),
            (
                "GRAPHICS_BITS",
                GRAPHICS_BITS,
                0x373_ffff_f0ff | 0x3_0000_0000 | 0x300_0000_0000,
                "E2a to E2f",
            ),
            ("COMPUTE_BITS", COMPUTE_BITS, 0x372_0002_f0ff, "E2d"),
        ];
        for (name, have, want, study) in rows {
            assert_eq!(have, want, "{name} ({study}) moved");
        }
    }

    #[test]
    fn every_write_in_a_rich_flush_has_the_offset_and_bytes_a_hand_written_image_says() {
        let mut c = quiet();
        c.set_u8(at::TOPOLOGY, 6);
        c.set_u32(at::SHADING_RATE, 0x0900_0a0b);
        c.set_u32(at::STENCIL_REF, 9);
        c.set(at::BLEND_FACTOR, &[2; 16]);
        c.set_u16(at::DEPTH_STENCIL_ID, 0x0a0b);
        let w = graphics_state_flush(&c, &inputs(BIT_16 | BIT_20 | BIT_25 | BIT_26)).unwrap();
        // The image with literal offsets, not the constants.
        let mut hand = c.clone();
        hand.set_u8(0x123fd, 6);
        hand.set_u32(0x12400, 0x0900_0a0b);
        hand.set_u64(0x123b0, ENTRY);
        hand.set_u64(0x32148, OBJECT);
        hand.set_u8(0x47a88, 1);
        hand.set_u32(0x123e8, 9);
        hand.set(0x12390, &[2; 16]);
        hand.set_u16(0x123ee, 0x0a0b);
        hand.set_u8(0x121a4, 1);
        hand.set(0x123f0, &default_bounds());
        assert_eq!(after(&c, &w), hand);
        let mut list = Image::new();
        list.apply(&w, Place::List);
        assert_eq!(list.bytes(0x544, 32).unwrap(), bytes32(0x40));
    }

    /// The image as P40 wrote it, kept as the reference the dense one is held to: a tree with a
    /// node per byte.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    struct TreeImage(BTreeMap<u32, u8>);

    impl TreeImage {
        fn set(&mut self, offset: u32, bytes: &[u8]) {
            for (i, b) in bytes.iter().enumerate() {
                self.0.insert(offset + i as u32, *b);
            }
        }

        fn bytes(&self, offset: u32, len: u32) -> Result<Vec<u8>, FlushError> {
            (0..len)
                .map(|i| {
                    self.0
                        .get(&(offset + i))
                        .copied()
                        .ok_or(FlushError::MissingField(offset + i))
                })
                .collect()
        }

        fn u8(&self, offset: u32) -> Result<u8, FlushError> {
            Ok(self.bytes(offset, 1)?[0])
        }

        fn u16(&self, offset: u32) -> Result<u16, FlushError> {
            Ok(u16::from_le_bytes(
                self.bytes(offset, 2)?.try_into().unwrap(),
            ))
        }

        fn u32(&self, offset: u32) -> Result<u32, FlushError> {
            Ok(u32::from_le_bytes(
                self.bytes(offset, 4)?.try_into().unwrap(),
            ))
        }

        fn u64(&self, offset: u32) -> Result<u64, FlushError> {
            Ok(u64::from_le_bytes(
                self.bytes(offset, 8)?.try_into().unwrap(),
            ))
        }

        fn apply(&mut self, writes: &[Write], place: Place) {
            for w in writes.iter().filter(|w| w.place == place) {
                self.set(w.offset, &w.bytes);
            }
        }
    }

    /// SplitMix64.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        /// An offset in or near a window, across its edges, or anywhere below `0x50000`.
        fn offset(&mut self) -> u32 {
            if self.below(8) == 0 {
                return self.below(0x50000) as u32;
            }
            let (start, end) = WINDOWS[self.below(WINDOWS.len() as u64) as usize];
            let span = u64::from(end - start) + 80;
            (u64::from(start) + self.below(span)).saturating_sub(40) as u32
        }
    }

    /// Every field `at` names, with its length.
    const FIELDS: [(u32, u32); 32] = [
        (at::LIST_PSO_COPY, 32),
        (at::BARRIER_FLAG, 1),
        (at::TRACKING, 1),
        (at::BLEND_FACTOR, 16),
        (at::PSO_OVERRIDE, 8),
        (at::VIEWPORT, 24),
        (at::SCISSOR, 16),
        (at::SLOT_470, 8),
        (at::STENCIL_REF, 4),
        (at::DEPTH_STENCIL_ID, 2),
        (at::DEPTH_BOUNDS, 8),
        (at::TOPOLOGY, 1),
        (at::SHADING_RATE, 4),
        (at::BLEND_FACTOR_SHADOW, 16),
        (at::PSO_ENTRY_CACHE, 8),
        (at::VIEWPORT_SHADOW, 24),
        (at::SCISSOR_SHADOW, 16),
        (at::SLOT_470_SHADOW, 8),
        (at::STENCIL_REF_SHADOW, 4),
        (at::DEPTH_STENCIL_SHADOW, 2),
        (at::DEPTH_BOUNDS_SHADOW, 8),
        (at::TOPOLOGY_SHADOW, 1),
        (at::SHADING_RATE_SHADOW, 4),
        (at::DIRTY_LOW, 8),
        (at::DIRTY_HIGH, 8),
        (at::DIRTY_HIGH_BYTE4, 1),
        (at::PSO_OBJECT_CACHE, 8),
        (at::ROOT_SIGNATURE_CACHE, 8),
        (at::STAGE_OVERRIDES, 32),
        (at::STAGE_TABLES, 32),
        (at::COMPUTE_TABLES, 32),
        (at::PS_DEPTH_ORDER, 1),
    ];

    /// The context ranges a draw's copy takes with every dirty bit (P37 and P56,
    /// `flush_snapshot`): 979 bytes.
    const DRAW_COPY: [(u32, usize); 7] = [
        (0x121a4, 1),
        (0x1220c, 1),
        (0x12310, 0x380),
        (0x127c8, 8),
        (0x32148, 8),
        (0x32160, 0x40),
        (0x47a88, 1),
    ];

    #[test]
    fn every_field_and_a_draw_s_copy_lie_in_the_windows() {
        for (offset, len) in FIELDS {
            assert!(dense_run(offset, len as usize).is_some(), "{offset:#x}");
        }
        for (offset, len) in DRAW_COPY {
            assert!(dense_run(offset, len).is_some(), "{offset:#x}");
        }
        assert_eq!(DRAW_COPY.iter().map(|&(_, len)| len).sum::<usize>(), 979);
        assert!(WINDOWS.windows(2).all(|w| w[0].1 <= w[1].0));
        assert_eq!(DENSE, 32 + 0x62c + 0x58 + 0xa9);
    }

    /// A random write, to the context or to the list.
    fn random_write(rng: &mut Rng) -> Write {
        let len = rng.below(40) as usize;
        Write {
            place: if rng.below(4) == 0 {
                Place::List
            } else {
                Place::Context
            },
            offset: rng.offset(),
            bytes: (0..len).map(|_| rng.next() as u8).collect(),
            study: Study::E2b,
            level: Level::A,
            why: "a random write",
        }
    }

    #[test]
    fn the_dense_image_reads_and_compares_as_the_tree_did() {
        const CONTEXTS: usize = 100_000;
        let mut rng = Rng(0x58);
        let mut kept = (Image::new(), TreeImage::default());
        let mut read = 0;
        for n in 0..CONTEXTS {
            let (mut dense, mut tree) = (Image::new(), TreeImage::default());
            let mut written = Vec::new();
            for _ in 0..rng.below(8) {
                let offset = rng.offset();
                let value: Vec<u8> = (0..rng.below(32)).map(|_| rng.next() as u8).collect();
                dense.set(offset, &value);
                tree.set(offset, &value);
                written.push(offset);
            }
            let writes: Vec<Write> = (0..rng.below(4)).map(|_| random_write(&mut rng)).collect();
            let place = if rng.below(2) == 0 {
                Place::Context
            } else {
                Place::List
            };
            dense.apply(&writes, place);
            tree.apply(&writes, place);
            for _ in 0..6 {
                // Half the reads start where something was written.
                let offset = match written.len() {
                    0 => rng.offset(),
                    n if rng.below(2) == 0 => written[rng.below(n as u64) as usize],
                    _ => rng.offset(),
                };
                let len = rng.below(40) as u32;
                assert_eq!(dense.u8(offset), tree.u8(offset), "u8 {offset:#x}");
                assert_eq!(dense.u16(offset), tree.u16(offset), "u16 {offset:#x}");
                assert_eq!(dense.u32(offset), tree.u32(offset), "u32 {offset:#x}");
                assert_eq!(dense.u64(offset), tree.u64(offset), "u64 {offset:#x}");
                let bytes = dense.bytes(offset, len);
                assert_eq!(bytes, tree.bytes(offset, len), "bytes {offset:#x}+{len}");
                read += usize::from(bytes.is_ok() && len > 0);
            }
            if n % 8 == 0 {
                let held: BTreeMap<u32, u8> = dense.iter().collect();
                assert_eq!(held, tree.0);
            }
            if n % 1000 == 0 {
                let tree = format!("{tree:?}").replacen("TreeImage", "Image", 1);
                assert_eq!(format!("{dense:?}"), tree);
            }
            // Equal when they hold the same bytes, however each was made.
            if n % 16 == 0 {
                let mut rebuilt = Image::new();
                for (&offset, &byte) in tree.0.iter().rev() {
                    rebuilt.set_u8(offset, byte);
                }
                assert!(rebuilt == dense);
            }
            assert_eq!(dense == kept.0, tree == kept.1);
            if rng.below(2) == 0 {
                kept = (dense, tree);
            }
        }
        println!("of {CONTEXTS} images, reads that found every byte: {read}");
        assert!(read > CONTEXTS / 10, "{read}");
    }

    /// A steady frame: a draw's copy made into an image, then the draw's flushes and a
    /// dispatch's, each one's writes put back. The image's bytes stay inline: the list for
    /// other offsets has never held anything, so neither the image nor `Run`'s clones of it
    /// reached the heap.
    #[test]
    fn a_steady_frame_keeps_the_image_off_the_heap() {
        let mut c = Image::new();
        let mut rng = Rng(0x5858);
        for (offset, len) in DRAW_COPY {
            let value: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            c.set(offset, &value);
        }
        let quiet = quiet();
        for (offset, byte) in quiet.iter() {
            c.set_u8(offset, byte);
        }
        c.set_u64(at::DIRTY_LOW, 0);
        c.set_u64(at::DIRTY_HIGH, 0);
        c.set_u64(at::ROOT_SIGNATURE_CACHE, 0x500);
        for s in 0..4 {
            c.set_u64(at::STAGE_TABLES + s * 8, 0);
            c.set_u64(at::STAGE_OVERRIDES + s * 8, 0);
            c.set_u64(at::COMPUTE_TABLES + s * 8, 0);
        }
        let groups = [group(0x1100), group(0x2200), group(0x3300), group(0x4400)];
        let mut list = Image::new();
        for _ in 0..3 {
            let w = graphics_state_flush(&c, &inputs(BIT_16 | BIT_25 | BIT_26)).unwrap();
            c.apply(&w, Place::Context);
            list.apply(&w, Place::List);
            let w = graphics_root_flush(&c, 0xf, &groups).unwrap();
            c.apply(&w, Place::Context);
            let w = after_draw(&c, BIT_16).unwrap();
            c.apply(&w, Place::Context);
            assert!(draw_goes_ahead(&c).unwrap());
            let w = compute_flush_on_graphics(&c, 0, &program(0xc0c0, 0x600)).unwrap();
            c.apply(&w, Place::Context);
            let w = after_dispatch(&c, 0x1).unwrap();
            c.apply(&w, Place::Context);
        }
        assert_eq!(c.rest.capacity(), 0);
        assert_eq!(c.clone().rest.capacity(), 0);
        assert_eq!(list.rest.capacity(), 0);
        assert_eq!(list.bytes(at::LIST_PSO_COPY, 32).unwrap(), bytes32(0x40));
    }

    /// What one image costs, tree against dense: made from a draw's copy (979 bytes in 7
    /// ranges), cloned once (as `Run::new` does), and every field `at` names read. Also one
    /// state flush on the dense image. Not a gate: run with
    /// `cargo test --release -p porto-model what_an_image_costs -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn what_an_image_costs_tree_against_dense() {
        use std::hint::black_box;
        use std::time::Instant;
        const CALLS: u32 = 2000;
        const REPEATS: usize = 7;
        let copy: Vec<(u32, Vec<u8>)> = DRAW_COPY
            .iter()
            .map(|&(offset, len)| (offset, (0..len).map(|i| i as u8).collect()))
            .collect();
        let median = |mut ns: [u128; REPEATS]| {
            ns.sort_unstable();
            ns[REPEATS / 2]
        };
        let mut tree_ns = [0; REPEATS];
        let mut dense_ns = [0; REPEATS];
        let mut flush_ns = [0; REPEATS];
        for repeat in 0..REPEATS {
            let start = Instant::now();
            for _ in 0..CALLS {
                let mut image = TreeImage::default();
                for (offset, bytes) in &copy {
                    image.set(*offset, bytes);
                }
                let image = black_box(image.clone());
                for (offset, _) in FIELDS {
                    let _ = black_box(image.u8(black_box(offset)));
                }
            }
            tree_ns[repeat] = start.elapsed().as_nanos() / u128::from(CALLS);

            let start = Instant::now();
            for _ in 0..CALLS {
                let mut image = Image::new();
                for (offset, bytes) in &copy {
                    image.set(*offset, bytes);
                }
                let image = black_box(image.clone());
                for (offset, _) in FIELDS {
                    let _ = black_box(image.u8(black_box(offset)));
                }
            }
            dense_ns[repeat] = start.elapsed().as_nanos() / u128::from(CALLS);

            let mut image = Image::new();
            for (offset, bytes) in &copy {
                image.set(*offset, bytes);
            }
            let c = {
                let mut c = quiet();
                for (offset, byte) in image.iter() {
                    c.set_u8(offset, byte);
                }
                c
            };
            let input = inputs(BIT_16 | BIT_25 | BIT_26);
            let start = Instant::now();
            for _ in 0..CALLS {
                black_box(graphics_state_flush(black_box(&c), &input).is_ok());
            }
            flush_ns[repeat] = start.elapsed().as_nanos() / u128::from(CALLS);
        }
        println!(
            "per image, median of {REPEATS}: tree {} ns, dense {} ns; a state flush on the dense \
             image {} ns (tree {tree_ns:?}, dense {dense_ns:?}, flush {flush_ns:?})",
            median(tree_ns),
            median(dense_ns),
            median(flush_ns),
        );
    }
}
