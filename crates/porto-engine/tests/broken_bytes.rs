//! Broken bytes never crash a crate (piece P34, porto#514).
//!
//! Every public function of a `porto-*` crate that reads bytes is in [`READERS`], with those that
//! take raw values the game wrote (the two `decode_dirty`, `indexed_draw`, and the distiller's
//! two plans). Each one is fed cut, random and damaged bytes from one fixed seed, each call
//! inside `catch_unwind`. A reader may return an error; it may never panic.
//!
//! - `broken_bytes_never_panic` runs [`CASES`] cases, the readers taking turns, on a thread of
//!   their own. It fails when a case panics, and when the run is not done after
//!   [`TIME_LIMIT`]: a reader that never returns is named with the seed of the case it was
//!   on. It also fails when under [`DECODED_AT_LEAST`] of a reader's cases decode anything, so
//!   that the inputs reach past the first check.
//! - `every_reader_is_in_the_list` is ignored, and reviewers run it with
//!   `cargo test -p porto-engine --test broken_bytes every_reader_is_in_the_list -- --ignored`.
//!   It scans the crates' sources: a public function that takes bytes and is in neither
//!   [`READERS`] nor [`NOT_READERS`] fails it, and so does a line of either list whose
//!   function is gone. It sees `pub fn` and `pub const fn` lines before a file's first
//!   `#[cfg(test)]`, and no trait method; no public function comes after a `#[cfg(test)]` and
//!   no public trait method takes bytes today. "Takes bytes" means a `[u8]` slice, a `Vec<u8>`
//!   (but not a `&mut Vec<u8>` a writer fills), a `[u8; N]` array, or one of [`BYTE_TYPES`].
//! - A failing case prints its reader and its seed. To rerun it alone, put both in
//!   [`ONE_CASE`] and run
//!   `cargo test -p porto-engine --test broken_bytes one_case -- --ignored --nocapture`.
//! - A huge allocation is not caught: one that fails aborts the process without naming the
//!   seed, and one that succeeds is not noticed, since counting allocations needs `unsafe`.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::hint::black_box;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Once};
use std::thread;
use std::time::{Duration, Instant};

use porto_descriptors::static_samplers::{SamplerState, SamplerTable};
use porto_memory::distil::{
    Dimension, DistilError, DistilPlan, Format, PAGE_BYTES, Swizzle, TextureDesc,
};
use porto_model::input_assembly::{self as ia, Fetch, Window};
use porto_model::output_state as os;
use porto_model::reader::Reader;
use porto_model::render_targets::{self as rt, FieldSpec};
use porto_model::viewport_scissor as vs;
use porto_recorder::commands::{self as cmd, Command, CommandList};
use porto_recorder::ledger::RecordingPath;
use porto_replay::format::{
    BuildHash, ConsoleProfile, EventKind, FrameFile, Manifest, MemoryDelta, MemoryRange, Sequence,
    TranslatorVersion,
};
use porto_types::{ContextId, GameAddress, GameRange, ResourceId};

/// The seed every run starts from.
const SEED: u64 = 0x5034_b0f0_2026_1205;

/// Cases in one run of `broken_bytes_never_panic`.
const CASES: u64 = 1_000_000;

/// The longest a run may take. It is wall-clock time, so a machine busy with other work can
/// pass it too; the run's time is printed, per run, for that reason.
const TIME_LIMIT: Duration = Duration::from_secs(60);

/// The case `one_case` reruns: a reader as a failure names it, and the case's seed.
const ONE_CASE: (&str, u64) = ("porto-model/src/reader.rs: new", 0);

/// One function that reads bytes, and how to feed it.
struct Entry {
    /// The file that declares it, from `crates/`.
    file: &'static str,
    /// Its name, as the file declares it.
    function: &'static str,
    /// Makes one case's input from the case's generator.
    make: fn(&mut Rng) -> Input,
    /// Calls the function on the input: whether it decoded something.
    read: fn(&Input) -> bool,
}

impl Entry {
    fn name(&self) -> String {
        format!("{}: {}", self.file, self.function)
    }
}

/// Uses a result, so that the call is not left out: whether it is `Ok`.
fn keep<T, E>(result: Result<T, E>) -> bool {
    let ok = result.is_ok();
    keep_value(result);
    ok
}

/// Uses a value, so that the call is not left out.
fn keep_value<T>(value: T) -> bool {
    black_box(value);
    true
}

/// The readers on `main`, crate by crate. A reader that merges later gets its line here.
const READERS: &[Entry] = &[
    Entry {
        file: "porto-descriptors/src/static_samplers.rs",
        function: "from_bytes",
        make: samplers,
        read: |input| keep(SamplerTable::from_bytes(&input.bytes)),
    },
    Entry {
        file: "porto-memory/src/distil.rs",
        function: "texture",
        make: texture_desc,
        read: |input| keep(DistilPlan::texture(&texture(&input.raw))),
    },
    Entry {
        file: "porto-memory/src/distil.rs",
        function: "buffer",
        make: |rng| Input {
            word: edge(rng),
            ..Input::default()
        },
        read: |input| keep(DistilPlan::buffer(input.word)),
    },
    Entry {
        file: "porto-memory/src/distil.rs",
        function: "distil_page",
        make: page,
        read: |input| {
            let Ok(plan) = plan(input) else {
                return false;
            };
            let mut out = vec![0; input.values[0] as usize];
            keep(plan.distil_page(input.word as usize, &input.bytes, &mut out))
        },
    },
    Entry {
        file: "porto-memory/src/distil.rs",
        function: "distil_page_with_scratch",
        make: page,
        read: |input| {
            let Ok(plan) = plan(input) else {
                return false;
            };
            let mut out = vec![0; input.values[0] as usize];
            let mut scratch = vec![0; input.values[1] as usize];
            let index = input.word as usize;
            keep(plan.distil_page_with_scratch(index, &input.bytes, &mut out, &mut scratch))
        },
    },
    Entry {
        file: "porto-memory/src/distil.rs",
        function: "distil_tail_mip",
        make: tail_mip,
        read: |input| {
            let Ok(plan) = plan(input) else {
                return false;
            };
            let mut out = vec![0; input.values[0] as usize];
            let (mip, row_pitch) = (input.word as u32, input.values[1] as usize);
            keep(plan.distil_tail_mip(mip, &input.bytes, &mut out, row_pitch))
        },
    },
    Entry {
        file: "porto-model/src/input_assembly.rs",
        function: "flush",
        make: input_assembly,
        read: |input| {
            let context = input.window();
            let result = ia::flush(&context, &input.game, &ia::BUILD_1_0_2_1, input.word);
            keep(result)
        },
    },
    Entry {
        file: "porto-model/src/input_assembly.rs",
        function: "indexed_draw",
        make: draw_values,
        read: |input| {
            let topology = input.word as u8;
            let [vertices, first_vertex] = input.values;
            keep(ia::indexed_draw(topology, vertices, first_vertex))
        },
    },
    Entry {
        file: "porto-model/src/output_state.rs",
        function: "flush",
        make: output_state,
        read: |input| {
            let context = input.window();
            let image = GameAddress(input.image);
            let result = os::flush(&context, &input.game, &os::BUILD_1_0_2_1, image, input.word);
            keep(result)
        },
    },
    Entry {
        file: "porto-model/src/reader.rs",
        function: "new",
        make: reads,
        read: |input| {
            let reader = Reader::new(&input.bytes);
            let at = input.word as usize;
            let small = [
                keep(reader.u8(at)),
                keep(reader.u16(at)),
                keep(reader.u32(at)),
            ];
            let large = [
                keep(reader.u64(at)),
                keep(reader.f32(at)),
                keep(reader.bytes::<16>(at)),
            ];
            small.contains(&true) || large.contains(&true)
        },
    },
    Entry {
        file: "porto-model/src/render_targets.rs",
        function: "decode_dirty",
        make: dirty_word,
        read: |input| keep_value(rt::decode_dirty(input.word)),
    },
    Entry {
        file: "porto-model/src/render_targets.rs",
        function: "decode_window",
        make: rt_window,
        read: |input| keep(rt::decode_window(&input.bytes)),
    },
    Entry {
        file: "porto-model/src/render_targets.rs",
        function: "decode_window_with",
        make: rt_window,
        read: |input| {
            let layout = rt_window_layout(input.layout);
            keep(rt::decode_window_with(&input.bytes, &layout))
        },
    },
    Entry {
        file: "porto-model/src/render_targets.rs",
        function: "decode_context",
        make: rt_context,
        read: |input| keep(rt::decode_context(&input.bytes, input.word)),
    },
    Entry {
        file: "porto-model/src/render_targets.rs",
        function: "decode_context_with",
        make: rt_context,
        read: |input| {
            let layout = rt_context_layout(input.layout);
            keep(rt::decode_context_with(&input.bytes, input.word, &layout))
        },
    },
    Entry {
        file: "porto-model/src/render_targets.rs",
        function: "decode_view_record",
        make: rt_view_record,
        read: |input| keep(rt::decode_view_record(&input.bytes)),
    },
    Entry {
        file: "porto-model/src/render_targets.rs",
        function: "decode_view_record_with",
        make: rt_view_record,
        read: |input| {
            let layout = rt_view_record_layout(input.layout);
            keep(rt::decode_view_record_with(&input.bytes, &layout))
        },
    },
    Entry {
        file: "porto-model/src/viewport_scissor.rs",
        function: "decode_dirty",
        make: dirty_word,
        read: |input| keep_value(vs::decode_dirty(input.word)),
    },
    Entry {
        file: "porto-model/src/viewport_scissor.rs",
        function: "decode_window",
        make: vs_window,
        read: |input| keep(vs::decode_window(&input.bytes)),
    },
    Entry {
        file: "porto-model/src/viewport_scissor.rs",
        function: "decode_window_with",
        make: vs_window,
        read: |input| {
            let layout = vs_window_layout(input.layout);
            keep(vs::decode_window_with(&input.bytes, &layout))
        },
    },
    Entry {
        file: "porto-model/src/viewport_scissor.rs",
        function: "decode_flush_from_window",
        make: vs_window,
        read: |input| keep(vs::decode_flush_from_window(&input.bytes, input.word)),
    },
    Entry {
        file: "porto-model/src/viewport_scissor.rs",
        function: "decode_flush_from_window_with",
        make: vs_window,
        read: |input| {
            let layout = vs_window_layout(input.layout);
            let result = vs::decode_flush_from_window_with(&input.bytes, input.word, &layout);
            keep(result)
        },
    },
    Entry {
        file: "porto-model/src/viewport_scissor.rs",
        function: "decode_context",
        make: vs_context,
        read: |input| keep(vs::decode_context(&input.bytes, input.word)),
    },
    Entry {
        file: "porto-model/src/viewport_scissor.rs",
        function: "decode_context_with",
        make: vs_context,
        read: |input| {
            let layout = vs_context_layout(input.layout);
            keep(vs::decode_context_with(&input.bytes, input.word, &layout))
        },
    },
    Entry {
        file: "porto-recorder/src/commands.rs",
        function: "decode",
        make: command_stream,
        read: |input| keep(cmd::decode(&input.bytes)),
    },
    Entry {
        file: "porto-replay/src/format.rs",
        function: "decode",
        make: frame_file,
        read: |input| keep(FrameFile::decode(&input.bytes)),
    },
];

/// Public functions that the scan finds but that read no bytes from outside, and why.
const NOT_READERS: &[(&str, &str, &str)] = &[
    (
        "porto-descriptors/src/static_samplers.rs",
        "persist",
        "writes the table to a file",
    ),
    (
        "porto-descriptors/src/static_samplers.rs",
        "load",
        "reads a file and gives its bytes to from_bytes, which the list covers",
    ),
    (
        "porto-replay/src/format.rs",
        "write",
        "writes the frame to a file",
    ),
    (
        "porto-replay/src/format.rs",
        "read",
        "reads a file and gives its bytes to decode, which the list covers",
    ),
    (
        "porto-replay/src/format.rs",
        "is_inside_private",
        "looks at a path's folders, and reads no file",
    ),
    (
        "porto-replay/src/format.rs",
        "push_event",
        "keeps an event's payload in the frame; decode reads it back, which the list covers",
    ),
    (
        "porto-replay/src/format.rs",
        "set_context_bytes",
        "keeps a context's bytes in the frame; decode reads them back, which the list covers",
    ),
    (
        "porto-replay/src/format.rs",
        "new",
        "MemoryImage::new keeps the bytes as the image; it parses nothing",
    ),
    (
        "porto-resources/src/address_map.rs",
        "set_window",
        "its Window is a range of addresses, not bytes",
    ),
];

/// What one case gives a reader. Each reader uses the fields it needs.
#[derive(Default)]
struct Input {
    /// The bytes: a buffer, a window or a whole context.
    bytes: Vec<u8>,
    /// For a window: the context offset its first byte has.
    start: usize,
    /// A dirty word, an offset or a raw value from the game.
    word: u64,
    /// Where the executable is loaded.
    image: u64,
    /// Two more raw values, or the lengths of the buffers a reader writes into.
    values: [u32; 2],
    /// A texture's description, as [`texture`] reads it.
    raw: [u64; 8],
    /// For the distiller: a page-pool buffer of this many bytes, or 0 for the texture in `raw`.
    buffer: u64,
    /// The seed of a moved layout, or 0 for build 1.0.2.1's.
    layout: u64,
    /// The bytes outside the context.
    game: Game,
}

impl Input {
    fn window(&self) -> Window<'_> {
        Window {
            start: self.start,
            reader: Reader::new(&self.bytes),
        }
    }

    fn describe(&self) -> String {
        format!(
            "{} bytes, start {:#x}, word {:#x}, image {:#x}, values {:#x} {:#x}, raw {:x?}, \
             buffer {:#x}, layout {:#x}, {} fetchable buffers",
            self.bytes.len(),
            self.start,
            self.word,
            self.image,
            self.values[0],
            self.values[1],
            self.raw,
            self.buffer,
            self.layout,
            self.game.pool.len(),
        )
    }
}

/// The game's memory outside the context, as a broken caller might copy it: an address gives
/// one of a few buffers, often cut to the length asked, sometimes shorter or longer, and
/// sometimes nothing.
#[derive(Default)]
struct Game {
    seed: u64,
    pool: Vec<Vec<u8>>,
}

impl Fetch for Game {
    fn fetch(&self, at: GameAddress, len: usize) -> Option<Reader<'_>> {
        let pick = mix(self.seed ^ at.0 ^ (len as u64).rotate_left(32));
        if self.pool.is_empty() || pick.is_multiple_of(8) {
            return None;
        }
        let bytes = &self.pool[(pick >> 8) as usize % self.pool.len()];
        let bytes = if pick % 8 < 6 {
            &bytes[..len.min(bytes.len())]
        } else {
            bytes
        };
        Some(Reader::new(bytes))
    }
}

/// SplitMix64: small, std only, and the same on every machine.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        mix(self.0)
    }

    /// A number in `0..n`, `n` above 0.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }

    fn fill(&mut self, bytes: &mut [u8]) {
        for chunk in bytes.chunks_mut(8) {
            let word = self.next().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut bytes = vec![0; len];
        self.fill(&mut bytes);
        bytes
    }
}

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The seed of case `case`.
fn case_seed(case: u64) -> u64 {
    mix(SEED ^ mix(case))
}

/// Values at the edges: small counts, the limits the decoders know, signs, floats that are not
/// numbers, and the ends of each width.
const EDGES: &[u64] = &[
    0,
    1,
    2,
    3,
    4,
    5,
    6,
    7,
    8,
    9,
    0x11,
    0x13,
    31,
    32,
    33,
    0x7f,
    0x80,
    0xff,
    0x100,
    127,
    128,
    129,
    2047,
    2048,
    2049,
    0xfff,
    0x1000,
    0x7fff,
    0x8000,
    0xffff,
    0x1_0000,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    0x1_0000_0000,
    0x7fff_ffff_ffff_ffff,
    0x8000_0000_0000_0000,
    0xffff_ffff_ffff_fff8,
    u64::MAX,
    0x3f80_0000, // 1.0
    0xbf80_0000, // -1.0
    0x7fc0_0000, // NaN
    0xffc0_0001, // NaN with a payload
    0x7f80_0000, // infinity
    0xff80_0000, // minus infinity
    0x4f00_0000, // 2^31
    0xcf00_0000, // -2^31
    0x7149_f2ca, // 1e30
    0x0000_0001, // the smallest subnormal
    0x0000_0004_0000_0010,
    0x0000_0100_0000_0004,
];

/// An edge, or a random value.
fn edge(rng: &mut Rng) -> u64 {
    if rng.one_in(4) {
        rng.next()
    } else {
        rng.pick(EDGES)
    }
}

/// Writes `value`'s low `size` bytes at `offset`, if they fit.
fn put(bytes: &mut [u8], offset: usize, size: usize, value: u64) {
    if let Some(field) = offset
        .checked_add(size)
        .and_then(|end| bytes.get_mut(offset..end))
    {
        field.copy_from_slice(&value.to_le_bytes()[..size]);
    }
}

/// Puts edge values into about half of `fields`, each `(offset, size)`. A field wider than 8
/// bytes is taken as an array of 8-byte words.
fn sprinkle(rng: &mut Rng, bytes: &mut [u8], fields: &[(usize, usize)]) {
    for &(offset, size) in fields {
        let (step, count) = if size > 8 { (8, size / 8) } else { (size, 1) };
        for i in 0..count {
            if rng.one_in(2) {
                let value = edge(rng);
                put(bytes, offset + i * step, step, value);
            }
        }
    }
}

/// Damages good bytes: cut, bits flipped, a run overwritten, bytes added, or left whole.
fn damage(rng: &mut Rng, mut bytes: Vec<u8>) -> Vec<u8> {
    match rng.below(8) {
        0 => {}
        1 | 2 => bytes.truncate(rng.below(bytes.len() as u64 + 1) as usize),
        3 | 4 => flip(rng, &mut bytes),
        5 => {
            bytes.truncate(rng.below(bytes.len() as u64 + 1) as usize);
            flip(rng, &mut bytes);
        }
        6 => {
            if !bytes.is_empty() {
                let at = rng.below(bytes.len() as u64) as usize;
                let len = (rng.below(16) as usize + 1).min(bytes.len() - at);
                rng.fill(&mut bytes[at..at + len]);
            }
        }
        _ => {
            let more = rng.below(64) as usize;
            let tail = rng.bytes(more);
            bytes.extend_from_slice(&tail);
        }
    }
    bytes
}

/// Flips 1 to 8 bits.
fn flip(rng: &mut Rng, bytes: &mut [u8]) {
    if bytes.is_empty() {
        return;
    }
    for _ in 0..rng.below(8) + 1 {
        let at = rng.below(bytes.len() as u64) as usize;
        bytes[at] ^= 1 << rng.below(8);
    }
}

/// A length around `full`: most often whole, else cut, a little short, or longer.
fn length(rng: &mut Rng, full: usize) -> usize {
    match rng.below(8) {
        0..=3 => full,
        4 => rng.below(full as u64 + 1) as usize,
        5 => full.saturating_sub(rng.below(8) as usize + 1),
        6 => full + rng.below(64) as usize,
        _ => rng.below(full as u64 * 2 + 1) as usize,
    }
}

/// `full` random bytes with edges in `fields`, damaged, at a length around `full`.
fn record(rng: &mut Rng, full: usize, fields: &[(usize, usize)]) -> Vec<u8> {
    let mut bytes = rng.bytes(full);
    sprinkle(rng, &mut bytes, fields);
    let mut bytes = damage(rng, bytes);
    bytes.resize(length(rng, bytes.len()), 0);
    bytes
}

/// A context image of about `end` bytes, zero but for `[start, end)`: random, with edges in
/// `fields` (context offsets).
fn context(rng: &mut Rng, start: usize, end: usize, fields: &[(usize, usize)]) -> Vec<u8> {
    let len = length(rng, end);
    let mut bytes = vec![0; len];
    if start < len {
        rng.fill(&mut bytes[start..end.min(len)]);
    }
    sprinkle(rng, &mut bytes, fields);
    if rng.one_in(4) {
        let from = start.min(len);
        flip(rng, &mut bytes[from..]);
    }
    bytes
}

/// A dirty word: random, or a few of the bits the decoders test.
fn dirty(rng: &mut Rng) -> u64 {
    const BITS: [u64; 9] = [20, 22, 24, 25, 26, 27, 28, 29, 30];
    if rng.one_in(4) {
        return rng.next();
    }
    let mut word = 0;
    for bit in BITS {
        if rng.one_in(2) {
            word |= 1 << bit;
        }
    }
    word
}

fn spans(fields: &[FieldSpec]) -> Vec<(usize, usize)> {
    fields.iter().map(|f| (f.offset, f.size)).collect()
}

fn shifted(fields: &[(usize, usize)], by: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    fields
        .iter()
        .map(move |&(offset, size)| (offset + by, size))
}

/// A layout seed: 0 (build 1.0.2.1's) three times in four.
fn layout_seed(rng: &mut Rng) -> u64 {
    if rng.one_in(4) { rng.next() | 1 } else { 0 }
}

/// `spec` at another offset below `limit`: a layout for another build.
fn moved(rng: &mut Rng, spec: FieldSpec, limit: usize) -> FieldSpec {
    FieldSpec {
        offset: rng.below(limit as u64) as usize,
        ..spec
    }
}

fn rt_window_layout(seed: u64) -> rt::WindowLayout {
    let build = rt::WindowLayout::BUILD_1_0_2_1;
    if seed == 0 {
        return build;
    }
    let rng = &mut Rng::new(seed);
    let limit = 2 * rt::WINDOW_LEN;
    rt::WindowLayout {
        colour_views: moved(rng, build.colour_views, limit),
        depth_view: moved(rng, build.depth_view, limit),
        depth_flag: moved(rng, build.depth_flag, limit),
        colour_count: moved(rng, build.colour_count, limit),
    }
}

fn rt_context_layout(seed: u64) -> rt::ContextLayout {
    let build = rt::ContextLayout::BUILD_1_0_2_1;
    if seed == 0 {
        return build;
    }
    let rng = &mut Rng::new(seed);
    let limit = RT_CONTEXT_END + 0x100;
    rt::ContextLayout {
        window_base: rng.below(limit as u64) as usize,
        window: rt_window_layout(rng.next() | 1),
        ds_id: moved(rng, build.ds_id, limit),
        tracking_enabled: moved(rng, build.tracking_enabled, limit),
        transitioned_flag: moved(rng, build.transitioned_flag, limit),
    }
}

fn rt_view_record_layout(seed: u64) -> rt::ViewRecordLayout {
    let build = rt::ViewRecordLayout::BUILD_1_0_2_1;
    if seed == 0 {
        return build;
    }
    let rng = &mut Rng::new(seed);
    let limit = 2 * VIEW_RECORD_LEN;
    rt::ViewRecordLayout {
        resource: moved(rng, build.resource, limit),
        depth_view_flags: moved(rng, build.depth_view_flags, limit),
        format_byte: moved(rng, build.format_byte, limit),
        subresource_range_lo: moved(rng, build.subresource_range_lo, limit),
        subresource_range_hi: moved(rng, build.subresource_range_hi, limit),
        descriptor_handle: moved(rng, build.descriptor_handle, limit),
    }
}

fn vs_window_layout(seed: u64) -> vs::WindowLayout {
    let build = vs::WindowLayout::BUILD_1_0_2_1;
    if seed == 0 {
        return build;
    }
    let rng = &mut Rng::new(seed);
    let limit = 2 * vs::LIVE_WINDOW_LEN;
    vs::WindowLayout {
        viewport_x: moved(rng, build.viewport_x, limit),
        viewport_y: moved(rng, build.viewport_y, limit),
        viewport_width: moved(rng, build.viewport_width, limit),
        viewport_height: moved(rng, build.viewport_height, limit),
        viewport_min_depth: moved(rng, build.viewport_min_depth, limit),
        viewport_max_depth: moved(rng, build.viewport_max_depth, limit),
        scissor_x: moved(rng, build.scissor_x, limit),
        scissor_y: moved(rng, build.scissor_y, limit),
        scissor_width: moved(rng, build.scissor_width, limit),
        scissor_height: moved(rng, build.scissor_height, limit),
    }
}

fn vs_context_layout(seed: u64) -> vs::ContextLayout {
    if seed == 0 {
        return vs::ContextLayout::BUILD_1_0_2_1;
    }
    let rng = &mut Rng::new(seed);
    vs::ContextLayout {
        live_base: rng.below(VS_CONTEXT_END as u64 + 0x100) as usize,
        window: vs_window_layout(rng.next() | 1),
    }
}

/// The end of the last field `render_targets` reads in a context.
const RT_CONTEXT_END: usize = rt::WINDOW_BASE + rt::WINDOW_LEN;

/// The end of the last field `viewport_scissor` reads in a context.
const VS_CONTEXT_END: usize = vs::LIVE_WINDOW_BASE + vs::LIVE_WINDOW_LEN;

/// The bytes of a view record the layout reads.
const VIEW_RECORD_LEN: usize = 0x28;

fn reads(rng: &mut Rng) -> Input {
    let len = rng.below(33) as usize;
    let bytes = rng.bytes(len);
    let word = match rng.below(4) {
        0 => edge(rng),
        1 => usize::MAX as u64 - rng.below(16),
        _ => rng.below(bytes.len() as u64 + 8),
    };
    Input {
        bytes,
        word,
        ..Input::default()
    }
}

fn dirty_word(rng: &mut Rng) -> Input {
    Input {
        word: dirty(rng),
        ..Input::default()
    }
}

fn draw_values(rng: &mut Rng) -> Input {
    Input {
        word: if rng.one_in(2) {
            rng.pick(&[1, 2, 3, 4, 5, 6, 0x11, 0x13])
        } else {
            edge(rng)
        },
        values: [edge(rng) as u32, edge(rng) as u32],
        ..Input::default()
    }
}

fn rt_window(rng: &mut Rng) -> Input {
    let fields = spans(&rt::WindowLayout::BUILD_1_0_2_1.fields());
    Input {
        bytes: record(rng, rt::WINDOW_LEN, &fields),
        layout: layout_seed(rng),
        ..Input::default()
    }
}

fn rt_context(rng: &mut Rng) -> Input {
    let layout = rt::ContextLayout::BUILD_1_0_2_1;
    let window = spans(&layout.window.fields());
    let mut fields = spans(&layout.fields());
    fields.extend(shifted(&window, layout.window_base));
    let start = fields.iter().map(|f| f.0).min().unwrap_or(0);
    Input {
        bytes: context(rng, start, RT_CONTEXT_END, &fields),
        word: dirty(rng),
        layout: layout_seed(rng),
        ..Input::default()
    }
}

fn rt_view_record(rng: &mut Rng) -> Input {
    let fields = spans(&rt::ViewRecordLayout::BUILD_1_0_2_1.fields());
    Input {
        bytes: record(rng, VIEW_RECORD_LEN, &fields),
        layout: layout_seed(rng),
        ..Input::default()
    }
}

fn vs_window(rng: &mut Rng) -> Input {
    let fields = spans(&vs::WindowLayout::BUILD_1_0_2_1.fields());
    Input {
        bytes: record(rng, vs::LIVE_WINDOW_LEN, &fields),
        word: dirty(rng),
        layout: layout_seed(rng),
        ..Input::default()
    }
}

fn vs_context(rng: &mut Rng) -> Input {
    let layout = vs::ContextLayout::BUILD_1_0_2_1;
    let fields: Vec<_> = shifted(&spans(&layout.window.fields()), layout.live_base).collect();
    Input {
        bytes: context(rng, layout.live_base, VS_CONTEXT_END, &fields),
        word: dirty(rng),
        layout: layout_seed(rng),
        ..Input::default()
    }
}

/// A window of `[start, end)` with edges in `fields` (context offsets), most often starting
/// where the layout says.
fn window(rng: &mut Rng, (start, end): (usize, usize), fields: &[(usize, usize)]) -> Input {
    let fields: Vec<_> = fields
        .iter()
        .map(|&(at, size)| (at - start, size))
        .collect();
    let bytes = record(rng, end - start, &fields);
    Input {
        bytes,
        start: if rng.one_in(8) {
            edge(rng) as usize
        } else {
            start
        },
        word: dirty(rng),
        ..Input::default()
    }
}

/// A few buffers of the game: objects or table entries with edges in `fields`, or random.
fn game(rng: &mut Rng, len: usize, fields: &[(usize, usize)]) -> Game {
    let pool = (0..rng.below(5))
        .map(|_| {
            if rng.one_in(4) {
                let len = rng.below(2 * len as u64) as usize;
                rng.bytes(len)
            } else {
                record(rng, len, fields)
            }
        })
        .collect();
    Game {
        seed: rng.next(),
        pool,
    }
}

fn input_assembly(rng: &mut Rng) -> Input {
    let l = ia::BUILD_1_0_2_1;
    let fields = [
        (l.topology, 1),
        (l.topology_shadow, 1),
        (l.vertex_slots, 8 * ia::VERTEX_SLOTS),
        (l.vertex_count, 4),
        (l.vertex_words, 8 * ia::VERTEX_SLOTS),
        (l.index, 8),
    ];
    let mut input = window(rng, l.window, &fields);
    let at = |offset: usize| offset - l.window.0;
    if rng.one_in(2) {
        let topology = rng.pick(&[1, 2, 3, 4, 5, 6, 0x11, 0x13]);
        put(&mut input.bytes, at(l.topology), 1, topology);
    }
    // Half the time, buffers the decoder can take: a few slots, offsets inside their objects.
    if rng.one_in(2) {
        put(&mut input.bytes, at(l.vertex_count), 4, rng.below(9));
        for slot in 0..ia::VERTEX_SLOTS {
            if rng.one_in(2) {
                put(&mut input.bytes, at(l.vertex_words + 8 * slot + 4), 4, 0);
            }
        }
    }
    let objects = [
        (l.object_count, 4),
        (l.object_stride, 2),
        (l.object_flags, 2),
        (l.object_address, 8),
    ];
    input.game = game(rng, l.object_len, &objects);
    for object in &mut input.game.pool {
        if rng.one_in(4) {
            continue;
        }
        let flags = object.get(l.object_flags).copied().unwrap_or(0);
        put(object, l.object_flags, 1, u64::from(flags & !(1 << 2)));
        put(object, l.object_count, 4, rng.below(1 << 16));
        put(
            object,
            l.object_stride,
            2,
            rng.pick(&[2, 4, 12, 16, 32, 64]),
        );
    }
    input
}

fn output_state(rng: &mut Rng) -> Input {
    let l = os::BUILD_1_0_2_1;
    let fields = [
        (l.blend_factor, 4),
        (l.blend_factor + 4, 4),
        (l.blend_factor + 8, 4),
        (l.blend_factor + 12, 4),
        (l.depth_stencil, 2),
        (l.stencil_ref, 4),
        (l.depth_bounds, 4),
        (l.depth_bounds + 4, 4),
        (l.depth_bounds_shadow, 4),
        (l.depth_bounds_shadow + 4, 4),
    ];
    let mut input = window(rng, l.window, &fields);
    let entry = [(0, 8), (l.depth_bounds_enable, 4)];
    input.game = game(rng, l.depth_bounds_enable + 4, &entry);
    input.image = if rng.one_in(2) {
        0x1_4000_0000
    } else {
        edge(rng)
    };
    input
}

fn samplers(rng: &mut Rng) -> Input {
    if rng.one_in(8) {
        let len = rng.below(256) as usize;
        return Input {
            bytes: rng.bytes(len),
            ..Input::default()
        };
    }
    let table = SamplerTable::build((0..rng.below(6)).map(|_| {
        let address = [edge(rng) as u32, edge(rng) as u32, edge(rng) as u32];
        let (filter, anisotropy, comparison, border) = (rng.below(4), rng.below(17), 0, 0);
        SamplerState::new(
            filter as u32,
            address,
            f32::from_bits(edge(rng) as u32),
            anisotropy as u32,
            comparison,
            border,
            0.0,
            f32::from_bits(edge(rng) as u32),
        )
    }));
    let mut bytes = table.to_bytes();
    sprinkle(rng, &mut bytes, &[(4, 4), (8, 4)]);
    let mut bytes = damage(rng, bytes);
    if rng.one_in(2) && bytes.len() >= 8 {
        let body = bytes.len() - 8;
        let sum = fnv1a(&bytes[..body]);
        bytes[body..].copy_from_slice(&sum.to_le_bytes());
    }
    Input {
        bytes,
        ..Input::default()
    }
}

/// The 64-bit FNV-1a hash the static-sampler file and the frame file are checked with, so that a
/// damaged file can still get past its checksum.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// A texture's description: `raw` holds its dimension, width, height, depth or array size, mips,
/// samples, format and swizzle, in that order.
fn texture(raw: &[u64; 8]) -> TextureDesc {
    const DIMENSIONS: [Dimension; 3] = [Dimension::Tex1d, Dimension::Tex2d, Dimension::Tex3d];
    TextureDesc {
        dimension: DIMENSIONS[(raw[0] % 3) as usize],
        width: raw[1] as u32,
        height: raw[2] as u32,
        depth_or_array: raw[3] as u32,
        mips: raw[4] as u32,
        samples: raw[5] as u32,
        format: Format::ALL[(raw[6] % Format::ALL.len() as u64) as usize],
        swizzle: Swizzle(raw[7] as u32),
    }
}

/// Mostly what the distiller covers (one 2D slice, one sample, the 64 KB standard swizzle), at
/// any size, and now and then something it does not.
fn texture_desc(rng: &mut Rng) -> Input {
    let usual = |rng: &mut Rng, value: u64| if rng.one_in(4) { edge(rng) } else { value };
    const SIDES: [u64; 9] = [1, 4, 8, 64, 100, 256, 1024, 4096, 16384];
    let side = |rng: &mut Rng| {
        if rng.one_in(4) {
            edge(rng)
        } else {
            rng.pick(&SIDES)
        }
    };
    let raw = [
        usual(rng, 1),
        side(rng),
        side(rng),
        usual(rng, 1),
        if rng.one_in(4) {
            edge(rng)
        } else {
            rng.below(16)
        },
        usual(rng, 1),
        rng.below(Format::ALL.len() as u64),
        usual(rng, u64::from(Swizzle::SW_64KB_S.0)),
    ];
    Input {
        raw,
        ..Input::default()
    }
}

/// The plan a page reader distils with: a buffer's, or the texture's in `raw`.
fn plan(input: &Input) -> Result<DistilPlan, DistilError> {
    if input.buffer != 0 {
        DistilPlan::buffer(input.buffer)
    } else {
        DistilPlan::texture(&texture(&input.raw))
    }
}

/// The largest buffer a page reader is given to write into.
const OUT_LIMIT: usize = 4 << 20;

/// A page to distil: a small texture's plan or a buffer's, a page index (or mip) around the
/// plan's count, a page of about 64 KB, and buffers to write into of about the size asked.
fn page(rng: &mut Rng) -> Input {
    const SIDES: [u64; 7] = [1, 8, 64, 100, 128, 256, 300];
    let mut input = texture_desc(rng);
    input.raw[1] = rng.pick(&SIDES);
    input.raw[2] = rng.pick(&SIDES);
    if rng.one_in(4) {
        input.buffer = rng.below(4 * PAGE_BYTES as u64) + 1;
    }
    let (pages, need) = plan(&input).map_or((1, 0), |p| (p.page_count(), p.pc_bytes()));
    input.word = if rng.one_in(4) {
        edge(rng)
    } else {
        rng.below(pages as u64 + 1)
    };
    let len = if rng.one_in(4) {
        length(rng, PAGE_BYTES)
    } else {
        PAGE_BYTES
    };
    input.bytes = vec![rng.next() as u8; len];
    flip(rng, &mut input.bytes);
    let out = if rng.one_in(4) {
        length(rng, need)
    } else {
        need
    };
    let second = match rng.below(4) {
        0 => edge(rng) as usize,
        1 => length(rng, PAGE_BYTES),
        _ => rng.pick(&[PAGE_BYTES, 256, 512, 1024, 4096]),
    };
    input.values = [out.min(OUT_LIMIT) as u32, second.min(OUT_LIMIT) as u32];
    input
}

/// A mip-tail page: a texture's plan, mostly a mip inside its tail with the row pitch and the
/// buffer its PC layout asks, and now and then a mip, a pitch or a buffer around them.
fn tail_mip(rng: &mut Rng) -> Input {
    let mut input = page(rng);
    input.buffer = 0;
    let Ok(plan) = plan(&input) else {
        return input;
    };
    let mips = plan.mips();
    let first = plan.first_tail_mip().unwrap_or(0) as usize;
    let Some(mip) = mips
        .get(first..)
        .filter(|tail| !tail.is_empty())
        .map(|tail| rng.pick(tail))
    else {
        return input;
    };
    if !rng.one_in(4) {
        input.word = u64::from(mip.mip);
    }
    // The pitch is only a number to the reader, so an edge value goes in whole; the buffer is
    // allocated, so its length stays under the cap.
    let pitch = match rng.below(8) {
        0 => edge(rng) as u32,
        1 | 2 => length(rng, mip.pc_row_pitch).min(OUT_LIMIT) as u32,
        _ => mip.pc_row_pitch as u32,
    };
    let out = if rng.one_in(4) {
        length(rng, mip.pc_bytes)
    } else {
        mip.pc_bytes
    };
    input.values = [out.min(OUT_LIMIT) as u32, pitch];
    input
}

/// A frame file from the format's own encoder, damaged, with its length and checksum fixed half
/// the time so that the damage reaches the sections; or random bytes.
fn frame_file(rng: &mut Rng) -> Input {
    if rng.one_in(8) {
        let len = rng.below(256) as usize;
        return Input {
            bytes: rng.bytes(len),
            ..Input::default()
        };
    }
    let mut frame = FrameFile::new(Manifest {
        frame_count: edge(rng),
        game_build: BuildHash([rng.next() as u8; 32]),
        translator_version: TranslatorVersion(edge(rng) as u32),
        console: rng.pick(&[ConsoleProfile::SeriesS, ConsoleProfile::SeriesX]),
        switches: (0..rng.below(3))
            .map(|i| (format!("SWITCH_{i}"), "1".to_owned()))
            .collect(),
        adapter: "a made-up adapter".to_owned(),
        driver: "0.0".to_owned(),
    });
    let threads: Vec<_> = (0..rng.below(3))
        .map(|i| frame.add_thread(format!("thread {i}")))
        .collect();
    for _ in 0..rng.below(8) {
        let thread = rng.below(threads.len() as u64 + 1) as usize;
        let len = rng.below(32) as usize;
        let payload = rng.bytes(len);
        if let Some(&thread) = threads.get(thread) {
            let kind = EventKind(edge(rng) as u16);
            let _ = frame.push_event(thread, kind, payload);
        }
    }
    for context in 0..rng.below(3) {
        let len = rng.below(64) as usize;
        let bytes = rng.bytes(len);
        let _ = frame.set_context_bytes(ContextId(context), bytes);
    }
    let events = frame.events().len() as u64;
    if events > 0 && rng.one_in(2) {
        let at = rng.below(1 << 40) * 4;
        let len = rng.below(16) as usize + 1;
        let delta = MemoryDelta {
            after: Sequence(rng.below(events)),
            ranges: vec![MemoryRange {
                at: GameAddress(at),
                bytes: rng.bytes(len),
            }],
            card_words: GameRange::new(GameAddress(at + 64), 4 * (rng.below(4) + 1))
                .into_iter()
                .collect(),
        };
        let _ = frame.push_delta(delta);
    }
    let mut bytes = damage(rng, frame.encode());
    if rng.one_in(2) && bytes.len() >= 28 {
        let total = bytes.len() as u64;
        bytes[12..20].copy_from_slice(&total.to_le_bytes());
        let body = bytes.len() - 8;
        let sum = fnv1a(&bytes[..body]);
        bytes[body..].copy_from_slice(&sum.to_le_bytes());
    }
    Input {
        bytes,
        ..Input::default()
    }
}

fn command_stream(rng: &mut Rng) -> Input {
    let bytes = if rng.one_in(8) {
        let len = rng.below(128) as usize;
        rng.bytes(len)
    } else {
        let mut commands = CommandList::new();
        for _ in 0..rng.below(8) {
            push_command(rng, &mut commands);
        }
        damage(rng, commands.encode())
    };
    Input {
        bytes,
        ..Input::default()
    }
}

/// One command of any kind, with edge values, pushed onto `list`, which keeps the lists that
/// the command borrows.
fn push_command(rng: &mut Rng, list: &mut CommandList) {
    let u32_ = |rng: &mut Rng| edge(rng) as u32;
    let f32_ = |rng: &mut Rng| f32::from_bits(edge(rng) as u32);
    let address = |rng: &mut Rng| GameAddress(edge(rng));
    let resource = |rng: &mut Rng| ResourceId(edge(rng));
    let values =
        |rng: &mut Rng| -> Vec<u32> { (0..rng.below(5)).map(|_| edge(rng) as u32).collect() };
    let view = |rng: &mut Rng| cmd::TargetView {
        resource: ResourceId(edge(rng)),
        subresource_lo: edge(rng) as u32,
        subresource_hi: edge(rng) as u16,
        format: edge(rng) as u8,
        depth_flags: edge(rng) as u8,
    };
    let scope = |rng: &mut Rng| cmd::BarrierScope {
        sync: edge(rng) as u32,
        access: edge(rng) as u32,
    };
    let barrier = |rng: &mut Rng| match rng.below(3) {
        0 => cmd::Barrier::Global(cmd::GlobalBarrier {
            before: scope(rng),
            after: scope(rng),
        }),
        1 => cmd::Barrier::Texture(cmd::TextureBarrier {
            resource: ResourceId(edge(rng)),
            subresources: cmd::SubresourceRange {
                first_mip: edge(rng) as u32,
                mip_count: edge(rng) as u32,
                first_slice: edge(rng) as u32,
                slice_count: edge(rng) as u32,
                first_plane: edge(rng) as u32,
                plane_count: edge(rng) as u32,
            },
            before: scope(rng),
            after: scope(rng),
            layout_before: edge(rng) as u32,
            layout_after: edge(rng) as u32,
            discard: rng.one_in(2),
        }),
        _ => cmd::Barrier::Buffer(cmd::BufferBarrier {
            resource: ResourceId(edge(rng)),
            before: scope(rng),
            after: scope(rng),
            offset: edge(rng),
            size: edge(rng),
        }),
    };
    let colours: Vec<cmd::TargetView>;
    let buffers: Vec<cmd::VertexBufferView>;
    let constants: Vec<u32>;
    let barriers: Vec<cmd::Barrier>;
    let texture = |rng: &mut Rng| cmd::TextureCopy {
        resource: ResourceId(edge(rng)),
        subresource: edge(rng) as u32,
        origin: [edge(rng) as u32, edge(rng) as u32, edge(rng) as u32],
        extent: [edge(rng) as u32, edge(rng) as u32, edge(rng) as u32],
    };
    let query = |rng: &mut Rng| {
        rng.pick(&[
            cmd::QueryKind::Occlusion,
            cmd::QueryKind::Timestamp,
            cmd::QueryKind::PipelineStatistics,
        ])
    };
    let dispatch = |rng: &mut Rng| cmd::DispatchArguments {
        x: edge(rng) as u32,
        y: edge(rng) as u32,
        z: edge(rng) as u32,
    };
    let command = match rng.below(39) {
        0 => Command::SetPipeline(cmd::PipelineId(edge(rng))),
        1 => Command::SetRootSignature(cmd::RootSignatureId(edge(rng))),
        2 => {
            colours = (0..rng.below(9)).map(|_| view(rng)).collect();
            Command::SetRenderTargets {
                colours: &colours,
                depth: rng.one_in(2).then(|| view(rng)),
            }
        }
        3 => Command::SetViewport(cmd::Viewport {
            x: f32_(rng),
            y: f32_(rng),
            width: f32_(rng),
            height: f32_(rng),
            min_depth: f32_(rng),
            max_depth: f32_(rng),
        }),
        4 => Command::SetScissor(cmd::Scissor {
            left: u32_(rng) as i32,
            top: u32_(rng) as i32,
            right: u32_(rng) as i32,
            bottom: u32_(rng) as i32,
        }),
        5 => Command::SetTopology(match rng.below(6) {
            0 => cmd::Topology::PointList,
            1 => cmd::Topology::LineList,
            2 => cmd::Topology::LineStrip,
            3 => cmd::Topology::TriangleList,
            4 => cmd::Topology::TriangleStrip,
            _ => cmd::Topology::PatchList(
                cmd::PatchSize::new(rng.below(32) as u8 + 1).expect("1 to 32"),
            ),
        }),
        6 => {
            buffers = (0..rng.below(5))
                .map(|_| cmd::VertexBufferView {
                    address: address(rng),
                    size: edge(rng),
                    stride: u32_(rng),
                })
                .collect();
            Command::SetVertexBuffers(&buffers)
        }
        7 => Command::SetIndexBuffer(rng.one_in(2).then(|| cmd::IndexBufferView {
            address: address(rng),
            size: edge(rng),
            format: rng.pick(&[cmd::IndexFormat::U16, cmd::IndexFormat::U32]),
        })),
        8 => Command::SetBlendFactor([f32_(rng), f32_(rng), f32_(rng), f32_(rng)]),
        9 => Command::SetStencilReference(u32_(rng)),
        10 => Command::SetDepthBounds {
            min: f32_(rng),
            max: f32_(rng),
        },
        11 => Command::SetDescriptorTable {
            slot: u32_(rng),
            table: cmd::DescriptorTableId(edge(rng)),
        },
        12 => {
            constants = values(rng);
            Command::SetRootConstants {
                slot: u32_(rng),
                values: &constants,
            }
        }
        13 => Command::SetRootConstantBuffer {
            slot: u32_(rng),
            address: address(rng),
        },
        14 => Command::SetRootShaderResource {
            slot: u32_(rng),
            address: address(rng),
        },
        15 => Command::SetRootUnorderedAccess {
            slot: u32_(rng),
            address: address(rng),
        },
        16 => Command::SetComputePipeline(cmd::PipelineId(edge(rng))),
        17 => Command::SetComputeRootSignature(cmd::RootSignatureId(edge(rng))),
        18 => Command::SetComputeDescriptorTable {
            slot: u32_(rng),
            table: cmd::DescriptorTableId(edge(rng)),
        },
        19 => {
            constants = values(rng);
            Command::SetComputeRootConstants {
                slot: u32_(rng),
                values: &constants,
            }
        }
        20 => Command::SetComputeRootConstantBuffer {
            slot: u32_(rng),
            address: address(rng),
        },
        21 => Command::SetComputeRootShaderResource {
            slot: u32_(rng),
            address: address(rng),
        },
        22 => Command::SetComputeRootUnorderedAccess {
            slot: u32_(rng),
            address: address(rng),
        },
        23 => Command::Draw(cmd::DrawArguments {
            vertex_count: u32_(rng),
            instance_count: u32_(rng),
            first_vertex: u32_(rng),
            first_instance: u32_(rng),
        }),
        24 => Command::DrawIndexed(cmd::DrawIndexedArguments {
            index_count: u32_(rng),
            instance_count: u32_(rng),
            first_index: u32_(rng),
            base_vertex: u32_(rng) as i32,
            first_instance: u32_(rng),
        }),
        25 => Command::Dispatch(dispatch(rng)),
        26 => Command::DispatchMesh(dispatch(rng)),
        27 => Command::ExecuteIndirect {
            signature: rng.pick(&[
                cmd::IndirectSignature::Draw,
                cmd::IndirectSignature::DrawIndexed,
                cmd::IndirectSignature::Dispatch,
                cmd::IndirectSignature::DispatchMesh,
                cmd::IndirectSignature::SinglePassDispatch,
            ]),
            arguments: address(rng),
        },
        28 => Command::CopyBuffer(cmd::BufferCopy {
            source: address(rng),
            source_offset: edge(rng),
            destination: address(rng),
            destination_offset: edge(rng),
            size: edge(rng),
        }),
        29 => Command::CopyResource(cmd::ResourceCopy {
            source: resource(rng),
            destination: resource(rng),
        }),
        30 => Command::CopyRegion {
            source: texture(rng),
            destination: texture(rng),
        },
        31 => Command::ClearRenderTarget {
            target: view(rng),
            colour: [f32_(rng), f32_(rng), f32_(rng), f32_(rng)],
        },
        32 => Command::ClearDepthStencil {
            target: view(rng),
            clear: match rng.below(3) {
                0 => cmd::DepthStencilClear::Depth(f32_(rng)),
                1 => cmd::DepthStencilClear::Stencil(edge(rng) as u8),
                _ => cmd::DepthStencilClear::Both {
                    depth: f32_(rng),
                    stencil: edge(rng) as u8,
                },
            },
        },
        33 => {
            barriers = (0..rng.below(5)).map(|_| barrier(rng)).collect();
            Command::Barriers(&barriers)
        }
        34 => Command::BeginQuery {
            heap: resource(rng),
            index: u32_(rng),
            kind: query(rng),
        },
        35 => Command::EndQuery {
            heap: resource(rng),
            index: u32_(rng),
            kind: query(rng),
        },
        36 => Command::ResolveQuery {
            heap: resource(rng),
            start: u32_(rng),
            count: u32_(rng),
            kind: query(rng),
            destination: resource(rng),
            destination_offset: edge(rng),
        },
        37 => Command::Split,
        _ => Command::Stop(rng.pick(&RecordingPath::ALL)),
    };
    list.push(command);
}

/// A case that panicked.
struct Failure {
    reader: String,
    seed: u64,
    input: String,
    message: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}, seed {:#018x} ({}): {}",
            self.reader, self.seed, self.input, self.message
        )
    }
}

thread_local! {
    /// Whether this thread is inside a case, whose panic the hook keeps quiet.
    static IN_CASE: Cell<bool> = const { Cell::new(false) };
    /// The message of the last panic inside a case on this thread.
    static LAST_PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Keeps a case's panic message for its [`Failure`] instead of printing it. A panic outside a
/// case still goes to the hook that was there.
fn quiet_panics_in_cases() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if IN_CASE.get() {
                LAST_PANIC.set(Some(info.to_string()));
            } else {
                previous(info);
            }
        }));
    });
}

/// Runs one case: `entry`'s reader on the input made from `seed`. `Ok` says whether it decoded
/// something.
fn run_case(entry: &Entry, seed: u64) -> Result<bool, Failure> {
    quiet_panics_in_cases();
    let input = (entry.make)(&mut Rng::new(seed));
    IN_CASE.set(true);
    let result = panic::catch_unwind(AssertUnwindSafe(|| (entry.read)(&input)));
    IN_CASE.set(false);
    result.map_err(|_| Failure {
        reader: entry.name(),
        seed,
        input: input.describe(),
        message: LAST_PANIC.take().unwrap_or_default(),
    })
}

/// What a run gives, per entry: its first failure, how many of its cases panicked, and how many
/// decoded something.
struct Run {
    first: Vec<Option<Failure>>,
    panicked: Vec<u64>,
    decoded: Vec<u64>,
}

impl Run {
    fn failed(&self) -> u64 {
        self.panicked.iter().sum()
    }
}

/// A run that was not done in time, and the case it was on.
struct Hang {
    reader: String,
    seed: u64,
    limit: Duration,
}

impl fmt::Display for Hang {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the run was not done after {:?}; it was on {}, seed {:#018x}. Rerun that case \
             alone with ONE_CASE.",
            self.limit, self.reader, self.seed
        )
    }
}

/// The entry that case `case` runs.
fn entry_of(entries: &[Entry], case: u64) -> &Entry {
    &entries[(case % entries.len() as u64) as usize]
}

/// Runs `cases` cases, the entries taking turns, on a thread of their own, and waits up to
/// `limit` for them. A reader that never returns leaves its thread blocked; the run names its
/// case instead of waiting.
fn try_run(entries: &'static [Entry], cases: u64, limit: Duration) -> Result<Run, Hang> {
    let current = Arc::new(AtomicU64::new(0));
    let on = Arc::clone(&current);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let mut run = Run {
            first: entries.iter().map(|_| None).collect(),
            panicked: vec![0; entries.len()],
            decoded: vec![0; entries.len()],
        };
        for case in 0..cases {
            on.store(case, Ordering::Relaxed);
            let index = (case % entries.len() as u64) as usize;
            match run_case(&entries[index], case_seed(case)) {
                Ok(decoded) => run.decoded[index] += u64::from(decoded),
                Err(failure) => {
                    run.panicked[index] += 1;
                    run.first[index].get_or_insert(failure);
                }
            }
        }
        // The waiter is gone when it gave up on a hang; there is nobody to tell then.
        let _ = done.send(run);
    });
    finished.recv_timeout(limit).map_err(|error| {
        let case = current.load(Ordering::Relaxed);
        let entry = entry_of(entries, case);
        if error == RecvTimeoutError::Disconnected {
            panic!(
                "the cases' thread stopped outside a reader, on {}, seed {:#018x}",
                entry.name(),
                case_seed(case)
            );
        }
        Hang {
            reader: entry.name(),
            seed: case_seed(case),
            limit,
        }
    })
}

/// Runs `cases` cases within [`TIME_LIMIT`], or fails naming the case it was on.
fn run(entries: &'static [Entry], cases: u64) -> Run {
    try_run(entries, cases, TIME_LIMIT).unwrap_or_else(|hang| panic!("{hang}"))
}

/// The share of a reader's cases that must decode something, so that the inputs are not all
/// refused at the first check.
const DECODED_AT_LEAST: f64 = 0.01;

#[test]
fn broken_bytes_never_panic() {
    let started = Instant::now();
    let run = run(READERS, CASES);
    let elapsed = started.elapsed();
    let failed = run.failed();
    println!(
        "{CASES} cases over {} readers, seed {SEED:#018x}: {failed} panicked, {elapsed:.1?}",
        READERS.len()
    );
    println!("  decoded  panicked  reader");
    let per_reader = CASES as f64 / READERS.len() as f64;
    let mut shallow = Vec::new();
    for (i, entry) in READERS.iter().enumerate() {
        let share = run.decoded[i] as f64 / per_reader;
        let panicked = run.panicked[i];
        println!(
            "  {:>5.1} %  {panicked:>8}  {}",
            100.0 * share,
            entry.name()
        );
        if share < DECODED_AT_LEAST {
            shallow.push(entry.name());
        }
    }
    let lines: Vec<String> = run
        .first
        .iter()
        .flatten()
        .map(ToString::to_string)
        .collect();
    assert!(
        lines.is_empty(),
        "{failed} of {CASES} cases panicked. The first of each reader:\n{}\nRerun one with \
         ONE_CASE.",
        lines.join("\n")
    );
    assert!(
        shallow.is_empty(),
        "under {} % of these readers' cases decode anything: their inputs need more good bytes\n{}",
        100.0 * DECODED_AT_LEAST,
        shallow.join("\n")
    );
}

/// The planted reader panics when its bytes start with 0xff.
const PLANTED: &[Entry] = &[Entry {
    file: "planted",
    function: "panics_on_0xff",
    make: |rng| Input {
        bytes: rng.bytes(4),
        ..Input::default()
    },
    read: |input| {
        if input.bytes.first() == Some(&0xff) {
            panic!("a planted panic");
        }
        true
    },
}];

#[test]
fn a_planted_panic_is_caught_and_its_seed_named() {
    let planted = run(PLANTED, 10_000);
    let first = planted.first[0]
        .as_ref()
        .expect("the planted panic was never reached");
    println!(
        "{} of 10000 cases panicked; the first: {first}",
        planted.failed()
    );
    assert!(
        first.message.contains("a planted panic"),
        "{}",
        first.message
    );
    assert_eq!(first.reader, "planted: panics_on_0xff");
    assert!(
        run_case(&PLANTED[0], first.seed).is_err(),
        "its seed panics again"
    );
    assert_eq!(
        run(READERS, READERS.len() as u64).failed(),
        0,
        "a panic caught does not leave the next case failing"
    );
}

/// The planted reader that never returns when its byte is 0xff.
const PLANTED_HANG: &[Entry] = &[Entry {
    file: "planted",
    function: "blocks_on_0xff",
    make: |rng| Input {
        bytes: rng.bytes(1),
        ..Input::default()
    },
    read: |input| {
        if input.bytes.first() == Some(&0xff) {
            loop {
                thread::park();
            }
        }
        true
    },
}];

#[test]
fn a_planted_hang_is_caught_and_its_seed_named() {
    let limit = Duration::from_secs(2);
    let Err(hang) = try_run(PLANTED_HANG, 100_000, limit) else {
        panic!("the planted hang was never reached");
    };
    println!("{hang}");
    assert_eq!(hang.reader, "planted: blocks_on_0xff");
    assert_eq!(hang.limit, limit);
    let input = (PLANTED_HANG[0].make)(&mut Rng::new(hang.seed));
    assert_eq!(input.bytes, [0xff], "the seed named is the one that blocks");
}

#[test]
#[ignore = "reruns the case named in ONE_CASE, and lets it panic"]
fn one_case() {
    let (name, seed) = ONE_CASE;
    let entry = READERS
        .iter()
        .find(|entry| entry.name() == name)
        .unwrap_or_else(|| panic!("ONE_CASE names no reader of the list: {name}"));
    let input = (entry.make)(&mut Rng::new(seed));
    println!("{name}, seed {seed:#018x}: {}", input.describe());
    if input.bytes.len() <= 1024 {
        println!("{:02x?}", input.bytes);
    }
    println!("decoded: {}", (entry.read)(&input));
}

/// Types in a public function's parameters that mean it reads bytes from outside, besides a
/// `[u8]` slice, a `Vec<u8>` or a `[u8; N]` array.
const BYTE_TYPES: &[&str] = &["Window", "Fetch", "Reader", "Read", "Path"];

fn takes_bytes(parameters: &str) -> bool {
    let compact: String = parameters.split_whitespace().collect();
    // A `&mut Vec<u8>` is where a writer puts its bytes, not bytes it is given.
    let vectors = compact.matches("Vec<u8>").count();
    let written = compact.matches("&mutVec<u8>").count();
    compact.contains("[u8]")
        || compact.contains("[u8;")
        || vectors > written
        || parameters
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|word| BYTE_TYPES.contains(&word))
}

#[test]
#[ignore = "reviewers run it: it scans every porto-* crate, which a crate's own tests do not"]
fn every_reader_is_in_the_list() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/");
    let mut public = Vec::new();
    for entry in crates.read_dir().expect("read crates/") {
        let entry = entry.expect("read crates/");
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("porto-") {
            scan(
                &entry.path().join("src"),
                &format!("{name}/src"),
                &mut public,
            );
        }
    }
    let listed: Vec<(&str, &str)> = READERS
        .iter()
        .map(|entry| (entry.file, entry.function))
        .chain(
            NOT_READERS
                .iter()
                .map(|&(file, function, _)| (file, function)),
        )
        .collect();
    let missing: Vec<String> = public
        .iter()
        .filter(|f| takes_bytes(&f.parameters))
        .filter(|f| !listed.contains(&(f.file.as_str(), f.name.as_str())))
        .map(|f| format!("{}: {}({})", f.file, f.name, f.parameters))
        .collect();
    let gone: Vec<String> = listed
        .iter()
        .filter(|&&(file, name)| !public.iter().any(|f| f.file == file && f.name == name))
        .map(|(file, name)| format!("{file}: {name}"))
        .collect();
    println!(
        "{} public functions scanned, {} readers listed",
        public.len(),
        READERS.len()
    );
    assert!(
        missing.is_empty(),
        "these public functions take bytes: add each to READERS, or to NOT_READERS with the \
         reason it reads none\n{}",
        missing.join("\n")
    );
    assert!(
        gone.is_empty(),
        "these listed functions are no longer public in their file\n{}",
        gone.join("\n")
    );
}

/// A public function of a crate's source: its file from `crates/`, its name and its
/// parameters.
struct Public {
    file: String,
    name: String,
    parameters: String,
}

/// Adds the public functions of every `.rs` file under `dir`, outside its test module.
fn scan(dir: &Path, label: &str, out: &mut Vec<Public>) {
    let Ok(entries) = dir.read_dir() else {
        return;
    };
    for entry in entries {
        let path = entry.expect("read a source folder").path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let file = format!("{label}/{name}");
        if path.is_dir() {
            scan(&path, &file, out);
        } else if name.ends_with(".rs") {
            let source = std::fs::read_to_string(&path).expect("read a source file");
            let code = source.split("#[cfg(test)]").next().unwrap_or_default();
            out.extend(public_functions(code).map(|(name, parameters)| Public {
                file: file.clone(),
                name,
                parameters,
            }));
        }
    }
}

/// The name and parameters of each `pub fn` and `pub const fn` in `code`.
fn public_functions(code: &str) -> impl Iterator<Item = (String, String)> + '_ {
    code.lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let line = line.trim_start();
            let rest = line
                .strip_prefix("pub fn ")
                .or_else(|| line.strip_prefix("pub const fn "))?;
            Some((i, rest))
        })
        .map(move |(i, rest)| {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let tail: String = code.lines().skip(i).collect::<Vec<_>>().join("\n");
            let open = tail.find('(').unwrap_or(tail.len());
            let mut depth = 0;
            let mut close = tail.len();
            for (at, c) in tail[open..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = open + at;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let parameters = tail[(open + 1).min(close)..close].split_whitespace();
            (name, parameters.collect::<Vec<_>>().join(" "))
        })
}
