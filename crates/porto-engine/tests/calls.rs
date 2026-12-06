//! P41's acceptance tests: the engine's calls as our commands, in the original's order.

use porto_engine::calls::{
    ArgumentBuffer, ArgumentForm, Arguments, Call, CallError, CallRecorder, Flushes,
    StaticIndexBuffers, Wrapper,
};
use porto_recorder::commands::{
    Command, DispatchArguments, DrawArguments, DrawIndexedArguments, GameAddress, IndexBufferView,
    IndexFormat, IndirectSignature, PipelineId,
};
use porto_recorder::fake_host::{Call as HostCall, FakeHost};
use porto_recorder::ledger::{ContextClass, RecordingPath};
use porto_recorder::recorder::{ListStopped, PushOutcome, RecordingList};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Callback,
    State(Option<IndexBufferView>),
    Root,
    Barriers,
    Compute,
}

/// Flushes that log each step with the list's length when it ran. The state flush sends the
/// context's index buffer when `resend_index_buffer` is set, or the static one it is given,
/// and binds a pipeline when `pipeline` is set; the compute flush binds a compute pipeline.
/// `stop_at` makes one step stop the list.
struct Logged {
    steps: Vec<(Step, usize)>,
    context_index_buffer: Option<IndexBufferView>,
    resend_index_buffer: bool,
    pipeline: bool,
    stop_at: Option<Step>,
}

impl Logged {
    fn new() -> Self {
        Self {
            steps: Vec::new(),
            context_index_buffer: None,
            resend_index_buffer: false,
            pipeline: true,
            stop_at: None,
        }
    }

    fn step(&mut self, step: Step, list: &mut RecordingList) -> Result<(), ListStopped> {
        self.steps.push((step, list.commands().len()));
        if self.stop_at == Some(step) {
            let path = RecordingPath::PendingBarriers;
            list.push(Command::Stop(path))?;
            return Err(ListStopped { path });
        }
        Ok(())
    }

    fn kinds(&self) -> Vec<Step> {
        self.steps.iter().map(|&(step, _)| step).collect()
    }
}

impl Flushes for Logged {
    fn callback(&mut self, list: &mut RecordingList) -> Result<(), ListStopped> {
        self.step(Step::Callback, list)
    }

    fn state(
        &mut self,
        list: &mut RecordingList,
        static_index_buffer: Option<IndexBufferView>,
    ) -> Result<(), ListStopped> {
        self.step(Step::State(static_index_buffer), list)?;
        if self.pipeline {
            list.push(Command::SetPipeline(PipelineId(1)))?;
        }
        if self.resend_index_buffer {
            let bound = static_index_buffer.or(self.context_index_buffer);
            list.push(Command::SetIndexBuffer(bound))?;
        }
        Ok(())
    }

    fn root(&mut self, list: &mut RecordingList) -> Result<(), ListStopped> {
        self.step(Step::Root, list)
    }

    fn barriers(&mut self, list: &mut RecordingList) -> Result<(), ListStopped> {
        self.step(Step::Barriers, list)
    }

    fn compute(&mut self, list: &mut RecordingList) -> Result<(), ListStopped> {
        self.step(Step::Compute, list)?;
        if self.pipeline {
            list.push(Command::SetComputePipeline(PipelineId(2)))?;
        }
        Ok(())
    }
}

/// A small SplitMix64, seeded, for the random places.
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
}

fn index_buffer(address: u64, size: u64, format: IndexFormat) -> IndexBufferView {
    IndexBufferView {
        address: GameAddress(address),
        size,
        format,
    }
}

fn statics() -> StaticIndexBuffers {
    StaticIndexBuffers {
        fan: index_buffer(0x7_0000, 378 * 2, IndexFormat::U16),
        quads: index_buffer(0x8_0000, 3072 * 2, IndexFormat::U16),
    }
}

fn recorder() -> CallRecorder {
    CallRecorder::new(statics())
}

fn listed(list: &RecordingList) -> Vec<Command<'_>> {
    list.commands().iter().collect()
}

fn draw(
    topology: u8,
    vertex_count: u32,
    first_vertex: u32,
    previous: Option<IndexBufferView>,
) -> Call {
    Call::Draw {
        arguments: DrawArguments {
            vertex_count,
            instance_count: 2,
            first_vertex,
            first_instance: 1,
        },
        topology,
        index_buffer: previous,
    }
}

fn indexed(index_count: u32) -> Call {
    Call::DrawIndexed(DrawIndexedArguments {
        index_count,
        instance_count: 1,
        first_index: 0,
        base_vertex: 0,
        first_instance: 0,
    })
}

const GROUPS: DispatchArguments = DispatchArguments { x: 4, y: 2, z: 1 };

/// The arguments a wrapper takes, for the place `address`.
fn arguments_at(wrapper: Wrapper, address: u64) -> Arguments {
    match wrapper.form() {
        ArgumentForm::Object => Arguments::Object {
            buffer: ArgumentBuffer {
                address: GameAddress(address - 0x30),
                base_offset: 0x10,
            },
            offset: 0x20,
        },
        ArgumentForm::Address => Arguments::Address(GameAddress(address)),
    }
}

#[test]
fn each_wrapper_runs_its_signature_from_e7() {
    use ArgumentForm::{Address, Object};
    use ContextClass::{Compute, Graphics};
    use IndirectSignature as S;
    // E7's table, written out by hand.
    let table = [
        (Wrapper::ExecuteIndirect, S::Dispatch, Graphics, Object),
        (Wrapper::V2, S::SinglePassDispatch, Compute, Object),
        (Wrapper::V3, S::Dispatch, Graphics, Address),
        (Wrapper::V4, S::SinglePassDispatch, Compute, Address),
        (Wrapper::V5, S::Draw, Graphics, Object),
        (Wrapper::V6, S::Draw, Graphics, Address),
        (Wrapper::V7, S::DrawIndexed, Graphics, Object),
        (Wrapper::V8, S::DrawIndexed, Graphics, Address),
        (Wrapper::V9, S::DispatchMesh, Graphics, Object),
        (Wrapper::V10, S::DispatchMesh, Graphics, Address),
    ];
    assert_eq!(table.map(|row| row.0), Wrapper::ALL);
    for (wrapper, signature, class, form) in table {
        assert_eq!(
            (wrapper.signature(), wrapper.class(), wrapper.form()),
            (signature, class, form),
            "{wrapper:?}"
        );
        let mut list = RecordingList::new(class);
        let mut flushes = Logged::new();
        let call = Call::Indirect {
            wrapper,
            arguments: arguments_at(wrapper, 0x1_0000),
        };
        let outcome = recorder().record(&call, &mut flushes, &mut list);
        match class {
            Graphics => {
                assert_eq!(outcome, Ok(PushOutcome::Recorded), "{wrapper:?}");
                assert_eq!(
                    listed(&list).last(),
                    Some(&Command::ExecuteIndirect {
                        signature,
                        arguments: GameAddress(0x1_0000),
                    }),
                    "{wrapper:?}"
                );
            }
            Compute => {
                // The two on the compute context stop the list, and run nothing.
                let stop = RecordingPath::ComputeFlushOnCompute;
                assert_eq!(outcome, Ok(PushOutcome::Stopped(stop)), "{wrapper:?}");
                assert_eq!(listed(&list), [Command::Stop(stop)], "{wrapper:?}");
                assert!(flushes.steps.is_empty(), "{wrapper:?}");
            }
        }
    }
}

#[test]
fn the_compute_context_s_dispatch_stops_the_list() {
    let mut list = RecordingList::new(ContextClass::Compute);
    let mut flushes = Logged::new();
    let stop = RecordingPath::ComputeFlushOnCompute;
    let outcome = recorder().record(&Call::ComputeDispatch(GROUPS), &mut flushes, &mut list);
    assert_eq!(outcome, Ok(PushOutcome::Stopped(stop)));
    assert_eq!(listed(&list), [Command::Stop(stop)]);
    assert!(flushes.steps.is_empty());
}

#[test]
fn an_object_and_an_address_give_the_same_command_for_the_same_place() {
    let pairs = [
        (Wrapper::ExecuteIndirect, Wrapper::V3),
        (Wrapper::V5, Wrapper::V6),
        (Wrapper::V7, Wrapper::V8),
        (Wrapper::V9, Wrapper::V10),
    ];
    let mut rng = Rng(0x0041_ca11_2026_1205);
    for _ in 0..1_000 {
        let place = rng.next();
        // Split the place into an object's address, its base offset and the caller's offset.
        let offset = rng.below(place.min(1 << 20) + 1);
        let base_offset = rng.below(1 << 16).min(place - offset);
        let address = place - offset - base_offset;
        let object = Arguments::Object {
            buffer: ArgumentBuffer {
                address: GameAddress(address),
                base_offset,
            },
            offset,
        };
        for (by_object, by_address) in pairs {
            let mut first = RecordingList::new(ContextClass::Graphics);
            let mut second = RecordingList::new(ContextClass::Graphics);
            let calls = [
                Call::Indirect {
                    wrapper: by_object,
                    arguments: object,
                },
                Call::Indirect {
                    wrapper: by_address,
                    arguments: Arguments::Address(GameAddress(place)),
                },
            ];
            recorder()
                .record(&calls[0], &mut Logged::new(), &mut first)
                .unwrap();
            recorder()
                .record(&calls[1], &mut Logged::new(), &mut second)
                .unwrap();
            assert_eq!(
                listed(&first),
                listed(&second),
                "{by_object:?} at {place:#x}"
            );
        }
    }
}

#[test]
fn an_argument_record_past_64_bits_is_an_error() {
    let mut list = RecordingList::new(ContextClass::Graphics);
    let mut flushes = Logged::new();
    let call = Call::Indirect {
        wrapper: Wrapper::V5,
        arguments: Arguments::Object {
            buffer: ArgumentBuffer {
                address: GameAddress(u64::MAX - 0x10),
                base_offset: 0x10,
            },
            offset: 1,
        },
    };
    assert_eq!(
        recorder().record(&call, &mut flushes, &mut list),
        Err(CallError::ArgumentAddress(Wrapper::V5))
    );
    assert!(list.commands().is_empty());
    assert!(flushes.steps.is_empty());
}

#[test]
fn arguments_in_the_other_form_or_a_list_of_the_other_context_are_errors() {
    let mut list = RecordingList::new(ContextClass::Graphics);
    let mut flushes = Logged::new();
    let wrong_form = Call::Indirect {
        wrapper: Wrapper::V6,
        arguments: arguments_at(Wrapper::V5, 0x1_0000),
    };
    assert_eq!(
        recorder().record(&wrong_form, &mut flushes, &mut list),
        Err(CallError::ArgumentForm(Wrapper::V6))
    );
    let on_compute = Call::Indirect {
        wrapper: Wrapper::V2,
        arguments: arguments_at(Wrapper::V2, 0x1_0000),
    };
    assert_eq!(
        recorder().record(&on_compute, &mut flushes, &mut list),
        Err(CallError::Context {
            call: ContextClass::Compute,
            list: ContextClass::Graphics,
        })
    );
    let mut compute = RecordingList::new(ContextClass::Compute);
    assert_eq!(
        recorder().record(&indexed(3), &mut flushes, &mut compute),
        Err(CallError::Context {
            call: ContextClass::Graphics,
            list: ContextClass::Compute,
        })
    );
    assert!(list.commands().is_empty() && compute.commands().is_empty());
    assert!(flushes.steps.is_empty());
}

#[test]
fn fans_and_quads_use_the_static_index_buffer_then_put_the_old_one_back() {
    let previous = index_buffer(0x5_0000, 0x600, IndexFormat::U32);
    // A fan of 5 vertices takes 3 × 5 − 6 indices; a quad list of 8, 6 × 8 / 4 (E2c).
    for (topology, vertices, indices, fixed) in
        [(6, 5, 9, statics().fan), (0x13, 8, 12, statics().quads)]
    {
        for bound in [Some(previous), None] {
            let mut list = RecordingList::new(ContextClass::Graphics);
            let mut flushes = Logged::new();
            let outcome = recorder().record(
                &draw(topology, vertices, 40, bound),
                &mut flushes,
                &mut list,
            );
            assert_eq!(outcome, Ok(PushOutcome::Recorded));
            assert_eq!(
                listed(&list),
                [
                    Command::SetIndexBuffer(Some(fixed)),
                    Command::SetPipeline(PipelineId(1)),
                    Command::DrawIndexed(DrawIndexedArguments {
                        index_count: indices,
                        instance_count: 2,
                        first_index: 0,
                        base_vertex: 40,
                        first_instance: 1,
                    }),
                    Command::SetIndexBuffer(bound),
                ],
                "topology {topology:#x}, bound {bound:?}"
            );
            // The static buffer is on the list before the state flush, which is told so.
            assert_eq!(flushes.steps[1], (Step::State(Some(fixed)), 1));
        }
    }
}

#[test]
fn an_indexed_draw_right_after_a_fan_uses_the_previous_index_buffer() {
    let previous = index_buffer(0x5_0000, 0x600, IndexFormat::U32);
    // With a state flush that sends the context's index buffer again, and with one that does
    // not (bit 24 clear): the draw after the fan gets the previous buffer either way.
    for resend in [true, false] {
        let mut list = RecordingList::new(ContextClass::Graphics);
        let mut flushes = Logged::new();
        flushes.context_index_buffer = Some(previous);
        flushes.resend_index_buffer = resend;
        if !resend {
            list.push(Command::SetIndexBuffer(Some(previous))).unwrap();
        }
        for call in [indexed(6), draw(6, 10, 0, Some(previous)), indexed(6)] {
            recorder().record(&call, &mut flushes, &mut list).unwrap();
        }
        let mut host = FakeHost::new();
        let report = list.replay(&mut host);
        assert_eq!(report.recorded, list.commands().len());
        let mut bound = None;
        let mut seen = Vec::new();
        for call in host.calls() {
            match call {
                HostCall::Command(Command::SetIndexBuffer(view)) => bound = view,
                HostCall::Command(Command::DrawIndexed(_)) => seen.push(bound),
                _ => {}
            }
        }
        assert_eq!(
            seen,
            [Some(previous), Some(statics().fan), Some(previous)],
            "resend {resend}"
        );
    }
}

/// The context's index-buffer slot and its bit 24, as the original's state flush sees them.
/// The flush sends the slot when bit 24 is set and clears the bit. During a fan or a quad
/// list the slot holds the static buffer, which `gfx_draw` marked, so the flush sends that.
/// `restore_marks` is the original's restore: it marks bit 24 again after the draw, so the next
/// flush sends the previous buffer once more. Without it only the game's setter marks the bit,
/// as when our hook stands in for `gfx_draw` and leaves the slot alone.
struct Slot {
    index_buffer: Option<IndexBufferView>,
    bit_24: bool,
    restore_marks: bool,
}

impl Flushes for Slot {
    fn callback(&mut self, _: &mut RecordingList) -> Result<(), ListStopped> {
        Ok(())
    }

    fn state(
        &mut self,
        list: &mut RecordingList,
        static_index_buffer: Option<IndexBufferView>,
    ) -> Result<(), ListStopped> {
        list.push(Command::SetPipeline(PipelineId(1)))?;
        if static_index_buffer.is_some() || self.bit_24 {
            list.push(Command::SetIndexBuffer(
                static_index_buffer.or(self.index_buffer),
            ))?;
            self.bit_24 = static_index_buffer.is_some() && self.restore_marks;
        }
        Ok(())
    }

    fn root(&mut self, _: &mut RecordingList) -> Result<(), ListStopped> {
        Ok(())
    }

    fn barriers(&mut self, _: &mut RecordingList) -> Result<(), ListStopped> {
        Ok(())
    }

    fn compute(&mut self, list: &mut RecordingList) -> Result<(), ListStopped> {
        list.push(Command::SetComputePipeline(PipelineId(2)))?;
        Ok(())
    }
}

/// Putting the previous index buffer back right after a fan or a quad list is one flush
/// earlier than the original, which only marks bit 24 there (spec §4.4). What must match is
/// the state at each draw. Over random runs of plain, fan, quad, indexed and indirect draws,
/// dispatches and the game's own index-buffer sets, the buffer bound at every draw is the
/// original's: the static buffer at a fan or a quad list, the context's at any other draw. It
/// holds whether the next flush sends the previous buffer again or not.
#[test]
fn the_index_buffer_at_every_draw_is_the_original_s() {
    let buffers = [
        None,
        Some(index_buffer(0x5_0000, 0x600, IndexFormat::U32)),
        Some(index_buffer(0x6_0000, 0x200, IndexFormat::U16)),
    ];
    let mut rng = Rng(0x0041_5eed);
    let mut draws = 0;
    for run in 0..2_000 {
        let mut list = RecordingList::new(ContextClass::Graphics);
        // A new list sends the group again (E2c), so bit 24 starts set.
        let mut slot = Slot {
            index_buffer: None,
            bit_24: true,
            restore_marks: run % 2 == 1,
        };
        let mut expected = Vec::new();
        for _ in 0..1 + rng.below(24) {
            let call = match rng.below(8) {
                0 => {
                    slot.index_buffer = buffers[rng.below(3) as usize];
                    slot.bit_24 = true;
                    continue;
                }
                1 => {
                    expected.push(Some(statics().fan));
                    let vertices = 2 + rng.below(127) as u32;
                    draw(6, vertices, rng.below(64) as u32, slot.index_buffer)
                }
                2 => {
                    expected.push(Some(statics().quads));
                    let vertices = rng.below(2049) as u32;
                    draw(0x13, vertices, rng.below(64) as u32, slot.index_buffer)
                }
                3 => {
                    expected.push(slot.index_buffer);
                    draw(4, 3 + rng.below(64) as u32, 0, slot.index_buffer)
                }
                4 => {
                    expected.push(slot.index_buffer);
                    indexed(3 + rng.below(64) as u32)
                }
                5 | 6 => {
                    expected.push(slot.index_buffer);
                    let wrapper = if rng.below(2) == 0 {
                        Wrapper::V6
                    } else {
                        Wrapper::V8
                    };
                    Call::Indirect {
                        wrapper,
                        arguments: Arguments::Address(GameAddress(0x9_0000)),
                    }
                }
                _ => Call::Dispatch(GROUPS),
            };
            recorder().record(&call, &mut slot, &mut list).unwrap();
        }
        let mut host = FakeHost::new();
        let report = list.replay(&mut host);
        assert_eq!(report.recorded, list.commands().len());
        let mut bound = None;
        let mut seen = Vec::new();
        for call in host.calls() {
            match call {
                HostCall::Command(Command::SetIndexBuffer(view)) => bound = view,
                HostCall::Command(
                    Command::Draw(_)
                    | Command::DrawIndexed(_)
                    | Command::ExecuteIndirect {
                        signature: IndirectSignature::Draw | IndirectSignature::DrawIndexed,
                        ..
                    },
                ) => seen.push(bound),
                _ => {}
            }
        }
        assert_eq!(seen, expected, "run {run}");
        draws += seen.len();
    }
    assert!(draws > 10_000, "{draws} draws");
}

#[test]
fn the_steps_run_in_the_original_s_order_then_the_call() {
    use Step::{Barriers, Callback, Compute, Root, State};
    let draw_steps = [Callback, State(None), Root, Barriers];
    let dispatch_steps = [Callback, Compute];
    let mut calls = vec![
        (draw(4, 3, 0, None), &draw_steps[..]),
        (indexed(3), &draw_steps[..]),
        (Call::DispatchMesh(GROUPS), &draw_steps[..]),
        (Call::Dispatch(GROUPS), &dispatch_steps[..]),
    ];
    for wrapper in Wrapper::ALL {
        if wrapper.class() == ContextClass::Graphics {
            let steps = match wrapper.signature() {
                IndirectSignature::Dispatch => &dispatch_steps[..],
                _ => &draw_steps[..],
            };
            let arguments = arguments_at(wrapper, 0x1_0000);
            calls.push((Call::Indirect { wrapper, arguments }, steps));
        }
    }
    for (call, steps) in calls {
        let mut list = RecordingList::new(ContextClass::Graphics);
        let mut flushes = Logged::new();
        assert_eq!(
            recorder().record(&call, &mut flushes, &mut list),
            Ok(PushOutcome::Recorded),
            "{call:?}"
        );
        assert_eq!(flushes.kinds(), steps, "{call:?}");
        // The call is the last command, after everything the steps pushed.
        let last = list.commands().len() - 1;
        assert!(flushes.steps.iter().all(|&(_, at)| at <= last), "{call:?}");
        assert!(
            matches!(
                list.commands().get(last),
                Some(
                    Command::Draw(_)
                        | Command::DrawIndexed(_)
                        | Command::DispatchMesh(_)
                        | Command::Dispatch(_)
                        | Command::ExecuteIndirect { .. }
                )
            ),
            "{call:?}"
        );
    }
}

#[test]
fn a_step_that_stops_the_list_keeps_the_call_off_it() {
    let path = RecordingPath::PendingBarriers;
    for call in [indexed(3), draw(6, 4, 0, None)] {
        let mut list = RecordingList::new(ContextClass::Graphics);
        let mut flushes = Logged::new();
        flushes.stop_at = Some(Step::Barriers);
        assert_eq!(
            recorder().record(&call, &mut flushes, &mut list),
            Err(CallError::Stopped(ListStopped { path })),
            "{call:?}"
        );
        assert_eq!(listed(&list).last(), Some(&Command::Stop(path)), "{call:?}");
        assert!(
            !listed(&list)
                .iter()
                .any(|c| matches!(c, Command::Draw(_) | Command::DrawIndexed(_))),
            "{call:?}"
        );
    }
}

/// A list stopped by an earlier call, the case a recording loop meets: every kind of call on
/// it is the same error as `RecordingList::push` gives, runs no step and pushes nothing, so
/// the caller can tell it from a defect, which is still reported first.
#[test]
fn a_call_after_the_list_stopped_runs_no_step_and_is_an_error() {
    let path = RecordingPath::PendingBarriers;
    let previous = Some(index_buffer(0x5_0000, 0x600, IndexFormat::U32));
    let mut calls = vec![
        draw(4, 3, 0, previous),
        draw(6, 10, 0, previous),
        draw(0x13, 8, 0, previous),
        draw(0x11, 4, 0, previous),
        indexed(6),
        Call::DispatchMesh(GROUPS),
        Call::Dispatch(GROUPS),
        Call::ComputeDispatch(GROUPS),
    ];
    for wrapper in Wrapper::ALL {
        calls.push(Call::Indirect {
            wrapper,
            arguments: arguments_at(wrapper, 0x9_0000),
        });
    }
    for call in &calls {
        let mut list = RecordingList::new(call.class());
        assert_eq!(
            list.push(Command::Stop(path)),
            Ok(PushOutcome::Stopped(path))
        );
        let before = list.commands().len();
        let mut flushes = Logged::new();
        assert_eq!(
            recorder().record(call, &mut flushes, &mut list),
            Err(CallError::Stopped(ListStopped { path })),
            "{call:?}"
        );
        assert!(flushes.steps.is_empty(), "{call:?}: {:?}", flushes.kinds());
        assert_eq!(list.commands().len(), before, "{call:?}");
        // Again: the same error, still nothing run.
        assert_eq!(
            recorder().record(call, &mut flushes, &mut list),
            Err(CallError::Stopped(ListStopped { path })),
            "{call:?}"
        );
        assert!(flushes.steps.is_empty(), "{call:?}");
    }
    // A defect comes first, even on a stopped list.
    let mut list = RecordingList::new(ContextClass::Graphics);
    list.push(Command::Stop(path)).unwrap();
    let wrong_form = Call::Indirect {
        wrapper: Wrapper::V8,
        arguments: arguments_at(Wrapper::V7, 0x9_0000),
    };
    assert_eq!(
        recorder().record(&wrong_form, &mut Logged::new(), &mut list),
        Err(CallError::ArgumentForm(Wrapper::V8))
    );
    assert_eq!(
        recorder().record(
            &Call::ComputeDispatch(GROUPS),
            &mut Logged::new(),
            &mut list
        ),
        Err(CallError::Context {
            call: ContextClass::Compute,
            list: ContextClass::Graphics
        })
    );
}

#[test]
fn a_draw_with_no_static_buffer_that_covers_it_stops_the_list() {
    // A fan of 129 vertices or of one, a quad list of 2,049, and a rectangle list (E2c).
    for (topology, vertices) in [(6, 129), (6, 1), (0x13, 2049), (0x11, 4)] {
        let mut list = RecordingList::new(ContextClass::Graphics);
        let mut flushes = Logged::new();
        let stop = RecordingPath::Draws;
        assert_eq!(
            recorder().record(&draw(topology, vertices, 0, None), &mut flushes, &mut list),
            Ok(PushOutcome::Stopped(stop)),
            "topology {topology:#x}, {vertices} vertices"
        );
        assert_eq!(listed(&list), [Command::Stop(stop)]);
        assert!(flushes.steps.is_empty());
    }
}

#[test]
fn with_no_pipeline_the_fan_is_not_drawn_but_the_index_buffer_still_comes_back() {
    let previous = index_buffer(0x5_0000, 0x600, IndexFormat::U32);
    let mut list = RecordingList::new(ContextClass::Graphics);
    let mut flushes = Logged::new();
    flushes.pipeline = false;
    assert_eq!(
        recorder().record(&draw(6, 5, 0, Some(previous)), &mut flushes, &mut list),
        Ok(PushOutcome::SkippedNoPipeline)
    );
    assert_eq!(
        listed(&list),
        [
            Command::SetIndexBuffer(Some(statics().fan)),
            Command::SetIndexBuffer(Some(previous)),
        ]
    );
}

#[test]
fn the_base_vertex_keeps_the_first_vertex_s_32_bits() {
    let mut list = RecordingList::new(ContextClass::Graphics);
    let first_vertex = 0x8000_0001_u32;
    recorder()
        .record(
            &draw(0x13, 4, first_vertex, None),
            &mut Logged::new(),
            &mut list,
        )
        .unwrap();
    let draws: Vec<_> = listed(&list)
        .into_iter()
        .filter_map(|c| match c {
            Command::DrawIndexed(arguments) => Some(arguments.base_vertex),
            _ => None,
        })
        .collect();
    assert_eq!(draws, [i32::from_ne_bytes(first_vertex.to_ne_bytes())]);
}
