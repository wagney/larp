//! The decoder of the vertex and index buffers and the topology (piece P04, part of N2; porto#473).
//!
//! What the game's state flush sends for them, and the indexed draw its draw makes of a triangle
//! fan or a quad list. From porto `docs/re/E02c-input-assembly.md`, level A unless a comment
//! says otherwise. Offsets are those of build 1.0.2.1, kept as data in [`Layout`].
//!
//! A decoder reads a window of the context's bytes, not the whole context: [`Layout`] says which
//! window to copy. What lies outside the context, the buffer objects and the depth-stencil table
//! (`output_state`), comes through [`Fetch`]. [`Fetch`], [`Unfetched`] and [`Window`] are this
//! piece's own; `output_state` uses them too.

use porto_types::GameAddress;

use crate::reader::{Reader, ShortRead};

/// Bytes of the game outside the context, which the caller copied with checked reads.
pub trait Fetch {
    /// The `len` bytes at `at`, or `None` if they were not copied or cannot be read.
    fn fetch(&self, at: GameAddress, len: usize) -> Option<Reader<'_>>;
}

/// Bytes outside the context that [`Fetch`] could not give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unfetched {
    pub at: GameAddress,
    pub len: usize,
}

/// A window of the context's bytes: `reader` holds the bytes from context offset `start`. A
/// field outside it is a [`ShortRead`], at its offset in the window (a field before the window
/// wraps to a huge one).
#[derive(Clone, Copy, Debug)]
pub struct Window<'a> {
    pub start: usize,
    pub reader: Reader<'a>,
}

impl Window<'_> {
    pub(crate) fn u8(&self, offset: usize) -> Result<u8, ShortRead> {
        self.reader.u8(offset.wrapping_sub(self.start))
    }

    pub(crate) fn u16(&self, offset: usize) -> Result<u16, ShortRead> {
        self.reader.u16(offset.wrapping_sub(self.start))
    }

    pub(crate) fn u32(&self, offset: usize) -> Result<u32, ShortRead> {
        self.reader.u32(offset.wrapping_sub(self.start))
    }

    pub(crate) fn u64(&self, offset: usize) -> Result<u64, ShortRead> {
        self.reader.u64(offset.wrapping_sub(self.start))
    }

    pub(crate) fn f32(&self, offset: usize) -> Result<f32, ShortRead> {
        self.reader.f32(offset.wrapping_sub(self.start))
    }
}

/// The `len` bytes at `at`, through `fetch`.
pub(crate) fn fetch(
    fetch: &dyn Fetch,
    at: GameAddress,
    len: usize,
) -> Result<Reader<'_>, Unfetched> {
    fetch.fetch(at, len).ok_or(Unfetched { at, len })
}

/// The index buffer's dirty bit in the flush's low dirty word.
pub const INDEX_DIRTY: u64 = 1 << 24;
/// The vertex buffers' dirty bit.
pub const VERTEX_DIRTY: u64 = 1 << 29;

/// The vertex-buffer slots a context has.
pub const VERTEX_SLOTS: usize = 32;

/// Where the fields are: in the context, and in an engine buffer object (E3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The context's bytes a decode needs, `[start, end)`: every field below that is in the
    /// context lies in it.
    pub window: (usize, usize),
    /// The engine's current topology (`u8`).
    pub topology: usize,
    /// The last topology the flush sent (`u8`).
    pub topology_shadow: usize,
    /// 32 buffer object pointers, null for an empty slot.
    pub vertex_slots: usize,
    /// How many slots, from 0, the flush scans (`u32`).
    pub vertex_count: usize,
    /// Per slot, a `u64`: the stride in the low half, the byte offset into the buffer in the high
    /// half.
    pub vertex_words: usize,
    /// The index buffer object pointer, null for none.
    pub index: usize,
    /// In the buffer object: how many of its bytes a decode reads.
    pub object_len: usize,
    /// In the buffer object: the element count (`u32`).
    pub object_count: usize,
    /// In the buffer object: the element size, the low 12 bits of a `u16`.
    pub object_stride: usize,
    /// In the buffer object: the flag word (`u16`).
    pub object_flags: usize,
    /// In the buffer object: the buffer's device address (`u64`).
    pub object_address: usize,
}

/// Build 1.0.2.1 (E2c; the object's fields from E3, as E2c refines them).
pub const BUILD_1_0_2_1: Layout = Layout {
    window: (0x1237d, 0x12640),
    topology: 0x1237d,
    topology_shadow: 0x123fd,
    vertex_slots: 0x12420,
    vertex_count: 0x12530,
    vertex_words: 0x12538,
    index: 0x12638,
    object_len: 0x40,
    object_count: 0x8,
    object_stride: 0xc,
    object_flags: 0xe,
    object_address: 0x38,
};

/// Bit 2 of the object's flag word: its address field then holds a pointer to a view record,
/// which no reading has verified for an index or vertex buffer (E2c, C).
const UNVERIFIED_FLAG: u16 = 1 << 2;

/// The engine topologies this decoder knows (E2c; the values are the console's).
const POINT_LIST: u8 = 1;
const LINE_LIST: u8 = 2;
const LINE_STRIP: u8 = 3;
const TRIANGLE_LIST: u8 = 4;
const TRIANGLE_STRIP: u8 = 5;
const TRIANGLE_FAN: u8 = 6;
const RECTANGLE_LIST: u8 = 0x11;
const QUAD_LIST: u8 = 0x13;

/// The topology a list is given. A fan and a quad list are sent as a triangle list, and drawn
/// through a static index buffer ([`indexed_draw`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Topology {
    PointList,
    LineList,
    LineStrip,
    TriangleList,
    TriangleStrip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexFormat {
    U16,
    U32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexView {
    pub address: GameAddress,
    pub size: u32,
    pub format: IndexFormat,
}

/// What the flush sends for the index buffer when its bit is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexBuffer {
    /// No buffer is bound: the flush still makes the call, with an empty view.
    Empty,
    View(IndexView),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VertexView {
    pub address: GameAddress,
    pub size: u32,
    pub stride: u32,
}

const NO_VIEW: VertexView = VertexView {
    address: GameAddress(0),
    size: 0,
    stride: 0,
};

/// The views the flush sends from slot 0, the empty slots left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VertexBuffers {
    views: [VertexView; VERTEX_SLOTS],
    len: usize,
}

impl VertexBuffers {
    pub fn views(&self) -> &[VertexView] {
        &self.views[..self.len]
    }
}

/// The calls the flush makes for this group, in its order. `None` is no call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flush {
    pub topology: Option<Topology>,
    pub index: Option<IndexBuffer>,
    /// `None` also when no slot below the count holds a buffer: the flush never unbinds, so the
    /// list keeps the buffers it had.
    pub vertex: Option<VertexBuffers>,
}

/// Why a flush or a draw is left to the fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A field past the window, or past the bytes fetched.
    Short(ShortRead),
    Unfetched(Unfetched),
    /// A bound buffer object has the unverified flag.
    Unverified {
        object: GameAddress,
    },
    /// The console's rectangle list has no PC topology.
    RectangleList,
    /// A topology this decoder does not know.
    Topology(u8),
    /// A vertex-buffer count above the context's 32 slots.
    VertexCount(u32),
    /// Element count × stride does not fit a view's 32-bit size.
    Size {
        object: GameAddress,
    },
    /// A vertex buffer's offset past its end, or an address past 64 bits.
    Offset {
        slot: usize,
    },
    /// A fan or a quad list of more vertices than its static index buffer covers, or a fan of
    /// fewer than two.
    Vertices {
        topology: u8,
        vertices: u32,
    },
}

impl From<ShortRead> for Error {
    fn from(e: ShortRead) -> Self {
        Error::Short(e)
    }
}

impl From<Unfetched> for Error {
    fn from(e: Unfetched) -> Self {
        Error::Unfetched(e)
    }
}

fn topology_of(value: u8) -> Result<Topology, Error> {
    match value {
        POINT_LIST => Ok(Topology::PointList),
        LINE_LIST => Ok(Topology::LineList),
        LINE_STRIP => Ok(Topology::LineStrip),
        TRIANGLE_LIST | TRIANGLE_FAN | QUAD_LIST => Ok(Topology::TriangleList),
        TRIANGLE_STRIP => Ok(Topology::TriangleStrip),
        RECTANGLE_LIST => Err(Error::RectangleList),
        other => Err(Error::Topology(other)),
    }
}

/// An object's element count, stride and device address.
fn object(objects: &dyn Fetch, layout: &Layout, at: GameAddress) -> Result<(u32, u32, u64), Error> {
    let bytes = fetch(objects, at, layout.object_len)?;
    if bytes.u16(layout.object_flags)? & UNVERIFIED_FLAG != 0 {
        return Err(Error::Unverified { object: at });
    }
    let count = bytes.u32(layout.object_count)?;
    let stride = u32::from(bytes.u16(layout.object_stride)? & 0xfff);
    Ok((count, stride, bytes.u64(layout.object_address)?))
}

fn index_buffer(
    context: &Window,
    objects: &dyn Fetch,
    layout: &Layout,
) -> Result<IndexBuffer, Error> {
    let at = context.u64(layout.index)?;
    if at == 0 {
        return Ok(IndexBuffer::Empty);
    }
    let at = GameAddress(at);
    let (count, stride, address) = object(objects, layout, at)?;
    let size = count
        .checked_mul(stride)
        .ok_or(Error::Size { object: at })?;
    let format = if stride == 4 {
        IndexFormat::U32
    } else {
        IndexFormat::U16
    };
    Ok(IndexBuffer::View(IndexView {
        address: GameAddress(address),
        size,
        format,
    }))
}

fn vertex_buffers(
    context: &Window,
    objects: &dyn Fetch,
    layout: &Layout,
) -> Result<Option<VertexBuffers>, Error> {
    let count = context.u32(layout.vertex_count)?;
    if count as usize > VERTEX_SLOTS {
        return Err(Error::VertexCount(count));
    }
    let mut out = VertexBuffers {
        views: [NO_VIEW; VERTEX_SLOTS],
        len: 0,
    };
    for slot in 0..count as usize {
        let at = context.u64(layout.vertex_slots + 8 * slot)?;
        if at == 0 {
            continue;
        }
        let at = GameAddress(at);
        let (elements, stride, address) = object(objects, layout, at)?;
        let word = context.u64(layout.vertex_words + 8 * slot)?;
        let offset = (word >> 32) as u32;
        let size = elements
            .checked_mul(stride)
            .ok_or(Error::Size { object: at })?;
        out.views[out.len] = VertexView {
            address: GameAddress(
                address
                    .checked_add(u64::from(offset))
                    .ok_or(Error::Offset { slot })?,
            ),
            size: size.checked_sub(offset).ok_or(Error::Offset { slot })?,
            stride: word as u32,
        };
        out.len += 1;
    }
    Ok((out.len > 0).then_some(out))
}

/// The calls the state flush makes for the input assembly of a context, entered with the low
/// dirty word `dirty`. `context` holds [`Layout::window`] of the context; `objects` gives the
/// buffer objects it points to.
///
/// The topology is compared with its shadow whatever the dirty word says. A rectangle list or an
/// unknown topology is an error even when it is not sent, since the draw needs it.
pub fn flush(
    context: &Window,
    objects: &dyn Fetch,
    layout: &Layout,
    dirty: u64,
) -> Result<Flush, Error> {
    let current = context.u8(layout.topology)?;
    let topology = topology_of(current)?;
    let sent = current != context.u8(layout.topology_shadow)?;
    let index = if dirty & INDEX_DIRTY != 0 {
        Some(index_buffer(context, objects, layout)?)
    } else {
        None
    };
    let vertex = if dirty & VERTEX_DIRTY != 0 {
        vertex_buffers(context, objects, layout)?
    } else {
        None
    };
    Ok(Flush {
        topology: sent.then_some(topology),
        index,
        vertex,
    })
}

/// The static index buffers the game builds once (E2c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaticBuffer {
    /// Triangles (0, i, i + 1): 378 16-bit indices, fans of up to 128 vertices.
    Fan,
    /// 6 indices per 4 vertices: 3,072 16-bit indices, quad lists of up to 2,048 vertices.
    Quads,
}

const FAN_MAX_VERTICES: u32 = 128;
const QUADS_MAX_VERTICES: u32 = 2048;

/// The indexed draw a non-indexed draw becomes: through `buffer`, from its first index, with the
/// draw's first vertex as the base vertex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticDraw {
    pub buffer: StaticBuffer,
    pub indices: u32,
    pub base_vertex: u32,
}

/// What the game's non-indexed draw makes of a draw of `vertices` from `first_vertex` with the
/// engine topology `topology`: `None` when it draws it as it is.
///
/// A fan takes 3 × vertices − 6 indices, and a quad list (6 × vertices) / 4, rounded down, as the
/// draw computes them. A count the static buffer does not cover is an error, as is a fan of fewer
/// than two vertices, whose count the draw would wrap.
pub fn indexed_draw(
    topology: u8,
    vertices: u32,
    first_vertex: u32,
) -> Result<Option<StaticDraw>, Error> {
    let (buffer, indices) = match topology {
        TRIANGLE_FAN if (2..=FAN_MAX_VERTICES).contains(&vertices) => {
            (StaticBuffer::Fan, 3 * vertices - 6)
        }
        QUAD_LIST if vertices <= QUADS_MAX_VERTICES => (StaticBuffer::Quads, 6 * vertices / 4),
        TRIANGLE_FAN | QUAD_LIST => return Err(Error::Vertices { topology, vertices }),
        RECTANGLE_LIST => return Err(Error::RectangleList),
        _ => return Ok(None),
    };
    Ok(Some(StaticDraw {
        buffer,
        indices,
        base_vertex: first_vertex,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Bytes outside the context: a few hand-built regions. A fetch must fit in one.
    #[derive(Default)]
    pub(crate) struct Fake {
        regions: Vec<(u64, Vec<u8>)>,
    }

    impl Fake {
        pub(crate) fn region(&mut self, at: u64, len: usize) {
            self.regions.push((at, vec![0; len]));
        }

        pub(crate) fn put(&mut self, address: u64, bytes: &[u8]) {
            for (at, region) in &mut self.regions {
                if let Some(start) = address.checked_sub(*at).map(|s| s as usize)
                    && start + bytes.len() <= region.len()
                {
                    region[start..start + bytes.len()].copy_from_slice(bytes);
                    return;
                }
            }
            panic!("no region holds {address:#x}");
        }
    }

    impl Fetch for Fake {
        fn fetch(&self, at: GameAddress, len: usize) -> Option<Reader<'_>> {
            self.regions.iter().find_map(|(start, region)| {
                let from = at.0.checked_sub(*start)? as usize;
                Some(Reader::new(region.get(from..from.checked_add(len)?)?))
            })
        }
    }

    /// A context's bytes from offset 0, as a test builds them.
    pub(crate) struct Context(pub(crate) Vec<u8>);

    impl Context {
        pub(crate) fn new() -> Self {
            Context(vec![0; 0x12700])
        }

        pub(crate) fn put(&mut self, offset: usize, bytes: &[u8]) {
            self.0[offset..offset + bytes.len()].copy_from_slice(bytes);
        }

        /// The window `[start, end)` of it, as the caller would copy it.
        pub(crate) fn window(&self, (start, end): (usize, usize)) -> Window<'_> {
            Window {
                start,
                reader: Reader::new(&self.0[start..end]),
            }
        }
    }

    const OBJECTS: u64 = 0x80_0000;
    const L: Layout = BUILD_1_0_2_1;

    /// A topology already sent as a triangle list, no buffer bound, and room for 64 objects.
    fn context() -> (Context, Fake) {
        let mut c = Context::new();
        c.put(L.topology, &[TRIANGLE_LIST]);
        c.put(L.topology_shadow, &[TRIANGLE_LIST]);
        let mut f = Fake::default();
        f.region(OBJECTS, 0x40 * 64);
        (c, f)
    }

    /// Buffer object `n`: its address.
    fn object_at(f: &mut Fake, n: u64, count: u32, stride: u16, address: u64) -> u64 {
        let at = OBJECTS + 0x40 * n;
        f.put(at + L.object_count as u64, &count.to_le_bytes());
        f.put(at + L.object_stride as u64, &stride.to_le_bytes());
        f.put(at + L.object_address as u64, &address.to_le_bytes());
        at
    }

    fn bind_vertex(c: &mut Context, slot: usize, object: u64, offset: u32, stride: u32) {
        c.put(L.vertex_slots + 8 * slot, &object.to_le_bytes());
        let word = u64::from(offset) << 32 | u64::from(stride);
        c.put(L.vertex_words + 8 * slot, &word.to_le_bytes());
    }

    fn vertex_count(c: &mut Context, n: u32) {
        c.put(L.vertex_count, &n.to_le_bytes());
    }

    fn run(c: &Context, f: &Fake, dirty: u64) -> Result<Flush, Error> {
        flush(&c.window(L.window), f, &L, dirty)
    }

    #[test]
    fn every_field_is_in_the_window() {
        let (start, end) = L.window;
        for (at, size) in [
            (L.topology, 1),
            (L.topology_shadow, 1),
            (L.vertex_slots, 8 * VERTEX_SLOTS),
            (L.vertex_count, 4),
            (L.vertex_words, 8 * VERTEX_SLOTS),
            (L.index, 8),
        ] {
            assert!(start <= at && at + size <= end, "{at:#x}");
        }
        for (at, size) in [
            (L.object_count, 4),
            (L.object_stride, 2),
            (L.object_flags, 2),
            (L.object_address, 8),
        ] {
            assert!(at + size <= L.object_len, "{at:#x}");
        }
    }

    #[test]
    fn vertex_buffers_are_packed_from_slot_0() {
        let (mut c, mut f) = context();
        let a = object_at(&mut f, 0, 100, 16, 0x1_0000);
        let b = object_at(&mut f, 1, 50, 32, 0x2_0000);
        bind_vertex(&mut c, 1, a, 0x10, 16);
        bind_vertex(&mut c, 3, b, 0, 32);
        vertex_count(&mut c, 4);
        let vertex = run(&c, &f, VERTEX_DIRTY).unwrap().vertex.unwrap();
        assert_eq!(
            vertex.views(),
            [
                VertexView {
                    address: GameAddress(0x1_0010),
                    size: 100 * 16 - 0x10,
                    stride: 16,
                },
                VertexView {
                    address: GameAddress(0x2_0000),
                    size: 50 * 32,
                    stride: 32,
                },
            ]
        );
    }

    #[test]
    fn a_slot_at_or_past_the_count_is_not_read() {
        let (mut c, mut f) = context();
        let a = object_at(&mut f, 0, 10, 4, 0x1_0000);
        bind_vertex(&mut c, 0, a, 0, 4);
        bind_vertex(&mut c, 1, a, 0, 4);
        vertex_count(&mut c, 1);
        let vertex = run(&c, &f, VERTEX_DIRTY).unwrap().vertex.unwrap();
        assert_eq!(vertex.views().len(), 1);
    }

    #[test]
    fn no_vertex_buffer_is_no_call() {
        let (mut c, mut f) = context();
        assert_eq!(run(&c, &f, VERTEX_DIRTY).unwrap().vertex, None);
        let a = object_at(&mut f, 0, 10, 4, 0x1_0000);
        bind_vertex(&mut c, 5, a, 0, 4);
        vertex_count(&mut c, 3);
        assert_eq!(run(&c, &f, VERTEX_DIRTY).unwrap().vertex, None);
    }

    #[test]
    fn all_32_slots_fit_and_a_33rd_is_an_error() {
        let (mut c, mut f) = context();
        let a = object_at(&mut f, 0, 10, 4, 0x1_0000);
        for slot in 0..VERTEX_SLOTS {
            bind_vertex(&mut c, slot, a, 0, 4);
        }
        vertex_count(&mut c, 32);
        let vertex = run(&c, &f, VERTEX_DIRTY).unwrap().vertex.unwrap();
        assert_eq!(vertex.views().len(), 32);
        vertex_count(&mut c, 33);
        assert_eq!(run(&c, &f, VERTEX_DIRTY), Err(Error::VertexCount(33)));
    }

    #[test]
    fn a_vertex_offset_past_the_end_is_an_error() {
        let (mut c, mut f) = context();
        let a = object_at(&mut f, 0, 10, 4, 0x1_0000);
        bind_vertex(&mut c, 0, a, 40, 4);
        vertex_count(&mut c, 1);
        let vertex = run(&c, &f, VERTEX_DIRTY).unwrap().vertex.unwrap();
        assert_eq!(vertex.views()[0].size, 0);
        bind_vertex(&mut c, 0, a, 41, 4);
        assert_eq!(run(&c, &f, VERTEX_DIRTY), Err(Error::Offset { slot: 0 }));
    }

    #[test]
    fn no_index_buffer_is_an_explicit_empty_view() {
        let (c, f) = context();
        assert_eq!(
            run(&c, &f, INDEX_DIRTY).unwrap().index,
            Some(IndexBuffer::Empty)
        );
    }

    #[test]
    fn an_index_buffer_is_32_bit_only_with_a_stride_of_4() {
        let (mut c, mut f) = context();
        for (stride, format) in [
            (4, IndexFormat::U32),
            (2, IndexFormat::U16),
            (1, IndexFormat::U16),
        ] {
            let at = object_at(&mut f, 0, 300, stride, 0x3_0000);
            c.put(L.index, &at.to_le_bytes());
            assert_eq!(
                run(&c, &f, INDEX_DIRTY).unwrap().index,
                Some(IndexBuffer::View(IndexView {
                    address: GameAddress(0x3_0000),
                    size: 300 * u32::from(stride),
                    format,
                }))
            );
        }
    }

    #[test]
    fn the_stride_is_the_low_12_bits() {
        let (mut c, mut f) = context();
        let at = object_at(&mut f, 0, 8, 0xf004, 0x3_0000);
        c.put(L.index, &at.to_le_bytes());
        let Some(IndexBuffer::View(view)) = run(&c, &f, INDEX_DIRTY).unwrap().index else {
            panic!("no view");
        };
        assert_eq!((view.size, view.format), (32, IndexFormat::U32));
    }

    #[test]
    fn a_size_past_32_bits_is_an_error() {
        let (mut c, mut f) = context();
        let at = object_at(&mut f, 0, u32::MAX, 4, 0x3_0000);
        c.put(L.index, &at.to_le_bytes());
        let object = GameAddress(at);
        assert_eq!(run(&c, &f, INDEX_DIRTY), Err(Error::Size { object }));
    }

    #[test]
    fn without_their_bits_the_buffers_are_not_sent() {
        let (mut c, mut f) = context();
        let a = object_at(&mut f, 0, 10, 4, 0x1_0000);
        bind_vertex(&mut c, 0, a, 0, 4);
        vertex_count(&mut c, 1);
        c.put(L.index, &a.to_le_bytes());
        let none = run(&c, &f, !(INDEX_DIRTY | VERTEX_DIRTY)).unwrap();
        assert_eq!((none.index, none.vertex), (None, None));
    }

    #[test]
    fn the_unverified_flag_is_an_error() {
        let (mut c, mut f) = context();
        let a = object_at(&mut f, 0, 10, 4, 0x1_0000);
        let object = GameAddress(a);
        f.put(a + L.object_flags as u64, &UNVERIFIED_FLAG.to_le_bytes());
        c.put(L.index, &a.to_le_bytes());
        assert_eq!(run(&c, &f, INDEX_DIRTY), Err(Error::Unverified { object }));
        bind_vertex(&mut c, 0, a, 0, 4);
        vertex_count(&mut c, 1);
        assert_eq!(run(&c, &f, VERTEX_DIRTY), Err(Error::Unverified { object }));
        f.put(a + L.object_flags as u64, &(!UNVERIFIED_FLAG).to_le_bytes());
        assert!(run(&c, &f, INDEX_DIRTY | VERTEX_DIRTY).is_ok());
    }

    #[test]
    fn the_topology_is_sent_when_it_differs_from_its_shadow() {
        let (mut c, f) = context();
        assert_eq!(run(&c, &f, 0).unwrap().topology, None);
        for (value, sent) in [
            (POINT_LIST, Topology::PointList),
            (LINE_LIST, Topology::LineList),
            (LINE_STRIP, Topology::LineStrip),
            (TRIANGLE_STRIP, Topology::TriangleStrip),
            (TRIANGLE_FAN, Topology::TriangleList),
            (QUAD_LIST, Topology::TriangleList),
        ] {
            c.put(L.topology, &[value]);
            assert_eq!(run(&c, &f, 0).unwrap().topology, Some(sent), "{value:#x}");
        }
    }

    #[test]
    fn a_rectangle_list_or_an_unknown_topology_is_an_error() {
        let (mut c, f) = context();
        c.put(L.topology, &[RECTANGLE_LIST]);
        c.put(L.topology_shadow, &[RECTANGLE_LIST]);
        assert_eq!(run(&c, &f, 0), Err(Error::RectangleList));
        c.put(L.topology, &[0x12]);
        assert_eq!(run(&c, &f, 0), Err(Error::Topology(0x12)));
        assert_eq!(
            indexed_draw(RECTANGLE_LIST, 4, 0),
            Err(Error::RectangleList)
        );
    }

    #[test]
    fn an_object_that_was_not_fetched_is_an_error() {
        let (mut c, f) = context();
        c.put(L.index, &0xdead_0000u64.to_le_bytes());
        let at = GameAddress(0xdead_0000);
        let len = L.object_len;
        assert_eq!(
            run(&c, &f, INDEX_DIRTY),
            Err(Error::Unfetched(Unfetched { at, len }))
        );
    }

    #[test]
    fn a_window_too_short_is_an_error() {
        let (c, f) = context();
        let (start, end) = L.window;
        let short = c.window((start, end - 1));
        assert!(matches!(
            flush(&short, &f, &L, INDEX_DIRTY),
            Err(Error::Short(_))
        ));
        let late = c.window((start + 1, end));
        assert!(matches!(flush(&late, &f, &L, 0), Err(Error::Short(_))));
    }

    #[test]
    fn fans_at_the_edges() {
        let fan = |n| indexed_draw(TRIANGLE_FAN, n, 7);
        for (vertices, indices) in [(2, 0), (3, 3), (4, 6), (127, 375), (128, 378)] {
            assert_eq!(
                fan(vertices),
                Ok(Some(StaticDraw {
                    buffer: StaticBuffer::Fan,
                    indices,
                    base_vertex: 7,
                })),
                "{vertices}"
            );
        }
        for vertices in [0, 1, 129, u32::MAX] {
            let topology = TRIANGLE_FAN;
            assert_eq!(fan(vertices), Err(Error::Vertices { topology, vertices }));
        }
    }

    #[test]
    fn quads_at_the_edges() {
        let quads = |n| indexed_draw(QUAD_LIST, n, 9);
        for (vertices, indices) in [
            (0, 0),
            (1, 1),
            (3, 4),
            (4, 6),
            (5, 7),
            (8, 12),
            (2047, 3070),
            (2048, 3072),
        ] {
            assert_eq!(
                quads(vertices),
                Ok(Some(StaticDraw {
                    buffer: StaticBuffer::Quads,
                    indices,
                    base_vertex: 9,
                })),
                "{vertices}"
            );
        }
        for vertices in [2049, u32::MAX] {
            let topology = QUAD_LIST;
            assert_eq!(quads(vertices), Err(Error::Vertices { topology, vertices }));
        }
    }

    #[test]
    fn other_topologies_draw_as_they_are() {
        for topology in [
            POINT_LIST,
            LINE_LIST,
            LINE_STRIP,
            TRIANGLE_LIST,
            TRIANGLE_STRIP,
        ] {
            assert_eq!(indexed_draw(topology, 3, 0), Ok(None));
        }
    }
}
