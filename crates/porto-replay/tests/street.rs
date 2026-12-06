use std::hint::black_box;
use std::time::Instant;

use porto_recorder::commands::{self, Command};
use porto_recorder::fake_host::{Call, FakeHost};
use porto_recorder::ledger::ContextClass;
use porto_recorder::recorder::{PushOutcome, RecordingList};
use porto_replay::street::{Scene, synthetic_frame};

const CASES: [(Scene, usize, usize); 2] =
    [(Scene::Street, 6288, 1096), (Scene::Balcony, 9357, 1302)];

#[test]
fn exact_counts_and_order_for_extreme_seeds() {
    for (scene, draws, dispatches) in CASES {
        for seed in [0, 1, u64::MAX - 1, u64::MAX] {
            let frame = synthetic_frame(scene, seed);
            assert_eq!(frame.len(), draws + dispatches + 2);
            assert!(matches!(frame[0], Command::SetPipeline(_)));
            assert!(
                frame[1..=draws]
                    .iter()
                    .all(|c| matches!(c, Command::Draw(_)))
            );
            assert!(matches!(frame[draws + 1], Command::SetComputePipeline(_)));
            assert!(
                frame[draws + 2..]
                    .iter()
                    .all(|c| matches!(c, Command::Dispatch(_)))
            );
        }
    }
}

#[test]
fn same_seed_is_canonical_and_round_trips() {
    for (scene, _, _) in CASES {
        assert_ne!(
            commands::encode(&synthetic_frame(scene, 0)),
            commands::encode(&synthetic_frame(scene, 1))
        );
        for seed in [0, 1, u64::MAX - 1, u64::MAX] {
            let frame = synthetic_frame(scene, seed);
            let bytes = commands::encode(&frame);
            assert_eq!(bytes, commands::encode(&synthetic_frame(scene, seed)));
            let decoded = commands::decode(&bytes).unwrap();
            assert!(decoded.iter().eq(frame.iter().copied()));
            assert_eq!(bytes, decoded.encode());
        }
    }
}

#[test]
fn recording_list_replays_every_command_in_order() {
    for (scene, _, _) in CASES {
        for seed in [0, 1, u64::MAX] {
            let frame = synthetic_frame(scene, seed);
            let mut list = RecordingList::new(ContextClass::Graphics);
            for command in &frame {
                assert_eq!(list.push(*command).unwrap(), PushOutcome::Recorded);
            }
            assert!(list.commands().iter().eq(frame.iter().copied()));
            let mut host = FakeHost::new();
            let report = list.replay(&mut host);
            assert_eq!(report.recorded, frame.len());
            assert!(report.stopped_at.is_none());
            assert!(report.refused_at.is_none());
            assert!(report.error.is_none());
            assert_eq!(host.record_count(), frame.len());
            assert_eq!(host.calls().len(), frame.len() + 2);
            assert_eq!(
                host.calls().next(),
                Some(Call::BeginList(ContextClass::Graphics))
            );
            assert!(host.commands().eq(frame.iter().copied()));
            assert_eq!(host.calls().last(), Some(Call::EndList));
        }
    }
}

fn replay_frame(frame: &[Command], list: &mut RecordingList, host: &mut FakeHost) {
    for command in frame {
        black_box(list.push(*black_box(command)).unwrap());
    }
    black_box(list.replay(host));
    black_box(host.record_count());
}

fn sample(frame: &[Command], count: usize, reuse: bool) -> f64 {
    let mut warm = reuse.then(|| {
        let mut list = RecordingList::new(ContextClass::Graphics);
        let mut host = FakeHost::new();
        replay_frame(frame, &mut list, &mut host);
        (list, host)
    });
    let start = Instant::now();
    if let Some((list, host)) = &mut warm {
        for _ in 0..count {
            list.reset();
            host.clear();
            replay_frame(frame, list, host);
        }
    } else {
        for _ in 0..count {
            let mut list = RecordingList::new(ContextClass::Graphics);
            let mut host = FakeHost::new();
            replay_frame(frame, &mut list, &mut host);
        }
    }
    start.elapsed().as_secs_f64() * 1_000_000.0 / (count * frame.len()) as f64
}

// The timer covers CPU command cloning, push and replay into the fake host,
// including allocation/drop when cold or reset/clear when reusing buffers.
#[test]
#[ignore = "manual timing: run on a quiet machine with --ignored --nocapture"]
fn synthetic_push_and_replay_cost() {
    const WARMUP_FRAMES: usize = 2 * FRAMES;
    const FRAMES: usize = 4096;
    const REPEATS: usize = 7;
    let mut all_within_limit = true;
    println!(
        "{REPEATS} repeats of {FRAMES} frames per condition after {WARMUP_FRAMES} unmeasured warm-up frames per condition. Spread: (max - min) / median."
    );
    for (scene, _, _) in CASES {
        let frame = synthetic_frame(scene, 0x1234_5678);
        // Exercise both paths before timing. Cold still starts with empty buffers per frame.
        black_box(sample(&frame, WARMUP_FRAMES, true));
        black_box(sample(&frame, WARMUP_FRAMES, false));
        let mut cold = [0.0; REPEATS];
        let mut warm = [0.0; REPEATS];
        for repeat in 0..REPEATS {
            // Alternate starting condition so one is not always measured first.
            if repeat % 2 == 0 {
                cold[repeat] = sample(&frame, FRAMES, false);
                warm[repeat] = sample(&frame, FRAMES, true);
            } else {
                warm[repeat] = sample(&frame, FRAMES, true);
                cold[repeat] = sample(&frame, FRAMES, false);
            }
        }
        for (name, samples) in [("cold", cold), ("warm", warm)] {
            let mut sorted = samples;
            sorted.sort_by(f64::total_cmp);
            let median = sorted[REPEATS / 2];
            let spread = (sorted[REPEATS - 1] - sorted[0]) / median;
            println!(
                "{scene:?} {name} us/command: {samples:.6?}; median={median:.6}, spread={:.2}% ({} commands/frame)",
                spread * 100.0,
                frame.len()
            );
            all_within_limit &= spread <= 0.10;
        }
    }
    assert!(all_within_limit, "at least one spread exceeds 10%");
}
