//! A resource's life from the engine's own object (P38, porto#536): births and releases by the
//! object's address, one completion event, the second window, tier 2, and what is refused.

use porto_descriptors::slot_ring::SlotRing;
use porto_engine::completion::{Completion, Event, Refusal, RingReaders};
use porto_engine::lifecycle::{Counters, Lifecycle, Release, TextureForm, Unfiled};
use porto_model::reader::Reader;
use porto_model::resource_object::{Layout, Undecoded};
use porto_resources::address_map::{Kind, PartnerRule, Shape, WindowMoved};
use porto_resources::registry::Released;
use porto_types::{FenceValue, GameAddress, GameRange, ListId, QueueId};

const L: Layout = Layout::V1_0_2_1;
const DIRECT: QueueId = QueueId(0);

/// A buffer's flags.
const BUFFER: u16 = 0x100;
/// Bit 2 of the pool byte: the allocator gave the memory.
const OWNED: u8 = 1 << 2;

/// A header with these fields, the rest zero.
fn header(flags: u16, pool: u8, count: u32, stride: u16, address: u64) -> Vec<u8> {
    let mut h = vec![0u8; L.size];
    h[L.flags..L.flags + 2].copy_from_slice(&flags.to_le_bytes());
    h[L.pool] = pool;
    h[L.count..L.count + 4].copy_from_slice(&count.to_le_bytes());
    h[L.stride..L.stride + 2].copy_from_slice(&stride.to_le_bytes());
    h[L.address..L.address + 8].copy_from_slice(&address.to_le_bytes());
    h
}

/// An owning buffer of `size` bytes at `address`.
fn buffer(address: u64, size: u32) -> Vec<u8> {
    header(BUFFER, OWNED | 2, size / 16, 16, address)
}

/// A texture's header: only its address is read.
fn texture(address: u64) -> Vec<u8> {
    header(0x40, 0, 0, 0, address)
}

fn form(family: u32, size: u64) -> Option<TextureForm> {
    Some(TextureForm {
        shape: Shape {
            kind: Kind::Texture,
            format: family,
            family,
            dimension: 2,
            width: 64,
            height: 64,
            depth: 1,
            levels: 1,
            samples: 1,
        },
        size,
    })
}

fn lifecycle() -> Lifecycle {
    Lifecycle::new(L, Vec::new(), None)
}

/// Sends `event` to the lifecycle alone, and expects no refusal.
#[track_caller]
fn send(join: &mut Completion, life: &mut Lifecycle, event: Event<'_>) {
    assert_eq!(join.send(event, &mut [life]), Ok(Vec::new()));
}

#[test]
fn a_release_by_the_object_address_alone_frees_it_once_after_its_list() {
    let mut life = lifecycle();
    let mut join = Completion::new();
    let object = GameAddress(0xa000);
    let handle = life
        .birth(object, Reader::new(&buffer(0x10_0000, 0x400)), None)
        .unwrap();
    send(&mut join, &mut life, Event::Opened(ListId(1)));
    assert_eq!(life.lookup(GameAddress(0x10_0010)), Some(handle.clone()));

    // The game gives only the object's address.
    assert_eq!(life.release(object, []), Release::Released(Released::Owner));
    // A second release of it, and an object never born, change nothing and are counted.
    assert_eq!(life.release(object, []), Release::Unknown);
    assert_eq!(life.release(GameAddress(0xb000), []), Release::Unknown);
    assert_eq!(life.lookup(GameAddress(0x10_0010)), None);

    // The open list may still read it: not freed before its fence.
    assert!(life.drain_ready().is_empty());
    send(
        &mut join,
        &mut life,
        Event::Submitted {
            lists: &[ListId(1)],
            queue: DIRECT,
            value: FenceValue(1),
        },
    );
    assert!(life.drain_ready().is_empty());
    send(
        &mut join,
        &mut life,
        Event::Completed {
            queue: DIRECT,
            value: FenceValue(1),
        },
    );
    let first_generation = handle.generation();
    assert_eq!(life.drain_ready(), [handle]);
    assert!(life.drain_ready().is_empty());
    assert_eq!(
        life.counters(),
        Counters {
            filed: 1,
            unknown_releases: 2,
            ..Counters::default()
        }
    );

    // The same object address, born again, is a new resource.
    let again = life
        .birth(object, Reader::new(&buffer(0x10_0000, 0x400)), None)
        .unwrap();
    assert_ne!(again.generation(), first_generation);
    assert_eq!(life.counters().filed, 2);
}

#[test]
fn one_completion_event_reaches_the_queue_once_next_to_the_descriptor_ring() {
    let mut life = lifecycle();
    let mut ring = RingReaders::new(SlotRing::new(8));
    let mut join = Completion::new();
    let object = GameAddress(0xa000);
    let handle = life
        .birth(object, Reader::new(&buffer(0x10_0000, 0x400)), None)
        .unwrap();
    let mut both = |event: Event<'_>, life: &mut Lifecycle, ring: &mut RingReaders| {
        join.send(event, &mut [life, ring])
    };

    assert_eq!(
        both(Event::Opened(ListId(1)), &mut life, &mut ring),
        Ok(Vec::new())
    );
    let range = ring.allocate(2).unwrap();
    ring.reads(ListId(1), range.id).unwrap();
    life.release(object, []);
    let submitted = Event::Submitted {
        lists: &[ListId(1)],
        queue: DIRECT,
        value: FenceValue(5),
    };
    assert_eq!(both(submitted, &mut life, &mut ring), Ok(Vec::new()));
    assert!(life.drain_ready().is_empty());
    let completed = Event::Completed {
        queue: DIRECT,
        value: FenceValue(5),
    };
    assert_eq!(both(completed, &mut life, &mut ring), Ok(Vec::new()));
    // One send reached the destruction queue once: freed once.
    assert_eq!(life.drain_ready(), [handle]);

    // A second delivery of the same opening would be a second set of calls: the queue
    // refuses it, and says so through the one join.
    assert_eq!(
        both(Event::Opened(ListId(2)), &mut life, &mut ring),
        Ok(Vec::new())
    );
    let refused = both(Event::Opened(ListId(2)), &mut life, &mut ring).unwrap();
    assert!(refused.iter().any(|r: &Refusal| r.consumer == "lifecycle"));
}

#[test]
fn an_address_in_the_second_window_is_folded_before_any_lookup() {
    const BASE: u64 = 4 << 30;
    const SECOND: u64 = 20 << 30;
    let mut life = lifecycle();
    life.set_window(BASE, 16 << 30, SECOND).unwrap().unwrap();
    // Born through the second window.
    let handle = life
        .birth(
            GameAddress(0xa000),
            Reader::new(&buffer(SECOND + 0x1000, 0x400)),
            None,
        )
        .unwrap();
    // Found by both addresses of the same memory.
    assert_eq!(
        life.lookup(GameAddress(BASE + 0x1010)),
        Some(handle.clone())
    );
    assert_eq!(life.lookup(GameAddress(SECOND + 0x1010)), Some(handle));
    // A texture through the second window lands on the same memory too.
    life.birth(
        GameAddress(0xb000),
        Reader::new(&texture(SECOND + 0x8000)),
        form(1, 0x1000),
    )
    .unwrap();
    assert!(life.lookup(GameAddress(BASE + 0x8000)).is_some());
}

#[test]
fn a_new_texture_over_memory_another_left_is_refused_and_counted_with_its_reason() {
    let mut life = lifecycle();
    let at = 0x20_0000;
    let old = GameAddress(0xa000);
    life.birth(old, Reader::new(&texture(at)), form(1, 0x1000))
        .unwrap();
    // Another family over the same memory, while the first one lives: tier 2.
    assert_eq!(
        life.birth(
            GameAddress(0xb000),
            Reader::new(&texture(at)),
            form(2, 0x1000)
        ),
        Err(Unfiled::Replacement)
    );
    assert_eq!(life.counters().replacement, 1);
    // Once the first one is released, the new one is filed.
    life.release(old, []);
    assert!(
        life.birth(
            GameAddress(0xb000),
            Reader::new(&texture(at)),
            form(2, 0x1000)
        )
        .is_ok()
    );

    // With the pair as a tier 3 rule, both live at once.
    let mut paired = Lifecycle::new(L, vec![PartnerRule::Formats(1, 2)], None);
    paired
        .birth(old, Reader::new(&texture(at)), form(1, 0x1000))
        .unwrap();
    assert!(
        paired
            .birth(
                GameAddress(0xb000),
                Reader::new(&texture(at)),
                form(2, 0x1000)
            )
            .is_ok()
    );
}

#[test]
fn a_flagged_buffer_an_unnamed_value_and_a_texture_without_its_form_are_errors() {
    let ring = GameRange::new(GameAddress(0x80_0000), 0x10_0000).unwrap();
    let mut life = Lifecycle::new(L, Vec::new(), Some(ring));
    let flagged = header(BUFFER | 1 << 2, OWNED, 4, 16, 0x1000);
    assert_eq!(
        life.birth(GameAddress(1), Reader::new(&flagged), None),
        Err(Unfiled::Undecoded(Undecoded::FlaggedBuffer))
    );
    let class_3 = header(BUFFER, 3 << 3, 4, 16, 0x1000);
    assert!(matches!(
        life.birth(GameAddress(2), Reader::new(&class_3), None),
        Err(Unfiled::Undecoded(Undecoded::Unnamed { .. }))
    ));
    assert_eq!(
        life.birth(GameAddress(3), Reader::new(&texture(0x1000)), None),
        Err(Unfiled::NoTextureForm)
    );
    assert_eq!(
        life.birth(GameAddress(4), Reader::new(&texture(0x1000)), form(1, 0)),
        Err(Unfiled::BadTextureRange {
            address: GameAddress(0x1000),
            size: 0
        })
    );
    // Ring memory is never filed.
    assert_eq!(
        life.birth(GameAddress(5), Reader::new(&buffer(0x80_0000, 0x100)), None),
        Err(Unfiled::Ring)
    );
    assert_eq!(
        life.counters(),
        Counters {
            undecoded: 2,
            no_texture_form: 1,
            bad_texture_range: 1,
            ring: 1,
            ..Counters::default()
        }
    );
    // Nothing was filed, so their releases are unknown.
    assert_eq!(life.release(GameAddress(1), []), Release::Unknown);
}

#[test]
fn a_nested_birth_of_the_same_object_gets_the_same_handle() {
    let mut life = lifecycle();
    let object = GameAddress(0xa000);
    let bytes = buffer(0x10_0000, 0x400);
    let first = life.birth(object, Reader::new(&bytes), None).unwrap();
    let nested = life.birth(object, Reader::new(&bytes), None).unwrap();
    assert_eq!(first, nested);
    assert_eq!(life.counters().filed, 1);
    assert_eq!(life.resources().registry_counters().nested, 1);
    // Released once, by the object.
    assert_eq!(life.release(object, []), Release::Released(Released::Owner));
    assert_eq!(life.release(object, []), Release::Unknown);
}

#[test]
fn a_window_that_would_move_a_filed_resource_is_refused_as_p05_refuses_it() {
    const BASE: u64 = 4 << 30;
    const SIZE: u64 = 16 << 30;
    const SECOND: u64 = 20 << 30;
    let refused = Some(Err(WindowMoved::WithResourcesFiled));
    // Filed before any window: the first window would move it.
    let mut life = lifecycle();
    let early = GameAddress(0xa000);
    life.birth(early, Reader::new(&buffer(SECOND + 0x1000, 0x400)), None)
        .unwrap();
    assert_eq!(life.set_window(BASE, SIZE, SECOND), refused);
    // Still found where it was filed, and nothing else over it slips past tier 2.
    assert!(life.lookup(GameAddress(SECOND + 0x1010)).is_some());
    life.release(early, []);
    assert_eq!(life.set_window(BASE, SIZE, SECOND), Some(Ok(())));

    let filed = GameAddress(0xb000);
    life.birth(filed, Reader::new(&buffer(BASE + 0x1000, 0x400)), None)
        .unwrap();
    // Another first window: refused.
    assert_eq!(life.set_window(BASE, SIZE / 2, SECOND), refused);
    // The second window moved over filed memory: refused. (Filed outside both windows.)
    life.birth(
        GameAddress(0xc000),
        Reader::new(&buffer(50 << 30, 0x400)),
        None,
    )
    .unwrap();
    assert_eq!(life.set_window(BASE, SIZE, 48 << 30), refused);
    // Only the second base, to empty memory: taken, and the resource is found through it.
    assert_eq!(life.set_window(BASE, SIZE, 24 << 30), Some(Ok(())));
    assert!(life.lookup(GameAddress((24 << 30) + 0x1010)).is_some());
    // Values Window::new refuses.
    assert_eq!(life.set_window(BASE, 0, SECOND), None);
}

#[test]
fn a_range_from_the_second_window_past_its_end_is_refused_and_counted() {
    const BASE: u64 = 4 << 30;
    const SIZE: u64 = 1 << 20;
    const SECOND: u64 = 20 << 30;
    let mut life = lifecycle();
    life.set_window(BASE, SIZE, SECOND).unwrap().unwrap();
    let across = buffer(SECOND + SIZE - 0x100, 0x400);
    assert_eq!(
        life.birth(GameAddress(1), Reader::new(&across), None),
        Err(Unfiled::AcrossWindow)
    );
    assert_eq!(life.counters().across_window, 1);
    // Up to the window's last byte is fine.
    let inside = buffer(SECOND + SIZE - 0x400, 0x400);
    assert!(
        life.birth(GameAddress(2), Reader::new(&inside), None)
            .is_ok()
    );
}
