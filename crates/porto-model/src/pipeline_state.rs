//! The decoder of the pipeline state (piece P03, part of N2; porto#472).
//!
//! The 32-byte pipeline-state key `gfx_flush_state` builds on its stack and the root signature it
//! emits. From porto `docs/re/E02b-pipeline-state-and-root.md` §3: level A for every key field and
//! for the root-signature pointer. The topology class the key carries is derived from E2c's
//! topology byte; see [`topology_class`] for what is read and what is not. Offsets are those of
//! build 1.0.2.1, kept as data in [`Layout`].
//!
//! The key comes from the context window alone. The root signature lies in the bound shader
//! program, so it comes through [`Fetch`]. A field past the window, or a program that was not
//! fetched, is an [`Error`], never a default: the list stays on the fallback.
//!
//! The override fast path is not decoded: when `ctx+0x12330` is non-zero the flush takes the
//! override and neither builds nor looks up the key (E2b §3), so [`decode`] is [`Error::Override`].

use porto_types::GameAddress;

use crate::input_assembly::{Fetch, Unfetched, Window, fetch};
use crate::reader::ShortRead;

/// Bits `16`, `18..23` and `31` of the low dirty word: the set that makes `gfx_flush_state` rebuild
/// the key and look the pipeline state up (E2b §2, mask `0x80fd0000`).
pub const REBUILD_DIRTY: u64 = 0x80fd_0000;

/// Where the fields are: in the context, and in the bound shader program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The context's bytes a decode needs, `[start, end)`: every field below that is in the
    /// context lies in it.
    pub window: (usize, usize),
    /// `ctx+0x12328`: the bound shader program pointer (`u64`).
    pub program: usize,
    /// `ctx+0x12320`: the input-layout pointer (`u64`).
    pub input_layout: usize,
    /// `ctx+0x12330`: the per-context override entry. Non-zero means the flush takes the override
    /// path and neither builds nor looks up the key (E2b §3).
    pub override_entry: usize,
    /// `ctx+0x12378`: the blend-state ID (`u16`).
    pub blend: usize,
    /// `ctx+0x1236e`: the depth-stencil-state ID (`u16`).
    pub depth_stencil: usize,
    /// `ctx+0x1236c`: the rasterizer-state ID (`u8`).
    pub rasterizer: usize,
    /// `ctx+0x1237a`: the sample/MSAA descriptor ID; its low 7 bits enter the key (`u8`).
    pub sample: usize,
    /// `ctx+0x1237d`: E2c's primitive topology byte (`u8`), mapped into the key.
    pub topology: usize,
    /// `ctx+0x12410`: the eight render-target DXGI formats (`8 × u8`).
    pub targets: usize,
    /// `ctx+0x12418`: the depth-stencil DXGI format (`u8`).
    pub depth_format: usize,
    /// In the shader program: the `ID3D12RootSignature*` (`u64`, E2b §4).
    pub root_signature: usize,
}

/// Build 1.0.2.1 (E2b §3).
pub const BUILD_1_0_2_1: Layout = Layout {
    window: (0x12320, 0x12420),
    program: 0x12328,
    input_layout: 0x12320,
    override_entry: 0x12330,
    blend: 0x12378,
    depth_stencil: 0x1236e,
    rasterizer: 0x1236c,
    sample: 0x1237a,
    topology: 0x1237d,
    targets: 0x12410,
    depth_format: 0x12418,
    root_signature: 0x80,
};

/// The 32-byte pipeline-state key (E2b §3; build 1.0.2.1). Every field is level A.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// `+0x00`, from `ctx+0x12328`: the bound shader program, which supplies the shader stages and
    /// the root signature.
    pub shader_program: GameAddress,
    /// `+0x08`, from `ctx+0x12320`: the input layout, the vertex declaration.
    pub input_layout: GameAddress,
    /// `+0x10`, from `ctx+0x12378`: the blend-state ID.
    pub blend: u16,
    /// `+0x12`, from `ctx+0x1236e`: the depth-stencil-state ID.
    pub depth_stencil: u16,
    /// `+0x14`, from `ctx+0x1236c`: the rasterizer-state ID.
    pub rasterizer: u8,
    /// `+0x15`, from `ctx+0x1237a & 0x7f`: the sample/MSAA descriptor ID.
    pub sample: u8,
    /// `+0x16`: the primitive-topology class, see [`topology_class`].
    pub topology: u8,
    /// `+0x17..+0x1e`, from `ctx+0x12410..0x12417`: the eight render-target formats.
    pub targets: [u8; 8],
    /// `+0x1f`, from `ctx+0x12418`: the depth-stencil format.
    pub depth_format: u8,
}

impl Key {
    /// The 32 bytes, as the engine packs them on its stack before `pso_cache_lookup`.
    pub fn bytes(&self) -> [u8; 32] {
        let mut key = [0; 32];
        key[0x00..0x08].copy_from_slice(&self.shader_program.0.to_le_bytes());
        key[0x08..0x10].copy_from_slice(&self.input_layout.0.to_le_bytes());
        key[0x10..0x12].copy_from_slice(&self.blend.to_le_bytes());
        key[0x12..0x14].copy_from_slice(&self.depth_stencil.to_le_bytes());
        key[0x14] = self.rasterizer;
        key[0x15] = self.sample;
        key[0x16] = self.topology;
        key[0x17..0x1f].copy_from_slice(&self.targets);
        key[0x1f] = self.depth_format;
        key
    }
}

/// The engine's topology bytes (E2c §3; the values are the console's).
const POINT_LIST: u8 = 1;
const LINE_LIST: u8 = 2;
const LINE_STRIP: u8 = 3;
const TRIANGLE_LIST: u8 = 4;
const TRIANGLE_STRIP: u8 = 5;
const TRIANGLE_FAN: u8 = 6;
const RECTANGLE_LIST: u8 = 0x11;
const QUAD_LIST: u8 = 0x13;

/// The class the key carries for E2c's topology byte `topology` (E2b §3). The five class values
/// (`1`, `2`, `4`, `0x11`, `0x20`) are E2b's, level A. Which E2c byte maps to which is read at
/// `+0x32710..+0x32749` (E2c §3, porto#552, level A): `1` gives `1`; `2` and `3` give `2`; `0x11`
/// gives `0x11`; any other byte below `0x20` gives `4`, which includes `4`, `5`, `6` and the quad
/// list `0x13`; and `0x20` and above give `0x20`. So a strip and a fan are filed with the triangle
/// list, and a quad list with it too. An E2c byte with no class — one we do not name — is an
/// error, so the list stays on the fallback.
fn topology_class(topology: u8) -> Result<u8, Error> {
    match topology {
        POINT_LIST => Ok(1),
        LINE_LIST | LINE_STRIP => Ok(2),
        TRIANGLE_LIST | TRIANGLE_STRIP | TRIANGLE_FAN | QUAD_LIST => Ok(4),
        RECTANGLE_LIST => Ok(0x11),
        other => Err(Error::Topology(other)),
    }
}

/// The pipeline state a draw sends: the key the engine looks the pipeline up with, and the root
/// signature it binds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub key: Key,
    /// `[program+0x80]`: the `ID3D12RootSignature*` sent with `SetGraphicsRootSignature` (`0x110`).
    pub root_signature: GameAddress,
}

/// Why a pipeline state is left to the fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A field past the window, or past the bytes fetched.
    Short(ShortRead),
    Unfetched(Unfetched),
    /// The context has no bound shader program (`ctx+0x12328` is null).
    NoProgram,
    /// The context's override entry (`ctx+0x12330`) is non-zero: the flush takes the override
    /// path and neither builds nor looks up the key (E2b §3).
    Override,
    /// E2c's topology byte has no class in the key.
    Topology(u8),
    /// The bound shader program's root signature (`[program+0x80]`) is null: the title has not
    /// built it yet.
    NoRootSignature,
    /// An address it computed from the game's data overflowed the address space.
    Address,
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

/// The pipeline state of a context. `context` holds [`Layout::window`] of the context; `game` gives
/// the shader program's root-signature pointer.
///
/// The key is read from the context whatever the dirty word says, since a look-up needs it; the
/// dirty test that decides whether the flush rebuilds it is [`REBUILD_DIRTY`], and is the caller's.
pub fn decode(context: &Window, game: &dyn Fetch, layout: &Layout) -> Result<State, Error> {
    if context.u64(layout.override_entry)? != 0 {
        return Err(Error::Override);
    }
    let program = context.u64(layout.program)?;
    if program == 0 {
        return Err(Error::NoProgram);
    }
    let mut targets = [0; 8];
    for (i, target) in targets.iter_mut().enumerate() {
        *target = context.u8(layout.targets + i)?;
    }
    let key = Key {
        shader_program: GameAddress(program),
        input_layout: GameAddress(context.u64(layout.input_layout)?),
        blend: context.u16(layout.blend)?,
        depth_stencil: context.u16(layout.depth_stencil)?,
        rasterizer: context.u8(layout.rasterizer)?,
        sample: context.u8(layout.sample)? & 0x7f,
        topology: topology_class(context.u8(layout.topology)?)?,
        targets,
        depth_format: context.u8(layout.depth_format)?,
    };
    let at = GameAddress(
        program
            .checked_add(layout.root_signature as u64)
            .ok_or(Error::Address)?,
    );
    let root_signature = fetch(game, at, 8)?.u64(0)?;
    if root_signature == 0 {
        return Err(Error::NoRootSignature);
    }
    Ok(State {
        key,
        root_signature: GameAddress(root_signature),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_assembly::tests::{Context, Fake};

    const PROGRAM: u64 = 0x30_0000;
    const L: Layout = BUILD_1_0_2_1;

    /// A context whose every byte is its own low offset, so a field moved by one reads another
    /// value; a shader program whose root signature is `ROOT_SIG`. The topology byte is a valid
    /// class, so a decode reaches its later fields, and the byte after it is not.
    fn context() -> (Context, Fake) {
        let mut c = Context(vec![0; 0x12420]);
        for (i, b) in c.0.iter_mut().enumerate() {
            *b = i as u8;
        }
        // The override entry has to be null, or every decode takes the override path.
        c.put(L.override_entry, &0u64.to_le_bytes());
        c.put(L.topology, &[TRIANGLE_LIST]);
        let mut f = Fake::default();
        f.region(PROGRAM, 0x100);
        (c, f)
    }

    fn program(c: &mut Context, p: u64) {
        c.put(L.program, &p.to_le_bytes());
    }

    const ROOT_SIG: u64 = 0x5_0000;

    fn run(c: &Context, f: &Fake) -> Result<State, Error> {
        decode(&c.window(L.window), f, &L)
    }

    #[test]
    fn every_field_is_in_the_window() {
        let (start, end) = L.window;
        for (at, size) in [
            (L.program, 8),
            (L.input_layout, 8),
            (L.override_entry, 8),
            (L.blend, 2),
            (L.depth_stencil, 2),
            (L.rasterizer, 1),
            (L.sample, 1),
            (L.topology, 1),
            (L.targets, 8),
            (L.depth_format, 1),
        ] {
            assert!(start <= at && at + size <= end, "{at:#x}");
        }
    }

    /// Every field of the build layout pinned to its study offset, so a typo in the table above
    /// fails here rather than passing every other test.
    #[test]
    fn the_build_layout_pins_every_offset_to_the_study() {
        // E2b §3 (key) and §4 (program root signature), build 1.0.2.1.
        assert_eq!(BUILD_1_0_2_1.window, (0x12320, 0x12420));
        assert_eq!(BUILD_1_0_2_1.program, 0x12328); // E2b §3 key +0x00, ctx+0x12328
        assert_eq!(BUILD_1_0_2_1.input_layout, 0x12320); // key +0x08
        assert_eq!(BUILD_1_0_2_1.override_entry, 0x12330); // E2b §3 override fast path
        assert_eq!(BUILD_1_0_2_1.blend, 0x12378); // key +0x10
        assert_eq!(BUILD_1_0_2_1.depth_stencil, 0x1236e); // key +0x12
        assert_eq!(BUILD_1_0_2_1.rasterizer, 0x1236c); // key +0x14
        assert_eq!(BUILD_1_0_2_1.sample, 0x1237a); // key +0x15
        assert_eq!(BUILD_1_0_2_1.topology, 0x1237d); // key +0x16 (E2c §3)
        assert_eq!(BUILD_1_0_2_1.targets, 0x12410); // key +0x17..+0x1e
        assert_eq!(BUILD_1_0_2_1.depth_format, 0x12418); // key +0x1f
        assert_eq!(BUILD_1_0_2_1.root_signature, 0x80); // E2b §4 program, the root signature
    }

    #[test]
    fn the_root_signature_comes_from_the_program() {
        let (mut c, mut f) = context();
        program(&mut c, PROGRAM);
        f.put(PROGRAM + L.root_signature as u64, &ROOT_SIG.to_le_bytes());
        assert_eq!(run(&c, &f).unwrap().root_signature, GameAddress(ROOT_SIG));
    }

    #[test]
    fn the_key_has_each_field_at_its_place() {
        let (mut c, mut f) = context();
        program(&mut c, PROGRAM);
        f.put(PROGRAM + L.root_signature as u64, &ROOT_SIG.to_le_bytes());
        c.put(L.input_layout, &0x1_0000u64.to_le_bytes());
        c.put(L.blend, &0xa1b2u16.to_le_bytes());
        c.put(L.depth_stencil, &0xc3d4u16.to_le_bytes());
        c.put(L.rasterizer, &[0x55]);
        c.put(L.sample, &[0xe6]);
        c.put(L.topology, &[TRIANGLE_LIST]);
        c.put(L.targets, &[1, 2, 3, 4, 5, 6, 7, 8]);
        c.put(L.depth_format, &[0x2a]);
        let state = run(&c, &f).unwrap();
        assert_eq!(
            state.key.bytes(),
            [
                0x00, 0x00, 0x30, 0x00, 0, 0, 0, 0, // shader program
                0x00, 0x00, 0x01, 0x00, 0, 0, 0, 0, // input layout
                0xb2, 0xa1, // blend
                0xd4, 0xc3, // depth-stencil
                0x55, // rasterizer
                0x66, // sample, bit 7 masked out
                0x04, // topology class of a triangle list
                1, 2, 3, 4, 5, 6, 7, 8,    // targets
                0x2a, // depth format
            ]
        );
    }

    #[test]
    fn the_sample_id_is_seven_bits() {
        let (mut c, mut f) = context();
        program(&mut c, PROGRAM);
        f.put(PROGRAM + L.root_signature as u64, &ROOT_SIG.to_le_bytes());
        c.put(L.sample, &[0x80 | 0x0f]);
        assert_eq!(run(&c, &f).unwrap().key.sample, 0x0f);
    }

    #[test]
    fn every_known_topology_has_a_class() {
        for (topology, class) in [
            (POINT_LIST, 1),
            (LINE_LIST, 2),
            (LINE_STRIP, 2),
            (TRIANGLE_LIST, 4),
            (TRIANGLE_STRIP, 4),
            (TRIANGLE_FAN, 4),
            (RECTANGLE_LIST, 0x11),
            (QUAD_LIST, 4),
        ] {
            assert_eq!(topology_class(topology), Ok(class), "{topology:#x}");
        }
    }

    #[test]
    fn an_unknown_topology_is_an_error() {
        let (mut c, f) = context();
        program(&mut c, PROGRAM);
        c.put(L.topology, &[0x12]);
        assert_eq!(run(&c, &f), Err(Error::Topology(0x12)));
        assert_eq!(topology_class(0), Err(Error::Topology(0)));
    }

    #[test]
    fn without_a_program_there_is_no_state() {
        let (mut c, f) = context();
        c.put(L.program, &0u64.to_le_bytes());
        assert_eq!(run(&c, &f), Err(Error::NoProgram));
    }

    #[test]
    fn an_override_entry_takes_the_decode_off_the_key() {
        let (mut c, mut f) = context();
        program(&mut c, PROGRAM);
        f.put(PROGRAM + L.root_signature as u64, &ROOT_SIG.to_le_bytes());
        c.put(L.override_entry, &0x1_0000u64.to_le_bytes());
        assert_eq!(run(&c, &f), Err(Error::Override));
    }

    #[test]
    fn a_null_root_signature_is_an_error() {
        let (mut c, mut f) = context();
        program(&mut c, PROGRAM);
        f.put(PROGRAM + L.root_signature as u64, &0u64.to_le_bytes());
        assert_eq!(run(&c, &f), Err(Error::NoRootSignature));
    }

    #[test]
    fn a_program_that_was_not_fetched_is_an_error() {
        let (mut c, f) = context();
        program(&mut c, 0xdead_0000);
        let at = GameAddress(0xdead_0000 + L.root_signature as u64);
        assert_eq!(run(&c, &f), Err(Error::Unfetched(Unfetched { at, len: 8 })));
    }

    #[test]
    fn a_window_too_short_is_an_error() {
        let (mut c, mut f) = context();
        program(&mut c, PROGRAM);
        f.put(PROGRAM + L.root_signature as u64, &ROOT_SIG.to_le_bytes());
        let (start, end) = L.window;
        // The window ends just before the last field.
        let short = c.window((start, L.depth_format));
        assert!(matches!(decode(&short, &f, &L), Err(Error::Short(_))));
        // The window starts one past the first field, which then wraps.
        let late = c.window((start + 1, end));
        assert!(matches!(decode(&late, &f, &L), Err(Error::Short(_))));
    }

    /// Moving any decoded offset by one reads another field, so the state changes: a decode that
    /// ignored an offset would not notice.
    #[test]
    fn every_offset_is_read() {
        let (mut c, mut f) = context();
        program(&mut c, PROGRAM);
        f.put(PROGRAM + L.root_signature as u64, &ROOT_SIG.to_le_bytes());
        let base = run(&c, &f).unwrap();
        for shift in [
            |l: &mut Layout| l.program += 1,
            |l: &mut Layout| l.input_layout += 1,
            |l: &mut Layout| l.override_entry += 1,
            |l: &mut Layout| l.blend += 1,
            |l: &mut Layout| l.depth_stencil += 1,
            |l: &mut Layout| l.rasterizer += 1,
            |l: &mut Layout| l.sample += 1,
            |l: &mut Layout| l.topology += 1,
            |l: &mut Layout| l.targets += 1,
            |l: &mut Layout| l.depth_format += 1,
        ] {
            let mut l = L;
            shift(&mut l);
            assert_ne!(decode(&c.window(l.window), &f, &l), Ok(base), "{l:?}");
        }
    }
}
