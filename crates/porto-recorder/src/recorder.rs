//! The interface a recorder implements (piece P12, part of N6; porto#480).
//!
//! [`Recorder`] is the seam a D3D12 recorder implements: it is handed our commands, one at
//! a time, between a list's begin and end. [`RecordingList`] is the list that decides what
//! reaches the recorder: repeated state is sent once, a draw with no pipeline is not sent,
//! and a command with no native path stops the list there so it is never half native
//! (spec sections 4.4 and 4.6). Until N7, a barrier group is such a command.

use std::fmt;

use crate::commands::{Capacity, Command, CommandList, IndirectSignature};
use crate::ledger::{ContextClass, CoverageLedger, RecordingPath};

/// A recorder's refusal: a host call failed, or the recorder met something it cannot record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecorderError {
    message: String,
}

impl RecorderError {
    /// A refusal with this message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The refusal's message.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for RecorderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RecorderError {}

/// What a recorder implements. A real one turns each command into the host calls of its
/// backend; the fake one in [`crate::fake_host`] only logs them.
///
/// The list calls `begin_list` once, `record` for each command that has a native path, and
/// `end_list` at the end or best-effort after a record refusal, so a native prefix is never
/// left open. A `Split` command ends one list and begins the next. One recorder is used by
/// one recording thread at a time.
pub trait Recorder {
    /// Open the host list this recording goes into, for `class`. The host sets its descriptor
    /// heaps here, before any command: after a split, the new list's descriptor tables come
    /// right after this call.
    fn begin_list(&mut self, _class: ContextClass) -> Result<(), RecorderError> {
        Ok(())
    }

    /// Record one command. The lists it carries are borrowed for this call only.
    fn record(&mut self, command: &Command<'_>) -> Result<(), RecorderError>;

    /// Close the host list.
    fn end_list(&mut self) -> Result<(), RecorderError> {
        Ok(())
    }
}

/// What the list did with one pushed command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    /// The command is waiting for replay.
    Recorded,
    /// The same state was already the last value of its slot.
    Coalesced,
    /// A draw or dispatch arrived with no pipeline bound, so it was dropped.
    SkippedNoPipeline,
    /// The list was already replayed; push commands before replay.
    SkippedAfterReplay,
    /// The command has no native path; its list stopped here.
    Stopped(RecordingPath),
}

/// A push after the list already stopped. Nothing is added: the list stays half-native-free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListStopped {
    pub path: RecordingPath,
}

impl fmt::Display for ListStopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the list stopped at {} and takes no more commands",
            self.path
        )
    }
}

impl std::error::Error for ListStopped {}

/// What one replay did.
#[derive(Debug, Default)]
pub struct ReplayReport {
    /// Commands the recorder accepted. This does not count `Split` or `Stop`.
    pub recorded: usize,
    /// Where the list stopped: a path with no native path, the command a host refused, or
    /// `ListLifecycle` when a host list could not open or close.
    pub stopped_at: Option<RecordingPath>,
    /// The index in [`RecordingList::commands`] of the command the recorder refused.
    pub refused_at: Option<usize>,
    /// The recorder's refusal, if it refused one command.
    pub error: Option<RecorderError>,
}

/// One recording list, with the state coalescing that belongs to it.
///
/// A list belongs to one recording thread. Call [`RecordingList::reset`] to reuse a list for
/// the next frame: it clears the commands and the lists they carry and keeps their capacity,
/// so a steady frame does not grow the buffers. Call [`RecordingList::split`] where the engine
/// cuts its list: the next commands go into a new host list and send their state again. Push
/// every command before [`RecordingList::replay`], and merge this list's ledger into the
/// frame's ledger once. A list that stopped stays stopped.
#[derive(Debug)]
pub struct RecordingList {
    class: ContextClass,
    commands: CommandList,
    /// For each piece of state set so far, the index in `commands` of its last value.
    last_state: Vec<usize>,
    graphics_pipeline: bool,
    compute_pipeline: bool,
    stopped: Option<RecordingPath>,
    replayed: bool,
    ledger: CoverageLedger,
}

impl RecordingList {
    /// An empty list for `class`.
    pub fn new(class: ContextClass) -> Self {
        Self {
            class,
            commands: CommandList::new(),
            last_state: Vec::new(),
            graphics_pipeline: false,
            compute_pipeline: false,
            stopped: None,
            replayed: false,
            ledger: CoverageLedger::new(),
        }
    }

    /// The context class this list belongs to.
    pub fn class(&self) -> ContextClass {
        self.class
    }

    /// The commands waiting for replay, in order.
    pub fn commands(&self) -> &CommandList {
        &self.commands
    }

    /// The session ledger, which survives [`RecordingList::reset`].
    pub fn ledger(&self) -> &CoverageLedger {
        &self.ledger
    }

    /// Where the list stopped, if it did.
    pub fn stopped_at(&self) -> Option<RecordingPath> {
        self.stopped
    }

    /// The capacity of the command buffers, for the steady-frame test.
    pub fn command_capacity(&self) -> Capacity {
        self.commands.capacity()
    }

    /// The state map's capacity, for the steady-frame test.
    pub fn state_capacity(&self) -> usize {
        self.last_state.capacity()
    }

    /// Add one command, with a copy of the list it carries. Repeated state is dropped, a draw
    /// with no pipeline is dropped, and [`Command::Stop`] stops the list. Until N7 gives
    /// barriers a native path, [`Command::Barriers`] stops the list at
    /// [`RecordingPath::PendingBarriers`] as a `Stop` there does, and the group is not kept.
    /// Once stopped, every push is refused. Push every command before
    /// [`RecordingList::replay`]; other pushes after it are skipped, while a stop still locks
    /// the list.
    pub fn push(&mut self, command: Command<'_>) -> Result<PushOutcome, ListStopped> {
        if let Some(path) = self.stopped {
            return Err(ListStopped { path });
        }

        let command = match command {
            Command::Barriers(_) => Command::Stop(RecordingPath::PendingBarriers),
            command => command,
        };

        if let Command::Stop(path) = command {
            self.stopped = Some(path);
            self.ledger.no_native_path(path, self.class);
            if !self.replayed {
                self.commands.push(Command::Stop(path));
            }
            return Ok(PushOutcome::Stopped(path));
        }

        if self.replayed {
            return Ok(PushOutcome::SkippedAfterReplay);
        }

        if let Command::Split = command {
            self.commands.push(Command::Split);
            // The next host list starts with the state the current one has.
            for &index in &self.last_state {
                self.commands.repeat(index);
            }
            return Ok(PushOutcome::Recorded);
        }

        // A new root signature invalidates the root arguments of its side.
        let signature_side = match command {
            Command::SetRootSignature(_) => Some(true),
            Command::SetComputeRootSignature(_) => Some(false),
            _ => None,
        };
        if let Some(side) = signature_side {
            if self.last_value(&command) == Some(command) {
                return Ok(PushOutcome::Coalesced);
            }
            let commands = &self.commands;
            self.last_state.retain(|&index| {
                commands
                    .get(index)
                    .and_then(|previous| previous.root_side())
                    != Some(side)
            });
        }

        // Indirect calls use their signature's pipeline. This is assumed parity with the
        // draw wrappers pending a read of their null-PSO branch (E7).
        if needs_graphics_pipeline(&command) && !self.graphics_pipeline
            || needs_compute_pipeline(&command) && !self.compute_pipeline
        {
            self.ledger.draw_without_pipeline(self.class);
            return Ok(PushOutcome::SkippedNoPipeline);
        }

        if command.is_state() {
            let index = self.commands.len();
            match self.state_slot(&command) {
                Some(slot) => {
                    if self.commands.get(self.last_state[slot]) == Some(command) {
                        return Ok(PushOutcome::Coalesced);
                    }
                    self.last_state[slot] = index;
                }
                None => self.last_state.push(index),
            }
        }

        match command {
            Command::SetPipeline(_) => {
                self.graphics_pipeline = true;
                self.compute_pipeline = false;
            }
            Command::SetComputePipeline(_) => {
                self.compute_pipeline = true;
                self.graphics_pipeline = false;
            }
            _ => {}
        }
        self.commands.push(command);
        Ok(PushOutcome::Recorded)
    }

    /// Where in `last_state` the piece of state `command` sets is, if it was set.
    fn state_slot(&self, command: &Command<'_>) -> Option<usize> {
        self.last_state.iter().position(|&index| {
            self.commands
                .get(index)
                .is_some_and(|previous| Command::same_slot(&previous, command))
        })
    }

    /// The last value of the piece of state `command` sets, if it was set.
    fn last_value(&self, command: &Command<'_>) -> Option<Command<'_>> {
        let slot = self.state_slot(command)?;
        self.commands.get(self.last_state[slot])
    }

    /// End the current host list and start the next one. The current state is appended after
    /// the split, so the next list sends it again, root arguments and descriptor tables
    /// included: the host sets its descriptor heaps in [`Recorder::begin_list`], before them.
    /// The state goes in the order its pieces were first set, so a new root signature keeps
    /// its place before the arguments set after it. Do not end a list with a split: the tail
    /// would open a list with state and no draw.
    pub fn split(&mut self) -> Result<(), ListStopped> {
        self.push(Command::Split).map(|_| ())
    }

    /// Start a new frame: clear the commands and the coalescing memory, keep the ledger and
    /// the buffers' capacity. A list that stopped stays stopped, because the stop locks its
    /// context class for the session (spec section 4.6); use a new list for a new session.
    pub fn reset(&mut self) {
        self.commands.clear();
        self.last_state.clear();
        self.graphics_pipeline = false;
        self.compute_pipeline = false;
        self.replayed = false;
    }

    /// Write this list's encoding to an empty `out`, in order.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        self.commands.encode_into(out);
    }

    /// Replay the list into a recorder. The commands before a [`Command::Stop`] are
    /// recorded; the list ends there, and the ledger counts the gap. If the recorder
    /// refuses a command, replay stops at it, [`ReplayReport::refused_at`] is its index in
    /// [`RecordingList::commands`], the ledger counts that path as a fallback, and the list
    /// locks at that path (spec section 4.6).
    ///
    /// Push every command first. A list is replayed once; a second call does nothing and
    /// reports an error.
    pub fn replay(&mut self, recorder: &mut dyn Recorder) -> ReplayReport {
        let mut report = ReplayReport {
            stopped_at: self.stopped,
            ..ReplayReport::default()
        };
        if self.replayed {
            report.error = Some(RecorderError::new("the list was already replayed"));
            return report;
        }
        self.replayed = true;

        // A locked list with no commands has nothing to send; opening a host list would add a
        // lifecycle fallback on every later frame for a class that is already on the fallback.
        if self.stopped.is_some() && self.commands.is_empty() {
            return report;
        }

        if let Err(error) = recorder.begin_list(self.class) {
            self.ledger
                .hand_to_fallback(RecordingPath::ListLifecycle, self.class);
            lock(&mut self.stopped, &mut report, RecordingPath::ListLifecycle);
            report.error = Some(error);
            return report;
        }

        let mut open = true;
        for (index, command) in self.commands.iter().enumerate() {
            match command {
                Command::Stop(path) => {
                    report.stopped_at = Some(path);
                    break;
                }
                Command::Split => {
                    if let Err(error) = recorder.end_list() {
                        self.ledger
                            .hand_to_fallback(RecordingPath::ListLifecycle, self.class);
                        lock(&mut self.stopped, &mut report, RecordingPath::ListLifecycle);
                        report.error = Some(error);
                        open = false;
                        break;
                    }
                    if let Err(error) = recorder.begin_list(self.class) {
                        self.ledger
                            .hand_to_fallback(RecordingPath::ListLifecycle, self.class);
                        lock(&mut self.stopped, &mut report, RecordingPath::ListLifecycle);
                        report.error = Some(error);
                        open = false;
                        break;
                    }
                    self.ledger
                        .record_native(RecordingPath::ListLifecycle, self.class);
                }
                _ => match recorder.record(&command) {
                    Ok(()) => {
                        report.recorded += 1;
                        self.ledger
                            .record_native(command.path(self.class), self.class);
                    }
                    Err(error) => {
                        let path = command.path(self.class);
                        self.ledger.hand_to_fallback(path, self.class);
                        lock(&mut self.stopped, &mut report, path);
                        report.refused_at = Some(index);
                        report.error = Some(error);
                        if let Err(close) = recorder.end_list() {
                            self.ledger
                                .hand_to_fallback(RecordingPath::ListLifecycle, self.class);
                            report.error.get_or_insert(close);
                        }
                        open = false;
                        break;
                    }
                },
            }
        }

        if open && let Err(error) = recorder.end_list() {
            self.ledger
                .hand_to_fallback(RecordingPath::ListLifecycle, self.class);
            lock(&mut self.stopped, &mut report, RecordingPath::ListLifecycle);
            report.error = Some(error);
        }
        report
    }
}

/// A host error locks the list at the first path that lost it: it takes no more commands,
/// and the stop stays visible. It takes the list's `stopped` field alone, so a replay can lock
/// while it reads the commands.
fn lock(stopped: &mut Option<RecordingPath>, report: &mut ReplayReport, path: RecordingPath) {
    let first = *stopped.get_or_insert(path);
    report.stopped_at = Some(first);
}

fn needs_graphics_pipeline(command: &Command) -> bool {
    matches!(
        command,
        Command::Draw(_) | Command::DrawIndexed(_) | Command::DispatchMesh(_)
    ) || matches!(
        command,
        Command::ExecuteIndirect {
            signature: IndirectSignature::Draw
                | IndirectSignature::DrawIndexed
                | IndirectSignature::DispatchMesh,
            ..
        }
    )
}

fn needs_compute_pipeline(command: &Command) -> bool {
    matches!(command, Command::Dispatch(_))
        || matches!(
            command,
            Command::ExecuteIndirect {
                signature: IndirectSignature::Dispatch | IndirectSignature::SinglePassDispatch,
                ..
            }
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        self, Barrier, BarrierScope, DescriptorTableId, DispatchArguments, DrawArguments,
        GameAddress, GlobalBarrier, PipelineId, ResourceId, RootSignatureId, TargetView,
        VertexBufferView, Viewport,
    };
    use crate::fake_host::{Call, FakeHost};

    fn draw() -> Command<'static> {
        Command::Draw(DrawArguments {
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        })
    }

    fn viewport(x: f32) -> Command<'static> {
        Command::SetViewport(Viewport {
            x,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            min_depth: 0.0,
            max_depth: 1.0,
        })
    }

    fn view(resource: u64, subresource_lo: u32) -> TargetView {
        TargetView {
            resource: ResourceId(resource),
            subresource_lo,
            subresource_hi: 0,
            format: 0x1c,
            depth_flags: 0,
        }
    }

    fn listed(list: &RecordingList) -> Vec<Command<'_>> {
        list.commands().iter().collect()
    }

    #[test]
    fn a_list_written_and_read_back_gives_the_same_calls_in_the_same_order() {
        let colours = [view(1, 0), view(2, 0)];
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(7))).unwrap();
        list.push(viewport(0.0)).unwrap();
        list.push(Command::SetRenderTargets {
            colours: &colours,
            depth: Some(view(3, 0)),
        })
        .unwrap();
        list.push(draw()).unwrap();
        list.push(Command::SetPipeline(PipelineId(8))).unwrap();
        list.push(Command::DrawIndexed(
            crate::commands::DrawIndexedArguments {
                index_count: 36,
                instance_count: 1,
                first_index: 0,
                base_vertex: 0,
                first_instance: 0,
            },
        ))
        .unwrap();
        list.push(Command::Split).unwrap();
        list.push(Command::SetPipeline(PipelineId(7))).unwrap();
        list.push(draw()).unwrap();

        let encoded = commands::encode(&listed(&list));
        let decoded = commands::decode(&encoded).unwrap();
        assert_eq!(&decoded, list.commands());

        let mut original_host = FakeHost::new();
        list.replay(&mut original_host);

        let mut read_back = RecordingList::new(ContextClass::Graphics);
        for command in decoded.iter() {
            read_back.push(command).unwrap();
        }
        let mut read_back_host = FakeHost::new();
        read_back.replay(&mut read_back_host);

        assert!(original_host.calls().eq(read_back_host.calls()));
        assert_eq!(
            original_host.commands().collect::<Vec<_>>(),
            read_back_host.commands().collect::<Vec<_>>()
        );
    }

    #[test]
    fn repeated_state_is_sent_once_and_again_after_a_split() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(viewport(0.0)).unwrap();
        list.push(viewport(0.0)).unwrap();
        assert_eq!(
            list.push(Command::SetPipeline(PipelineId(1))),
            Ok(PushOutcome::Coalesced)
        );
        assert_eq!(
            listed(&list),
            [Command::SetPipeline(PipelineId(1)), viewport(0.0)]
        );

        list.split().unwrap();
        assert_eq!(
            list.push(Command::SetPipeline(PipelineId(1))),
            Ok(PushOutcome::Coalesced)
        );
        assert_eq!(
            listed(&list),
            [
                Command::SetPipeline(PipelineId(1)),
                viewport(0.0),
                Command::Split,
                Command::SetPipeline(PipelineId(1)),
                viewport(0.0),
            ]
        );
    }

    #[test]
    fn targets_that_differ_only_by_their_subresources_are_two_commands() {
        let level_0 = view(3, 0);
        let level_2 = view(3, 2);
        let layer_1 = TargetView {
            subresource_hi: 1,
            ..level_0
        };
        let targets = |colour: TargetView| Command::SetRenderTargets {
            colours: &[],
            depth: Some(colour),
        };
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        for target in [level_0, level_2, layer_1] {
            let colours = [target];
            let colour_targets = Command::SetRenderTargets {
                colours: &colours,
                depth: None,
            };
            assert_eq!(list.push(colour_targets), Ok(PushOutcome::Recorded));
            assert_eq!(list.push(draw()), Ok(PushOutcome::Recorded));
            assert_eq!(list.push(colour_targets), Ok(PushOutcome::Coalesced));
        }
        for target in [level_0, level_2, layer_1] {
            assert_eq!(list.push(targets(target)), Ok(PushOutcome::Recorded));
            assert_eq!(list.push(draw()), Ok(PushOutcome::Recorded));
            assert_eq!(list.push(targets(target)), Ok(PushOutcome::Coalesced));
        }

        let mut host = FakeHost::new();
        list.replay(&mut host);
        let sent: Vec<_> = host
            .commands()
            .filter_map(|command| match command {
                Command::SetRenderTargets {
                    colours: [colour],
                    depth: None,
                } => Some(*colour),
                Command::SetRenderTargets {
                    colours: [],
                    depth: Some(depth),
                } => Some(depth),
                _ => None,
            })
            .collect();
        assert_eq!(sent, [level_0, level_2, layer_1, level_0, level_2, layer_1]);
    }

    #[test]
    fn lists_coalesce_by_what_they_hold_not_by_where_it_lives() {
        let first = [1, 2, 3];
        let same = [1, 2, 3];
        let other = [1, 2, 4];
        let vertex = |stride| {
            [VertexBufferView {
                address: GameAddress(0x1000),
                size: 0x100,
                stride,
            }]
        };
        let (vertex_16, vertex_16_again, vertex_32) = (vertex(16), vertex(16), vertex(32));
        fn constants(values: &[u32]) -> Command<'_> {
            Command::SetRootConstants { slot: 0, values }
        }
        let mut list = RecordingList::new(ContextClass::Graphics);
        assert_eq!(list.push(constants(&first)), Ok(PushOutcome::Recorded));
        assert_eq!(list.push(constants(&same)), Ok(PushOutcome::Coalesced));
        assert_eq!(list.push(constants(&other)), Ok(PushOutcome::Recorded));
        assert_eq!(
            list.push(Command::SetVertexBuffers(&vertex_16)),
            Ok(PushOutcome::Recorded)
        );
        assert_eq!(
            list.push(Command::SetVertexBuffers(&vertex_16_again)),
            Ok(PushOutcome::Coalesced)
        );
        assert_eq!(
            list.push(Command::SetVertexBuffers(&vertex_32)),
            Ok(PushOutcome::Recorded)
        );
        assert_eq!(
            listed(&list),
            [
                constants(&first),
                constants(&other),
                Command::SetVertexBuffers(&vertex_16),
                Command::SetVertexBuffers(&vertex_32),
            ]
        );
    }

    #[test]
    fn slotted_state_coalesces_per_slot() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        let slot_zero = Command::SetDescriptorTable {
            slot: 0,
            table: DescriptorTableId(1),
        };
        let slot_one = Command::SetDescriptorTable {
            slot: 1,
            table: DescriptorTableId(2),
        };
        list.push(slot_zero).unwrap();
        list.push(slot_one).unwrap();
        assert_eq!(list.push(slot_zero), Ok(PushOutcome::Coalesced));
        assert_eq!(listed(&list), [slot_zero, slot_one]);
    }

    #[test]
    fn graphics_and_compute_slots_do_not_coalesce_each_other() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        let graphics = Command::SetDescriptorTable {
            slot: 1,
            table: DescriptorTableId(1),
        };
        let compute = Command::SetComputeDescriptorTable {
            slot: 1,
            table: DescriptorTableId(2),
        };
        list.push(graphics).unwrap();
        assert_eq!(list.push(compute), Ok(PushOutcome::Recorded));
        assert_eq!(listed(&list), [graphics, compute]);
    }

    #[test]
    fn root_constant_buffers_coalesce_per_slot_and_side() {
        let buffer = |slot| Command::SetRootConstantBuffer {
            slot,
            address: GameAddress(0x2000),
        };
        let compute = Command::SetComputeRootConstantBuffer {
            slot: 1,
            address: GameAddress(0x2000),
        };
        let mut list = RecordingList::new(ContextClass::Graphics);
        assert_eq!(list.push(buffer(1)), Ok(PushOutcome::Recorded));
        assert_eq!(list.push(buffer(1)), Ok(PushOutcome::Coalesced));
        assert_eq!(list.push(buffer(2)), Ok(PushOutcome::Recorded));
        assert_eq!(list.push(compute), Ok(PushOutcome::Recorded));
        assert_eq!(list.push(compute), Ok(PushOutcome::Coalesced));
        assert_eq!(
            list.push(Command::SetRootConstantBuffer {
                slot: 1,
                address: GameAddress(0x3000),
            }),
            Ok(PushOutcome::Recorded)
        );

        list.push(Command::SetRootSignature(RootSignatureId(1)))
            .unwrap();
        assert_eq!(list.push(buffer(2)), Ok(PushOutcome::Recorded));
        assert_eq!(list.push(compute), Ok(PushOutcome::Coalesced));
        assert_eq!(
            buffer(1).path(ContextClass::Graphics),
            RecordingPath::GraphicsRootFlush
        );
        assert_eq!(
            compute.path(ContextClass::Compute),
            RecordingPath::ComputeFlushOnCompute
        );
    }

    #[test]
    fn a_compute_pipeline_replaces_the_graphics_one() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(Command::SetComputePipeline(PipelineId(5)))
            .unwrap();
        list.push(Command::Dispatch(DispatchArguments { x: 1, y: 1, z: 1 }))
            .unwrap();
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(draw()).unwrap();
        assert_eq!(
            listed(&list),
            [
                Command::SetPipeline(PipelineId(1)),
                Command::SetComputePipeline(PipelineId(5)),
                Command::Dispatch(DispatchArguments { x: 1, y: 1, z: 1 }),
                Command::SetPipeline(PipelineId(1)),
                draw(),
            ]
        );
    }

    #[test]
    fn a_new_root_signature_forgets_that_sides_root_arguments() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        let first = Command::SetRootSignature(RootSignatureId(1));
        let root = Command::SetRootConstants {
            slot: 0,
            values: &[1],
        };
        let second = Command::SetRootSignature(RootSignatureId(2));
        list.push(first).unwrap();
        list.push(root).unwrap();
        list.push(second).unwrap();
        list.push(root).unwrap();
        assert_eq!(listed(&list), [first, root, second, root]);
    }

    #[test]
    fn a_changed_state_is_sent_even_when_another_state_came_between() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(viewport(0.0)).unwrap();
        list.push(Command::SetPipeline(PipelineId(2))).unwrap();
        assert_eq!(
            listed(&list),
            [
                Command::SetPipeline(PipelineId(1)),
                viewport(0.0),
                Command::SetPipeline(PipelineId(2)),
            ]
        );
    }

    #[test]
    fn no_pipeline_no_draw() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        assert_eq!(list.push(draw()), Ok(PushOutcome::SkippedNoPipeline));
        assert!(list.commands().is_empty());
        assert_eq!(list.ledger().skipped_draws(ContextClass::Graphics), 1);

        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        assert_eq!(list.push(draw()), Ok(PushOutcome::Recorded));
        assert_eq!(list.ledger().skipped_draws(ContextClass::Graphics), 1);
    }

    #[test]
    fn a_split_keeps_the_pipeline_and_the_state() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.split().unwrap();
        assert_eq!(list.push(draw()), Ok(PushOutcome::Recorded));
        assert_eq!(
            listed(&list),
            [
                Command::SetPipeline(PipelineId(1)),
                Command::Split,
                Command::SetPipeline(PipelineId(1)),
                draw(),
            ]
        );
    }

    #[test]
    fn a_split_sends_the_lists_of_the_state_again() {
        let colours = [view(1, 0), view(2, 0), view(3, 0)];
        let values = [9, 8, 7];
        let targets = Command::SetRenderTargets {
            colours: &colours,
            depth: None,
        };
        let constants = Command::SetRootConstants {
            slot: 1,
            values: &values,
        };
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(targets).unwrap();
        list.push(constants).unwrap();
        let capacity = list.command_capacity();
        list.split().unwrap();
        assert_eq!(
            listed(&list),
            [targets, constants, Command::Split, targets, constants]
        );
        assert_eq!(list.command_capacity().views, capacity.views);
        assert_eq!(list.command_capacity().values, capacity.values);
        assert_eq!(list.push(targets), Ok(PushOutcome::Coalesced));
    }

    #[test]
    fn a_split_sends_a_new_root_signature_before_its_arguments() {
        let table = |id| Command::SetDescriptorTable {
            slot: 0,
            table: DescriptorTableId(id),
        };
        let mut list = RecordingList::new(ContextClass::Graphics);
        for command in [
            Command::SetRootSignature(RootSignatureId(1)),
            table(10),
            Command::SetPipeline(PipelineId(1)),
            Command::SetRootSignature(RootSignatureId(2)),
            table(20),
        ] {
            list.push(command).unwrap();
        }
        list.split().unwrap();
        let listed = listed(&list);
        let split = listed.iter().position(|c| *c == Command::Split).unwrap();
        assert_eq!(
            listed[split + 1..],
            [
                Command::SetRootSignature(RootSignatureId(2)),
                Command::SetPipeline(PipelineId(1)),
                table(20),
            ]
        );
    }

    #[test]
    fn a_command_with_no_native_path_stops_the_list_and_the_ledger_counts_it() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(Command::ClearRenderTarget {
            target: view(2, 0),
            colour: [0.0, 0.0, 0.0, 1.0],
        })
        .unwrap();
        assert_eq!(
            list.push(Command::Stop(RecordingPath::PendingBarriers)),
            Ok(PushOutcome::Stopped(RecordingPath::PendingBarriers))
        );
        assert_eq!(
            list.push(draw()),
            Err(ListStopped {
                path: RecordingPath::PendingBarriers
            })
        );
        assert_eq!(list.stopped_at(), Some(RecordingPath::PendingBarriers));
        assert_eq!(list.commands().len(), 3);

        let counts = list
            .ledger()
            .counts(RecordingPath::PendingBarriers, ContextClass::Graphics);
        assert_eq!(counts.fallback, 1);
        assert_eq!(counts.no_native_path, 1);

        let mut host = FakeHost::new();
        let report = list.replay(&mut host);
        assert_eq!(report.recorded, 2);
        assert_eq!(report.stopped_at, Some(RecordingPath::PendingBarriers));
        assert!(report.error.is_none());
        assert!(!host.calls().any(|call| matches!(
            call,
            Call::Command(Command::Stop(_)) | Call::Command(Command::Draw(_))
        )));
        assert_eq!(
            list.ledger()
                .counts(RecordingPath::Draws, ContextClass::Graphics),
            Default::default()
        );

        list.reset();
        assert_eq!(
            list.push(draw()),
            Err(ListStopped {
                path: RecordingPath::PendingBarriers
            })
        );
        let mut host = FakeHost::new();
        let report = list.replay(&mut host);
        assert_eq!(report.stopped_at, Some(RecordingPath::PendingBarriers));
        assert_eq!(report.recorded, 0);
        assert_eq!(host.calls().len(), 0, "a locked list opens no host list");
    }

    #[test]
    fn a_barrier_group_stops_the_list_until_n7() {
        let scope = BarrierScope { sync: 1, access: 0 };
        let group = [Barrier::Global(GlobalBarrier {
            before: scope,
            after: scope,
        })];
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(draw()).unwrap();
        assert_eq!(
            list.push(Command::Barriers(&group)),
            Ok(PushOutcome::Stopped(RecordingPath::PendingBarriers))
        );
        assert_eq!(list.stopped_at(), Some(RecordingPath::PendingBarriers));
        assert_eq!(
            listed(&list).last(),
            Some(&Command::Stop(RecordingPath::PendingBarriers))
        );
        assert_eq!(list.command_capacity().barriers, 0, "the group is not kept");
        assert_eq!(
            list.ledger()
                .counts(RecordingPath::PendingBarriers, ContextClass::Graphics)
                .no_native_path,
            1
        );

        let mut host = FakeHost::new();
        let report = list.replay(&mut host);
        assert_eq!(report.recorded, 2);
        assert_eq!(report.stopped_at, Some(RecordingPath::PendingBarriers));
        assert!(
            !host
                .commands()
                .any(|command| matches!(command, Command::Barriers(_)))
        );
    }

    #[test]
    fn a_recorder_refusal_stops_the_replay_and_is_counted_as_a_fallback() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(draw()).unwrap();

        let mut host = FakeHost::failing_at(1);
        let report = list.replay(&mut host);
        assert_eq!(report.recorded, 1);
        assert_eq!(report.refused_at, Some(1));
        assert_eq!(report.stopped_at, Some(RecordingPath::Draws));
        assert_eq!(list.stopped_at(), Some(RecordingPath::Draws));
        assert_eq!(
            report.error,
            Some(RecorderError::new("the fake host refused the call"))
        );
        assert_eq!(
            list.ledger()
                .counts(RecordingPath::Draws, ContextClass::Graphics),
            crate::ledger::Counts {
                native: 0,
                fallback: 1,
                no_native_path: 0
            }
        );
        assert_eq!(host.calls().last(), Some(Call::EndList));

        list.reset();
        assert_eq!(
            list.push(draw()),
            Err(ListStopped {
                path: RecordingPath::Draws
            })
        );
        let mut host = FakeHost::new();
        let report = list.replay(&mut host);
        assert_eq!(report.stopped_at, Some(RecordingPath::Draws));
        assert_eq!(host.calls().len(), 0);
    }

    #[test]
    fn a_refusal_reports_the_command_index_not_the_recorded_count() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.split().unwrap();
        list.push(draw()).unwrap();

        let mut host = FakeHost::failing_at(2);
        let report = list.replay(&mut host);
        assert_eq!(report.recorded, 2);
        assert_eq!(report.refused_at, Some(3));
        assert_eq!(list.commands().get(3), Some(draw()));
    }

    #[test]
    fn the_first_stop_is_the_one_the_list_keeps() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(draw()).unwrap();
        list.push(Command::Stop(RecordingPath::PendingBarriers))
            .unwrap();

        let mut host = FakeHost::failing_at(1);
        let report = list.replay(&mut host);
        assert_eq!(report.refused_at, Some(1));
        assert_eq!(report.stopped_at, Some(RecordingPath::PendingBarriers));
        assert_eq!(list.stopped_at(), Some(RecordingPath::PendingBarriers));
    }

    #[test]
    fn a_refused_record_closes_the_list_best_effort() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        list.push(draw()).unwrap();
        let mut host = FakeHost::failing_at_and_end(1);
        let report = list.replay(&mut host);
        assert_eq!(
            report.error,
            Some(RecorderError::new("the fake host refused the call"))
        );
        assert_eq!(
            list.ledger()
                .counts(RecordingPath::ListLifecycle, ContextClass::Graphics)
                .fallback,
            1
        );
        assert!(!host.calls().any(|call| matches!(call, Call::EndList)));
    }

    #[test]
    fn a_dispatch_needs_a_compute_pipeline_but_a_draw_does_not() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        assert_eq!(
            list.push(Command::Dispatch(DispatchArguments { x: 1, y: 1, z: 1 })),
            Ok(PushOutcome::SkippedNoPipeline)
        );
        list.push(Command::SetComputePipeline(PipelineId(3)))
            .unwrap();
        assert_eq!(
            list.push(Command::Dispatch(DispatchArguments { x: 1, y: 1, z: 1 })),
            Ok(PushOutcome::Recorded)
        );
        assert_eq!(list.push(draw()), Ok(PushOutcome::SkippedNoPipeline));
    }

    #[test]
    fn indirect_calls_need_the_pipeline_of_their_signature() {
        use crate::commands::IndirectSignature;

        let mut list = RecordingList::new(ContextClass::Graphics);
        assert_eq!(
            list.push(Command::ExecuteIndirect {
                signature: IndirectSignature::DrawIndexed,
                arguments: GameAddress(0x1000),
            }),
            Ok(PushOutcome::SkippedNoPipeline)
        );
        list.push(Command::SetComputePipeline(PipelineId(3)))
            .unwrap();
        assert_eq!(
            list.push(Command::ExecuteIndirect {
                signature: IndirectSignature::Dispatch,
                arguments: GameAddress(0x1000),
            }),
            Ok(PushOutcome::Recorded)
        );
        assert_eq!(
            list.push(Command::ExecuteIndirect {
                signature: IndirectSignature::Draw,
                arguments: GameAddress(0x1000),
            }),
            Ok(PushOutcome::SkippedNoPipeline)
        );
        list.push(Command::SetPipeline(PipelineId(4))).unwrap();
        assert_eq!(
            list.push(Command::ExecuteIndirect {
                signature: IndirectSignature::Draw,
                arguments: GameAddress(0x1000),
            }),
            Ok(PushOutcome::Recorded)
        );
    }

    /// Everything a steady frame could grow: the list's buffers and state map, the host's log
    /// and command buffers, and the encoded bytes.
    #[derive(Debug, PartialEq, Eq)]
    struct Capacities {
        list: Capacity,
        state: usize,
        host_calls: usize,
        host: Capacity,
        bytes: usize,
    }

    fn capacities(list: &RecordingList, host: &FakeHost, bytes: usize) -> Capacities {
        Capacities {
            list: list.command_capacity(),
            state: list.state_capacity(),
            host_calls: host.call_capacity(),
            host: host.command_capacity(),
            bytes,
        }
    }

    #[test]
    fn buffers_stop_growing_after_the_first_frame() {
        /// One frame built from arrays on the stack: the commands that carry a list borrow
        /// them, so building a command allocates nothing.
        fn push_frame(
            frame: u32,
            list: &mut RecordingList,
            host: &mut FakeHost,
            encoded: &mut Vec<u8>,
        ) {
            let colours = [view(1, frame % 3), view(2, 0)];
            let vertex_buffers = [VertexBufferView {
                address: GameAddress(0x1000),
                size: 0x100,
                stride: 16,
            }; 4];
            let constants = [frame, 1, 2, 3];
            list.push(Command::SetPipeline(PipelineId(1))).unwrap();
            list.push(Command::SetRenderTargets {
                colours: &colours,
                depth: Some(view(3, 0)),
            })
            .unwrap();
            list.push(Command::SetVertexBuffers(&vertex_buffers))
                .unwrap();
            list.push(Command::SetRootConstants {
                slot: 0,
                values: &constants,
            })
            .unwrap();
            list.push(viewport(0.0)).unwrap();
            list.push(Command::SetBlendFactor([0.0, 0.0, 0.0, 1.0]))
                .unwrap();
            list.push(draw()).unwrap();
            list.push(Command::SetRenderTargets {
                colours: &colours[..1],
                depth: None,
            })
            .unwrap();
            list.push(Command::ClearRenderTarget {
                target: colours[0],
                colour: [0.0; 4],
            })
            .unwrap();
            list.push(draw()).unwrap();
            list.split().unwrap();
            list.push(Command::SetPipeline(PipelineId(1))).unwrap();
            list.push(draw()).unwrap();
            encoded.clear();
            list.encode_into(encoded);
            host.clear();
            list.replay(host);
        }

        let mut list = RecordingList::new(ContextClass::Graphics);
        let mut host = FakeHost::new();
        let mut encoded = Vec::new();
        push_frame(0, &mut list, &mut host, &mut encoded);
        let first = capacities(&list, &host, encoded.capacity());
        assert!(first.list.views > 0 && first.list.vertex_buffers > 0 && first.list.values > 0);
        assert!(first.host.views > 0 && first.host.vertex_buffers > 0 && first.host.values > 0);
        assert!(first.state > 0 && first.host_calls > 0 && first.bytes > 0);

        for frame in 1..64 {
            list.reset();
            assert_eq!(
                list.command_capacity(),
                first.list,
                "reset kept the commands"
            );
            assert_eq!(list.state_capacity(), first.state, "reset kept the state");
            push_frame(frame, &mut list, &mut host, &mut encoded);
            assert_eq!(
                capacities(&list, &host, encoded.capacity()),
                first,
                "frame {frame}"
            );
        }
    }

    #[test]
    fn replay_tells_the_recorder_the_context_class() {
        let mut list = RecordingList::new(ContextClass::Compute);
        list.push(Command::SetComputePipeline(PipelineId(1)))
            .unwrap();
        let mut host = FakeHost::new();
        list.replay(&mut host);
        assert_eq!(
            host.calls().next(),
            Some(Call::BeginList(ContextClass::Compute))
        );
    }

    #[test]
    fn a_list_replays_once() {
        let mut list = RecordingList::new(ContextClass::Graphics);
        list.push(Command::SetPipeline(PipelineId(1))).unwrap();
        let mut host = FakeHost::new();
        assert!(list.replay(&mut host).error.is_none());
        let second = list.replay(&mut host);
        assert_eq!(second.recorded, 0);
        assert!(second.error.is_some());
        assert_eq!(list.push(draw()), Ok(PushOutcome::SkippedAfterReplay));
        assert_eq!(list.commands().len(), 1);

        assert_eq!(
            list.push(Command::Stop(RecordingPath::PendingBarriers)),
            Ok(PushOutcome::Stopped(RecordingPath::PendingBarriers))
        );
        assert_eq!(list.commands().len(), 1);
        list.reset();
        assert_eq!(
            list.push(draw()),
            Err(ListStopped {
                path: RecordingPath::PendingBarriers
            })
        );
    }
}
