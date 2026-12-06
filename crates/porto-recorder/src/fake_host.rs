//! A recorder that only logs its calls, for tests (piece P12, part of N6; porto#480).
//!
//! [`FakeHost`] implements [`Recorder`] and keeps every call it receives, in order, so a
//! test asserts the command stream a list would send without a graphics API or a card. It
//! can refuse one chosen call to exercise the host-error path. It keeps the commands in a
//! [`CommandList`], so a host cleared and reused frame after frame stops allocating too.

use crate::commands::{Capacity, Command, CommandList};
use crate::ledger::ContextClass;
use crate::recorder::{Recorder, RecorderError};

/// One entry in the fake host's log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Call<'a> {
    BeginList(ContextClass),
    Command(Command<'a>),
    EndList,
}

/// An entry as the log keeps it: a command is its index in the host's command list.
#[derive(Clone, Copy, Debug)]
enum Logged {
    BeginList(ContextClass),
    Command(usize),
    EndList,
}

/// A recorder that logs its calls and records nothing.
#[derive(Debug, Default)]
pub struct FakeHost {
    calls: Vec<Logged>,
    commands: CommandList,
    fail_at: Option<usize>,
    fail_end: bool,
    records: usize,
}

impl FakeHost {
    /// An empty host that accepts every call.
    pub fn new() -> Self {
        Self::default()
    }

    /// Refuse the `at`-th call to [`Recorder::record`] (counting from zero), and accept the
    /// ones before it.
    pub fn failing_at(at: usize) -> Self {
        Self {
            fail_at: Some(at),
            ..Self::default()
        }
    }

    /// Refuse the `at`-th `record` and also refuse `end_list`.
    pub fn failing_at_and_end(at: usize) -> Self {
        Self {
            fail_at: Some(at),
            fail_end: true,
            ..Self::default()
        }
    }

    /// The calls received so far, in order.
    pub fn calls(&self) -> impl DoubleEndedIterator<Item = Call<'_>> + ExactSizeIterator {
        self.calls.iter().map(|logged| match *logged {
            Logged::BeginList(class) => Call::BeginList(class),
            Logged::Command(index) => Call::Command(
                self.commands
                    .get(index)
                    .expect("the host keeps every command it logs"),
            ),
            Logged::EndList => Call::EndList,
        })
    }

    /// Just the commands, without the list boundaries.
    pub fn commands(&self) -> impl DoubleEndedIterator<Item = Command<'_>> + ExactSizeIterator {
        self.commands.iter()
    }

    /// How many calls to [`Recorder::record`] the host has seen, including refused ones.
    pub fn record_count(&self) -> usize {
        self.records
    }

    /// Forget every call, keeping the refusal setting and the buffers' capacity.
    pub fn clear(&mut self) {
        self.calls.clear();
        self.commands.clear();
        self.records = 0;
    }

    /// The call log's capacity, for the steady-frame test.
    pub fn call_capacity(&self) -> usize {
        self.calls.capacity()
    }

    /// The capacity of the command buffers, for the steady-frame test.
    pub fn command_capacity(&self) -> Capacity {
        self.commands.capacity()
    }
}

impl Recorder for FakeHost {
    fn begin_list(&mut self, class: ContextClass) -> Result<(), RecorderError> {
        self.calls.push(Logged::BeginList(class));
        Ok(())
    }

    fn record(&mut self, command: &Command<'_>) -> Result<(), RecorderError> {
        let record = self.records;
        self.records += 1;
        if self.fail_at == Some(record) {
            return Err(RecorderError::new("the fake host refused the call"));
        }
        self.calls.push(Logged::Command(self.commands.len()));
        self.commands.push(*command);
        Ok(())
    }

    fn end_list(&mut self) -> Result<(), RecorderError> {
        if self.fail_end {
            return Err(RecorderError::new("the fake host refused to end the list"));
        }
        self.calls.push(Logged::EndList);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{DrawArguments, PipelineId, ResourceId, TargetView};

    fn draw() -> Command<'static> {
        Command::Draw(DrawArguments {
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        })
    }

    #[test]
    fn the_fake_host_logs_begin_commands_and_end_in_order() {
        let mut host = FakeHost::new();
        host.begin_list(ContextClass::Graphics).unwrap();
        host.record(&Command::SetPipeline(PipelineId(1))).unwrap();
        host.record(&draw()).unwrap();
        host.end_list().unwrap();

        assert_eq!(
            host.calls().collect::<Vec<_>>(),
            [
                Call::BeginList(ContextClass::Graphics),
                Call::Command(Command::SetPipeline(PipelineId(1))),
                Call::Command(draw()),
                Call::EndList,
            ]
        );
        assert_eq!(host.commands().count(), 2);
        assert_eq!(host.record_count(), 2);
    }

    #[test]
    fn the_fake_host_keeps_the_lists_it_was_lent() {
        let view = TargetView {
            resource: ResourceId(1),
            subresource_lo: 2,
            subresource_hi: 0,
            format: 0x1c,
            depth_flags: 0,
        };
        let mut host = FakeHost::new();
        {
            let colours = [view, view];
            host.record(&Command::SetRenderTargets {
                colours: &colours,
                depth: None,
            })
            .unwrap();
        }
        assert_eq!(
            host.calls().next(),
            Some(Call::Command(Command::SetRenderTargets {
                colours: &[view, view],
                depth: None,
            }))
        );
    }

    #[test]
    fn a_chosen_call_is_refused_and_not_logged() {
        let mut host = FakeHost::failing_at(1);
        host.begin_list(ContextClass::Graphics).unwrap();
        host.record(&Command::SetPipeline(PipelineId(1))).unwrap();
        let refused = host.record(&draw());
        host.end_list().unwrap();

        assert_eq!(
            refused,
            Err(RecorderError::new("the fake host refused the call"))
        );
        assert_eq!(
            host.calls().collect::<Vec<_>>(),
            [
                Call::BeginList(ContextClass::Graphics),
                Call::Command(Command::SetPipeline(PipelineId(1))),
                Call::EndList,
            ]
        );
        assert_eq!(host.record_count(), 2);

        host.clear();
        assert_eq!(host.calls().len(), 0);
        assert_eq!(host.commands().len(), 0);
        assert_eq!(host.record_count(), 0);
    }
}
