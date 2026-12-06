//! From the engine's draw calls to our commands (piece P41, part of N6).
//!
//! Each engine call is one [`Call`]: a direct draw, dispatch or mesh dispatch, or one of the ten
//! `ExecuteIndirect` wrappers ([`Wrapper`], E7). [`CallRecorder::record`] runs the steps the
//! original runs before the call, in its order, through [`Flushes`], then pushes the call itself
//! onto the list. What each step records is not here: the state and root flushes are P29's, the
//! pending barriers N7's.
//!
//! - **Order** (command-recorder spec §4.3; E2b §1, E2d §1). A draw or a mesh dispatch, direct or
//!   indirect, runs the callback, the state flush, the root flush and the pending barriers, then
//!   the call. A dispatch on the graphics context runs the callback and the compute flush, which
//!   flushes its own barriers, then the call.
//! - **The compute context stops the list** (spec §4.3). `_v2`, `_v4` and `gfx_compute_dispatch`
//!   start with the compute context's flush, which stays on the fallback until N10, so they push
//!   [`RecordingPath::ComputeFlushOnCompute`]'s stop and run nothing else. That also covers the
//!   console's single-pass dispatch, which only those two wrappers use (E7).
//! - **One record per `ExecuteIndirect`** (E7, A; spec §4.7), with the title's signature and the
//!   argument record's game address. The two forms of arguments give the same command for the
//!   same place: an object's address plus its base offset plus the caller's offset (E7, B), or
//!   the address itself. The object's fields come decoded ([`ArgumentBuffer`]); this module reads
//!   no bytes.
//! - **Fans and quads** (E2c, A; spec §4.4). `gfx_draw` with topology 6 or 0x13 binds the static
//!   fan or quad index buffer, flushes, draws indexed with the first vertex as the base vertex,
//!   then puts the previous index buffer back. The static buffer is pushed before the state flush,
//!   which is told so, and the previous one right after the draw, so that no later call sees the
//!   static one. A draw [`indexed_draw`] refuses stops the list at [`RecordingPath::Draws`].

use std::fmt;

use porto_model::input_assembly::{StaticBuffer, StaticDraw, indexed_draw};
use porto_recorder::commands::{
    Command, DispatchArguments, DrawArguments, DrawIndexedArguments, GameAddress, IndexBufferView,
    IndirectSignature,
};
use porto_recorder::ledger::{ContextClass, RecordingPath};
use porto_recorder::recorder::{ListStopped, PushOutcome, RecordingList};

/// The ten engine wrappers that call `ExecuteIndirect`, by our names (E7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wrapper {
    /// `gfx_execute_indirect`.
    ExecuteIndirect,
    /// `gfx_execute_indirect_v2`.
    V2,
    /// `gfx_execute_indirect_v3`.
    V3,
    /// `gfx_execute_indirect_v4`.
    V4,
    /// `gfx_execute_indirect_v5`.
    V5,
    /// `gfx_execute_indirect_v6`.
    V6,
    /// `gfx_execute_indirect_v7`.
    V7,
    /// `gfx_execute_indirect_v8`.
    V8,
    /// `gfx_execute_indirect_v9`.
    V9,
    /// `gfx_execute_indirect_v10`.
    V10,
}

/// How a wrapper's caller gives the argument record (E7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArgumentForm {
    /// A resource object and an offset into it.
    Object,
    /// A GPU address.
    Address,
}

impl Wrapper {
    /// Every wrapper.
    pub const ALL: [Self; 10] = [
        Self::ExecuteIndirect,
        Self::V2,
        Self::V3,
        Self::V4,
        Self::V5,
        Self::V6,
        Self::V7,
        Self::V8,
        Self::V9,
        Self::V10,
    ];

    /// The title's command signature this wrapper runs (E7's table, A).
    pub fn signature(self) -> IndirectSignature {
        match self {
            Self::ExecuteIndirect | Self::V3 => IndirectSignature::Dispatch,
            Self::V2 | Self::V4 => IndirectSignature::SinglePassDispatch,
            Self::V5 | Self::V6 => IndirectSignature::Draw,
            Self::V7 | Self::V8 => IndirectSignature::DrawIndexed,
            Self::V9 | Self::V10 => IndirectSignature::DispatchMesh,
        }
    }

    /// The context whose list it records on (E7, A).
    pub fn class(self) -> ContextClass {
        match self {
            Self::V2 | Self::V4 => ContextClass::Compute,
            _ => ContextClass::Graphics,
        }
    }

    /// How its caller gives the argument record (E7, B).
    pub fn form(self) -> ArgumentForm {
        match self {
            Self::ExecuteIndirect | Self::V2 | Self::V5 | Self::V7 | Self::V9 => {
                ArgumentForm::Object
            }
            Self::V3 | Self::V4 | Self::V6 | Self::V8 | Self::V10 => ArgumentForm::Address,
        }
    }
}

/// The fields of the engine's resource object that an `ExecuteIndirect` in the object form
/// uses, decoded by the object's reader (E3, E7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ArgumentBuffer {
    /// The object's game address, the one the address map resolves. Which field it is, the
    /// allocation address `+0x18` or the device address `+0x38` (they differ inside the second
    /// address window, E3), is open (E7, B): the reader that fills this decides it.
    pub address: GameAddress,
    /// The object's base offset (`+0x14`), or 0 when its flags carry none (E7, B).
    pub base_offset: u64,
}

/// Where an `ExecuteIndirect`'s argument record is, as the caller gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arguments {
    /// A resource object and an offset into it.
    Object { buffer: ArgumentBuffer, offset: u64 },
    /// A GPU address.
    Address(GameAddress),
}

impl Arguments {
    /// How these arguments are given.
    pub fn form(&self) -> ArgumentForm {
        match self {
            Self::Object { .. } => ArgumentForm::Object,
            Self::Address(_) => ArgumentForm::Address,
        }
    }

    /// The argument record's game address, or `None` past 64 bits.
    pub fn address(&self) -> Option<GameAddress> {
        match *self {
            Self::Object { buffer, offset } => buffer
                .address
                .0
                .checked_add(buffer.base_offset)?
                .checked_add(offset)
                .map(GameAddress),
            Self::Address(address) => Some(address),
        }
    }
}

/// One engine call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Call {
    /// `gfx_draw`, a non-indexed draw with the engine topology it runs with (`ctx+0x1237d`).
    /// `index_buffer` is the one the context binds (`ctx+0x12638`), as the state flush would
    /// send it, `None` when none is bound: a fan or a quad list puts it back after the draw.
    Draw {
        arguments: DrawArguments,
        topology: u8,
        index_buffer: Option<IndexBufferView>,
    },
    /// `gfx_draw_indexed` and `gfx_draw_indexed_alt`.
    DrawIndexed(DrawIndexedArguments),
    /// `gfx_dispatch_mesh`.
    DispatchMesh(DispatchArguments),
    /// `gfx_dispatch`, on the graphics context.
    Dispatch(DispatchArguments),
    /// `gfx_compute_dispatch`, on the compute context.
    ComputeDispatch(DispatchArguments),
    /// One of the `ExecuteIndirect` wrappers.
    Indirect {
        wrapper: Wrapper,
        arguments: Arguments,
    },
}

impl Call {
    /// The context whose list this call records on.
    pub fn class(&self) -> ContextClass {
        match self {
            Self::ComputeDispatch(_) => ContextClass::Compute,
            Self::Indirect { wrapper, .. } => wrapper.class(),
            _ => ContextClass::Graphics,
        }
    }
}

/// The steps the original runs before a call. Each pushes what its flush records onto `list`;
/// one that cannot record natively stops the list, and returns the stop.
pub trait Flushes {
    /// The pre-draw or pre-dispatch callback (`ctx+0x122c0`, dirty bits 40–41). It records
    /// nothing of its own, but runs where the original runs it.
    fn callback(&mut self, list: &mut RecordingList) -> Result<(), ListStopped>;

    /// The graphics state flush (`gfx_flush_state`). `static_index_buffer` is `Some` for a fan
    /// or a quad list: the static index buffer the call has just pushed, which stands in the
    /// context's index-buffer slot for this flush (E2c), so the flush must not send the context's
    /// own.
    fn state(
        &mut self,
        list: &mut RecordingList,
        static_index_buffer: Option<IndexBufferView>,
    ) -> Result<(), ListStopped>;

    /// The graphics root flush (`gfx_flush_root_params`), after the state flush on every draw.
    /// The original (E2b) reaches it from inside the state flush whenever root bits are dirty or
    /// the pipeline changed (that flush adds the re-bind and root-view bits, `0x70_0001_0000`,
    /// once it has emitted a pipeline), and directly when only root bits are dirty (the fast
    /// path). [`Flushes::state`] leaves that cascade to this step, so the root work, with the bits
    /// the state flush adds, is done here, once a draw.
    fn root(&mut self, list: &mut RecordingList) -> Result<(), ListStopped>;

    /// The pending barriers (`gfx_flush_pending_barriers`).
    fn barriers(&mut self, list: &mut RecordingList) -> Result<(), ListStopped>;

    /// The compute flush on the graphics context (`gfx_compute_flush_state`), barriers included.
    fn compute(&mut self, list: &mut RecordingList) -> Result<(), ListStopped>;
}

/// Why a call was not recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallError {
    /// The list had stopped, before or during this call: nothing more was pushed.
    Stopped(ListStopped),
    /// A call of one context, given the other context's list.
    Context {
        call: ContextClass,
        list: ContextClass,
    },
    /// The arguments came in the form this wrapper does not take.
    ArgumentForm(Wrapper),
    /// The argument record's address runs past 64 bits.
    ArgumentAddress(Wrapper),
}

impl From<ListStopped> for CallError {
    fn from(stopped: ListStopped) -> Self {
        Self::Stopped(stopped)
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped(stopped) => write!(f, "{stopped}"),
            Self::Context { call, list } => {
                write!(f, "a call of the {call:?} context on a {list:?} list")
            }
            Self::ArgumentForm(wrapper) => {
                write!(f, "{wrapper:?} takes its arguments as {:?}", wrapper.form())
            }
            Self::ArgumentAddress(wrapper) => {
                write!(f, "{wrapper:?}'s argument record runs past 64 bits")
            }
        }
    }
}

impl std::error::Error for CallError {}

/// The two static index buffers `gfx_draw` uses for fans and quad lists, as the state flush
/// would send them (E2c: 378 and 3,072 16-bit indices).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticIndexBuffers {
    pub fan: IndexBufferView,
    pub quads: IndexBufferView,
}

impl StaticIndexBuffers {
    fn view(&self, buffer: StaticBuffer) -> IndexBufferView {
        match buffer {
            StaticBuffer::Fan => self.fan,
            StaticBuffer::Quads => self.quads,
        }
    }
}

/// Records engine calls onto a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallRecorder {
    statics: StaticIndexBuffers,
}

impl CallRecorder {
    pub fn new(statics: StaticIndexBuffers) -> Self {
        Self { statics }
    }

    /// Record `call` onto `list`: the steps the original runs first, through `flushes`, then
    /// the call. The outcome is the call's own push, or the stop of a call with no native path.
    ///
    /// A defect in the call (the other context's list, or arguments in the wrong form or past
    /// 64 bits) is an error first, whatever the list's state. Then [`CallError::Stopped`] means
    /// the list had stopped before this call, or one of its steps stopped it: nothing more of
    /// the call is on the list. A list that stopped before the call runs no step, and every
    /// later call on it gives the same error, as [`RecordingList::push`] does, so its caller
    /// stops recording it there.
    pub fn record(
        &self,
        call: &Call,
        flushes: &mut dyn Flushes,
        list: &mut RecordingList,
    ) -> Result<PushOutcome, CallError> {
        if let Call::Indirect { wrapper, arguments } = call {
            if arguments.form() != wrapper.form() {
                return Err(CallError::ArgumentForm(*wrapper));
            }
            if arguments.address().is_none() {
                return Err(CallError::ArgumentAddress(*wrapper));
            }
        }
        if call.class() != list.class() {
            return Err(CallError::Context {
                call: call.class(),
                list: list.class(),
            });
        }
        // Stopped before this call: the flushes would work for a list that takes nothing more.
        if let Some(path) = list.stopped_at() {
            return Err(CallError::Stopped(ListStopped { path }));
        }
        if call.class() == ContextClass::Compute {
            return Ok(list.push(Command::Stop(RecordingPath::ComputeFlushOnCompute))?);
        }

        match *call {
            Call::Draw {
                arguments,
                topology,
                index_buffer,
            } => self.draw(arguments, topology, index_buffer, flushes, list),
            Call::DrawIndexed(arguments) => {
                draw_steps(flushes, list, None)?;
                Ok(list.push(Command::DrawIndexed(arguments))?)
            }
            Call::DispatchMesh(arguments) => {
                draw_steps(flushes, list, None)?;
                Ok(list.push(Command::DispatchMesh(arguments))?)
            }
            Call::Dispatch(arguments) | Call::ComputeDispatch(arguments) => {
                dispatch_steps(flushes, list)?;
                Ok(list.push(Command::Dispatch(arguments))?)
            }
            Call::Indirect { wrapper, arguments } => {
                let arguments = arguments
                    .address()
                    .ok_or(CallError::ArgumentAddress(wrapper))?;
                let signature = wrapper.signature();
                match signature {
                    IndirectSignature::Dispatch | IndirectSignature::SinglePassDispatch => {
                        dispatch_steps(flushes, list)?
                    }
                    IndirectSignature::Draw
                    | IndirectSignature::DrawIndexed
                    | IndirectSignature::DispatchMesh => draw_steps(flushes, list, None)?,
                }
                Ok(list.push(Command::ExecuteIndirect {
                    signature,
                    arguments,
                })?)
            }
        }
    }

    fn draw(
        &self,
        arguments: DrawArguments,
        topology: u8,
        index_buffer: Option<IndexBufferView>,
        flushes: &mut dyn Flushes,
        list: &mut RecordingList,
    ) -> Result<PushOutcome, CallError> {
        let indexed = match indexed_draw(topology, arguments.vertex_count, arguments.first_vertex) {
            Ok(None) => {
                draw_steps(flushes, list, None)?;
                return Ok(list.push(Command::Draw(arguments))?);
            }
            Ok(Some(indexed)) => indexed,
            // A rectangle list, or a fan or quad list its static buffer does not cover: no
            // native path. `indexed_draw` reads no bytes, so it has no other error.
            Err(_) => return Ok(list.push(Command::Stop(RecordingPath::Draws))?),
        };
        let StaticDraw {
            buffer,
            indices,
            base_vertex,
        } = indexed;
        let fixed = self.statics.view(buffer);
        list.push(Command::SetIndexBuffer(Some(fixed)))?;
        draw_steps(flushes, list, Some(fixed))?;
        let outcome = list.push(Command::DrawIndexed(DrawIndexedArguments {
            index_count: indices,
            instance_count: arguments.instance_count,
            first_index: 0,
            // The same 32 bits: the engine passes its first vertex as the base vertex.
            base_vertex: base_vertex as i32,
            first_instance: arguments.first_instance,
        }))?;
        list.push(Command::SetIndexBuffer(index_buffer))?;
        Ok(outcome)
    }
}

/// A draw's or a mesh dispatch's steps: the callback, the state flush, the root flush and the
/// pending barriers (E2b §1).
fn draw_steps(
    flushes: &mut dyn Flushes,
    list: &mut RecordingList,
    static_index_buffer: Option<IndexBufferView>,
) -> Result<(), ListStopped> {
    flushes.callback(list)?;
    flushes.state(list, static_index_buffer)?;
    flushes.root(list)?;
    flushes.barriers(list)
}

/// A dispatch's steps on the graphics context: the callback and the compute flush (E2d §1).
fn dispatch_steps(flushes: &mut dyn Flushes, list: &mut RecordingList) -> Result<(), ListStopped> {
    flushes.callback(list)?;
    flushes.compute(list)
}
