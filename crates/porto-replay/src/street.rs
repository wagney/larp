//! Seeded, CPU-only frames for exercising the command recorder at two scene sizes.

use porto_recorder::commands::{Command, DispatchArguments, DrawArguments, PipelineId};

/// The scene whose measured command counts the synthetic frame uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scene {
    Street,
    Balcony,
}

/// Generate a graphics phase followed by a compute phase from a fixed seed.
/// Only the draw and dispatch counts come from measurements.
pub fn synthetic_frame(scene: Scene, seed: u64) -> Vec<Command<'static>> {
    let (draws, dispatches) = match scene {
        Scene::Street => (6_288, 1_096),
        Scene::Balcony => (9_357, 1_302),
    };
    let mut random = seed;
    let mut commands = Vec::with_capacity(draws + dispatches + 2);

    commands.push(Command::SetPipeline(PipelineId(1)));
    for _ in 0..draws {
        commands.push(Command::Draw(DrawArguments {
            vertex_count: 3 * (1 + next_u32(&mut random) % 64),
            instance_count: 1 + next_u32(&mut random) % 8,
            first_vertex: next_u32(&mut random) % 16_384,
            first_instance: 0,
        }));
    }

    commands.push(Command::SetComputePipeline(PipelineId(2)));
    for _ in 0..dispatches {
        commands.push(Command::Dispatch(DispatchArguments {
            x: 1 + next_u32(&mut random) % 128,
            y: 1 + next_u32(&mut random) % 32,
            z: 1,
        }));
    }
    commands
}

fn next_u32(state: &mut u64) -> u32 {
    // A fixed 64-bit recurrence keeps the stream stable across hosts and accepts seed zero.
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1);
    (*state >> 32) as u32
}
