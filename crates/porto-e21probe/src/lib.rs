//! Porto E21 (moesuito-dev/porto#608): a counters-only probe of the host
//! pipelines and shader translations larp makes while the title plays,
//! behind `LARP_E21_PROBE` (off unless `1`).
//!
//! larp makes a host pipeline in `larp-gpu`'s `pipeline::make`
//! (`Pending::make`), on one of its workers or on the thread whose draw
//! asked for it (`make_here`, which that draw waits for). A make translates
//! the pipeline's shaders unless they are translated already (through the
//! translation cache on disk, `larp-pipeline`'s `Cache`), and creates the
//! pipeline with the driver from its cached blob, or compiles it without
//! one. larp's own counters do not see a make on a drawing thread: the
//! 5-second line's "being made" is a gauge read after the frame.
//!
//! On, this crate is told, by one call line each in larp's code:
//!
//! - when a make begins and ends ([`make_scope`]), and whether a drawing
//!   thread makes it ([`drawing`]);
//! - each translation's time ([`translated`]), each lookup of the
//!   translation cache and each entry written ([`cache_lookup`],
//!   [`cache_written`]);
//! - each driver creation, with a blob or without ([`driver`]), each blob
//!   read ([`blob_read`]) and each new blob handed to the writer
//!   ([`blob_queued`]);
//! - each wait of a drawing thread for a pipeline ([`waited`]);
//! - the end of the title's hold at its menu ([`load_done`]): what came
//!   before is the boot, said in one line.
//!
//! After the hold it writes one line per make (once per pipeline key), one
//! per translation outside any make, one per draw that waited for a worker
//! (once per key), and every 5 s a line of the counts, when there were any.
//! It changes nothing larp does, waits for nothing and writes no file. Off,
//! every call is one load of a flag.
//!
//! Pipelines are named by larp's own key (`make::key_of`, a BLAKE3 of the
//! shaders' content hashes and the graphics state) and shaders by larp's
//! content hashes, as larp's logs name them: nothing of the title's.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The switch.
pub const SWITCH: &str = "LARP_E21_PROBE";

/// How often the counts' line is written.
const LINE_EVERY: Duration = Duration::from_secs(5);

/// Whether `value` turns the switch on.
fn switched_on(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true")
    )
}

/// 0: not read yet; 1: off; 2: on.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether the probe runs (read once from the environment).
#[inline]
pub fn on() -> bool {
    match STATE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => read_switch(),
    }
}

#[cold]
fn read_switch() -> bool {
    let on = switched_on(std::env::var(SWITCH).ok().as_deref());
    if STATE
        .compare_exchange(0, if on { 2 } else { 1 }, Relaxed, Relaxed)
        .is_ok()
        && on
    {
        tracing::info!(
            "e21 probe ({SWITCH}=1): counts the pipelines and translations made, a line per make in play"
        );
    }
    on
}

/// The title's hold at its menu has ended ([`load_done`]).
static LOADED: AtomicBool = AtomicBool::new(false);

/// Who makes a pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// The thread whose draw or dispatch asked for it, which waits for it.
    Drawing,
    /// One of larp's pipeline workers.
    Worker,
    /// Any other thread (a creation made where no worker could start).
    Other,
}

impl Who {
    fn name(self) -> &'static str {
        match self {
            Who::Drawing => "drawing",
            Who::Worker => "worker",
            Who::Other => "other",
        }
    }
}

/// What a make is, as larp's call line describes it.
pub struct Make {
    /// `graphics`, `mesh`, `compute` or `quad` (a quad mask variant).
    pub kind: &'static str,
    /// larp's key of the pipeline.
    pub key: String,
    /// Its shaders, stage and content hash, as larp's logs write them.
    pub shaders: String,
    /// The OS thread's id.
    pub thread: u32,
    /// The title's frame.
    pub frame: u64,
    /// Whether the world has drawn steadily (larp's 120 frames of 500 draws).
    pub steady: bool,
}

/// One make's counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub translations: u64,
    /// Time translating on this thread, and waiting for a translation
    /// another thread made.
    pub translate_ns: u64,
    pub translate_wait_ns: u64,
    pub hits: u64,
    pub misses: u64,
    pub written: u64,
    /// Driver creations with a blob, and without (compiles), and their time.
    pub loads: u64,
    pub load_ns: u64,
    pub compiles: u64,
    pub compile_ns: u64,
    pub blob_reads: u64,
    pub blob_read_ns: u64,
    pub blobs_queued: u64,
    /// The whole make.
    pub total_ns: u64,
}

impl Record {
    /// What the make took besides translating, the driver and blob reads:
    /// the root signature, the generated stages, the rest.
    pub fn other_ns(&self) -> u64 {
        self.total_ns
            .saturating_sub(self.translate_ns)
            .saturating_sub(self.translate_wait_ns)
            .saturating_sub(self.load_ns)
            .saturating_sub(self.compile_ns)
            .saturating_sub(self.blob_read_ns)
    }
}

/// A sum, a count and the longest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sum {
    pub n: u64,
    pub ns: u64,
    pub longest_ns: u64,
}

impl Sum {
    pub fn add(&mut self, ns: u64) {
        self.n += 1;
        self.ns = self.ns.saturating_add(ns);
        self.longest_ns = self.longest_ns.max(ns);
    }

    /// Adds `n` events of `ns` in all, the longest of them `longest_ns`.
    pub fn add_many(&mut self, n: u64, ns: u64, longest_ns: u64) {
        self.n += n;
        self.ns = self.ns.saturating_add(ns);
        self.longest_ns = self.longest_ns.max(longest_ns);
    }

    fn text(&self) -> String {
        format!(
            "{} in {:.1} ms (longest {:.1})",
            self.n,
            ms(self.ns),
            ms(self.longest_ns)
        )
    }
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// The counts of a stretch: the boot, or one window of [`LINE_EVERY`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Makes by who made them, each make's whole time.
    pub drawing: Sum,
    pub worker: Sum,
    pub other: Sum,
    pub translations: Sum,
    pub hits: u64,
    pub misses: u64,
    pub written: u64,
    pub loads: Sum,
    pub compiles: Sum,
    pub blob_reads: Sum,
    pub blobs_queued: u64,
    /// Waits of drawing threads for pipelines (their own make included).
    pub waits: Sum,
    /// Translations outside any make.
    pub outside: Sum,
    /// Draws and dispatches that went on without their pipeline, not made
    /// yet, under `LARP_OPT_ASYNC_WORLD_PSOS` ([`async_skipped`]).
    pub async_skipped: u64,
}

impl Totals {
    /// Adds a make's record, made by `who`; `longest` are its longest
    /// translation, creation with a blob, compile and blob read.
    pub fn add_make(&mut self, who: Who, r: &Record, longest: &Longest) {
        match who {
            Who::Drawing => &mut self.drawing,
            Who::Worker => &mut self.worker,
            Who::Other => &mut self.other,
        }
        .add(r.total_ns);
        self.translations
            .add_many(r.translations, r.translate_ns, longest.translate_ns);
        self.hits += r.hits;
        self.misses += r.misses;
        self.written += r.written;
        self.loads.add_many(r.loads, r.load_ns, longest.load_ns);
        self.compiles
            .add_many(r.compiles, r.compile_ns, longest.compile_ns);
        self.blob_reads
            .add_many(r.blob_reads, r.blob_read_ns, longest.blob_read_ns);
        self.blobs_queued += r.blobs_queued;
    }

    /// Adds a translation outside any make, with its cache counts.
    pub fn add_outside(&mut self, ns: u64, loose: &Loose) {
        self.outside.add(ns);
        self.translations.add(ns);
        self.hits += loose.hits;
        self.misses += loose.misses;
        self.written += loose.written;
    }

    pub fn is_empty(&self) -> bool {
        *self == Totals::default()
    }

    /// The counts as a line's text.
    pub fn text(&self) -> String {
        format!(
            "makes: drawing threads {}, workers {}, other {}; drawing threads' waits {}; translations {} \
             (cache {} found, {} missed, {} written), {} of them outside a make; driver: with a blob {}, \
             compiled {}; blob reads {}; new blobs {}; draws skipped for a pipeline being made (async world pipelines) {}",
            self.drawing.text(),
            self.worker.text(),
            self.other.text(),
            self.waits.text(),
            self.translations.text(),
            self.hits,
            self.misses,
            self.written,
            self.outside.n,
            self.loads.text(),
            self.compiles.text(),
            self.blob_reads.text(),
            self.blobs_queued,
            self.async_skipped,
        )
    }
}

/// The longest single events of a make.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Longest {
    pub translate_ns: u64,
    pub load_ns: u64,
    pub compile_ns: u64,
    pub blob_read_ns: u64,
}

/// Cache counts on a thread outside any make, for the translation that
/// follows them there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loose {
    pub hits: u64,
    pub misses: u64,
    pub written: u64,
}

/// A make under way on this thread.
struct Open {
    make: Make,
    who: Who,
    began: Instant,
    record: Record,
    longest: Longest,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    static LOOSE: Cell<Loose> = const { Cell::new(Loose { hits: 0, misses: 0, written: 0 }) };
    /// This thread makes the pipeline its draw waits for ([`drawing`]).
    static DRAWING: Cell<bool> = const { Cell::new(false) };
    /// The key of the last make this thread ended ([`waited`]).
    static LAST_MADE: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The boot's counts (until [`load_done`]) and the window's (after).
static BOOT: Mutex<Option<Totals>> = Mutex::new(None);
static WINDOW: Mutex<Option<Totals>> = Mutex::new(None);

/// Keys already said: makes, and waits for a worker.
static SAID: Mutex<Option<(HashSet<String>, HashSet<String>)>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Adds to the boot's counts or the window's.
fn totals(f: impl FnOnce(&mut Totals)) {
    let target = if LOADED.load(Relaxed) { &WINDOW } else { &BOOT };
    f(lock(target).get_or_insert_with(Totals::default));
}

/// Marks the drawing thread's make: the make that follows on this thread,
/// until the guard is dropped, is the drawing thread's.
pub fn drawing() -> Option<DrawingGuard> {
    if !on() {
        return None;
    }
    DRAWING.set(true);
    Some(DrawingGuard(()))
}

/// Ends [`drawing`].
pub struct DrawingGuard(());

impl Drop for DrawingGuard {
    fn drop(&mut self) {
        DRAWING.set(false);
    }
}

/// Opens a make on this thread; `make` is called only when the probe is on.
/// The make ends when the scope is dropped.
pub fn make_scope(make: impl FnOnce() -> Make) -> Option<Scope> {
    if !on() {
        return None;
    }
    let who = if DRAWING.get() {
        Who::Drawing
    } else if std::thread::current()
        .name()
        .is_some_and(|n| n.starts_with("larp-pipelines-"))
    {
        Who::Worker
    } else {
        Who::Other
    };
    let opened = OPEN.with_borrow_mut(|open| {
        if open.is_some() {
            return false;
        }
        *open = Some(Open {
            make: make(),
            who,
            began: Instant::now(),
            record: Record::default(),
            longest: Longest::default(),
        });
        true
    });
    opened.then_some(Scope(()))
}

/// A make under way ([`make_scope`]).
pub struct Scope(());

impl Drop for Scope {
    fn drop(&mut self) {
        let Some(mut open) = OPEN.with_borrow_mut(Option::take) else {
            return;
        };
        open.record.total_ns = nanos(open.began.elapsed());
        totals(|t| t.add_make(open.who, &open.record, &open.longest));
        LAST_MADE.with_borrow_mut(|k| k.clone_from(&open.make.key));
        if LOADED.load(Relaxed) && first(&open.make.key, false) {
            say_make(&open);
        }
    }
}

/// Whether `key` is said for the first time (as a make, or a wait).
fn first(key: &str, wait: bool) -> bool {
    let mut said = lock(&SAID);
    let (makes, waits) = said.get_or_insert_with(Default::default);
    if wait {
        waits.insert(key.to_owned())
    } else {
        makes.insert(key.to_owned())
    }
}

fn say_make(open: &Open) {
    let (m, r) = (&open.make, &open.record);
    let driver = match (r.loads, r.compiles) {
        (0, 0) => "none",
        (_, 0) => "blob",
        (0, _) => "compile",
        _ => "blob+compile",
    };
    tracing::info!(
        kind = m.kind,
        who = open.who.name(),
        thread = m.thread,
        frame = m.frame,
        steady = m.steady,
        blocked_ms = format_args!("{:.1}", if open.who == Who::Drawing { ms(r.total_ns) } else { 0.0 }),
        translations = r.translations,
        translate_ms = format_args!("{:.1}", ms(r.translate_ns)),
        translate_wait_ms = format_args!("{:.1}", ms(r.translate_wait_ns)),
        cache_found = r.hits,
        cache_missed = r.misses,
        cache_written = r.written,
        driver,
        driver_ms = format_args!("{:.1}", ms(r.load_ns + r.compile_ns)),
        blob_read_ms = format_args!("{:.1}", ms(r.blob_read_ns)),
        blob_queued = r.blobs_queued > 0,
        other_ms = format_args!("{:.1}", ms(r.other_ns())),
        total_ms = format_args!("{:.1}", ms(r.total_ns)),
        key = %m.key,
        shaders = %m.shaders,
        "e21: a pipeline made in play"
    );
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// A translation ended on this thread after `ns`: made here, or waited for
/// (`made_here` false: another thread made it).
pub fn translated(ns: u64, made_here: bool) {
    if !on() {
        return;
    }
    let inside = OPEN.with_borrow_mut(|open| {
        let Some(open) = open.as_mut() else {
            return false;
        };
        if made_here {
            open.record.translations += 1;
            open.record.translate_ns = open.record.translate_ns.saturating_add(ns);
            open.longest.translate_ns = open.longest.translate_ns.max(ns);
        } else {
            open.record.translate_wait_ns = open.record.translate_wait_ns.saturating_add(ns);
        }
        true
    });
    if inside || !made_here {
        return;
    }
    let loose = LOOSE.replace(Loose::default());
    totals(|t| t.add_outside(ns, &loose));
    if LOADED.load(Relaxed) {
        tracing::info!(
            ms = format_args!("{:.1}", ms(ns)),
            cache_found = loose.hits,
            cache_missed = loose.misses,
            cache_written = loose.written,
            thread = ?std::thread::current().id(),
            "e21: a translation outside a pipeline make"
        );
    }
}

/// Adds to this thread's open make, or to its loose counts.
fn count(record: impl FnOnce(&mut Record, &mut Longest), loose: impl FnOnce(&mut Loose)) {
    let inside = OPEN.with_borrow_mut(|open| match open.as_mut() {
        Some(open) => {
            record(&mut open.record, &mut open.longest);
            true
        }
        None => false,
    });
    if !inside {
        let mut l = LOOSE.get();
        loose(&mut l);
        LOOSE.set(l);
    }
}

/// A lookup of the translation cache found its entry or not.
pub fn cache_lookup(found: bool) {
    if !on() {
        return;
    }
    count(
        |r, _| if found { r.hits += 1 } else { r.misses += 1 },
        |l| if found { l.hits += 1 } else { l.misses += 1 },
    );
}

/// An entry of the translation cache was written.
pub fn cache_written() {
    if !on() {
        return;
    }
    count(|r, _| r.written += 1, |l| l.written += 1);
}

/// The driver created a pipeline, with its cached blob or without one, in
/// `took`. Outside any make it is not counted.
pub fn driver(with_blob: bool, took: Duration) {
    if !on() {
        return;
    }
    let ns = nanos(took);
    count(
        |r, l| {
            if with_blob {
                r.loads += 1;
                r.load_ns = r.load_ns.saturating_add(ns);
                l.load_ns = l.load_ns.max(ns);
            } else {
                r.compiles += 1;
                r.compile_ns = r.compile_ns.saturating_add(ns);
                l.compile_ns = l.compile_ns.max(ns);
            }
        },
        |_| {},
    );
}

/// A pipeline blob was read from disk in `took`.
pub fn blob_read(took: Duration) {
    if !on() {
        return;
    }
    let ns = nanos(took);
    count(
        |r, l| {
            r.blob_reads += 1;
            r.blob_read_ns = r.blob_read_ns.saturating_add(ns);
            l.blob_read_ns = l.blob_read_ns.max(ns);
        },
        |_| {},
    );
}

/// A new pipeline blob was handed to the writer.
pub fn blob_queued() {
    if !on() {
        return;
    }
    count(|r, _| r.blobs_queued += 1, |_| {});
}

/// Draws and dispatches skipped since the hold ended ([`async_skipped`]).
static ASYNC_SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A draw or dispatch went on without its pipeline, which is not made yet:
/// `ready()`'s branch for `LARP_OPT_ASYNC_WORLD_PSOS` in steady world, where
/// it does not wait (the pop-in that switch trades for the stall).
pub fn async_skipped() {
    if !on() {
        return;
    }
    totals(|t| t.async_skipped += 1);
    if LOADED.load(Relaxed) {
        ASYNC_SKIPPED.fetch_add(1, Relaxed);
    }
}

/// A drawing thread waited `took` for the pipeline `key` (making it itself
/// if this thread's last make was that key).
pub fn waited(key: &str, took: Duration) {
    if !on() {
        return;
    }
    let ns = nanos(took);
    totals(|t| t.waits.add(ns));
    let made_here = LAST_MADE.with_borrow(|k| k == key);
    if !made_here && LOADED.load(Relaxed) && first(key, true) {
        tracing::info!(
            ms = format_args!("{:.1}", ms(ns)),
            key,
            "e21: a draw waited for a pipeline another thread made"
        );
    }
}

/// The title's hold at its menu has ended: says the boot's counts, and from
/// now on the makes, and the counts every [`LINE_EVERY`].
pub fn load_done() {
    if !on() || LOADED.swap(true, Relaxed) {
        return;
    }
    let boot = lock(&BOOT).take().unwrap_or_default();
    tracing::info!(
        "e21: the boot, until the title got its input: {}",
        boot.text()
    );
    let spawned = std::thread::Builder::new()
        .name("porto-e21-probe".into())
        .spawn(|| {
            loop {
                std::thread::sleep(LINE_EVERY);
                let window = lock(&WINDOW).take().unwrap_or_default();
                if !window.is_empty() {
                    tracing::info!(
                        "e21: the last 5 s: {} (draws skipped since the hold: {})",
                        window.text(),
                        ASYNC_SKIPPED.load(Relaxed)
                    );
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "e21: no thread for the 5-second counts");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_takes_one_on_true() {
        assert!(switched_on(Some("1")));
        assert!(switched_on(Some(" On ")));
        assert!(switched_on(Some("true")));
        assert!(!switched_on(Some("0")));
        assert!(!switched_on(Some("")));
        assert!(!switched_on(None));
    }

    #[test]
    fn other_is_what_the_parts_leave() {
        let r = Record {
            translate_ns: 10,
            translate_wait_ns: 5,
            load_ns: 20,
            compile_ns: 30,
            blob_read_ns: 15,
            total_ns: 100,
            ..Record::default()
        };
        assert_eq!(r.other_ns(), 20);
        // Parts over the whole (clocks read apart) never wrap.
        let over = Record {
            translate_ns: 80,
            load_ns: 80,
            total_ns: 100,
            ..Record::default()
        };
        assert_eq!(over.other_ns(), 0);
    }

    #[test]
    fn sums_count_add_and_keep_the_longest() {
        let mut s = Sum::default();
        s.add(3);
        s.add(7);
        s.add_many(2, 5, 4);
        assert_eq!(
            s,
            Sum {
                n: 4,
                ns: 15,
                longest_ns: 7
            }
        );
        s.add_many(0, 0, 0);
        assert_eq!(s.n, 4);
        s.add(u64::MAX);
        assert_eq!(s.ns, u64::MAX);
    }

    #[test]
    fn makes_add_by_who_and_by_part() {
        let mut t = Totals::default();
        assert!(t.is_empty());
        let r = Record {
            translations: 2,
            translate_ns: 6_000_000,
            hits: 1,
            misses: 1,
            written: 1,
            loads: 1,
            load_ns: 4_000_000,
            blob_reads: 1,
            blob_read_ns: 2_000_000,
            total_ns: 15_000_000,
            ..Record::default()
        };
        let longest = Longest {
            translate_ns: 5_000_000,
            load_ns: 4_000_000,
            compile_ns: 0,
            blob_read_ns: 2_000_000,
        };
        t.add_make(Who::Drawing, &r, &longest);
        t.add_make(
            Who::Worker,
            &Record {
                total_ns: 1_000,
                compiles: 1,
                compile_ns: 900,
                blobs_queued: 1,
                ..Record::default()
            },
            &Longest {
                compile_ns: 900,
                ..Longest::default()
            },
        );
        assert_eq!(
            t.drawing,
            Sum {
                n: 1,
                ns: 15_000_000,
                longest_ns: 15_000_000
            }
        );
        assert_eq!(
            t.worker,
            Sum {
                n: 1,
                ns: 1_000,
                longest_ns: 1_000
            }
        );
        assert_eq!(t.other, Sum::default());
        assert_eq!(
            t.translations,
            Sum {
                n: 2,
                ns: 6_000_000,
                longest_ns: 5_000_000
            }
        );
        assert_eq!((t.hits, t.misses, t.written), (1, 1, 1));
        assert_eq!(
            t.loads,
            Sum {
                n: 1,
                ns: 4_000_000,
                longest_ns: 4_000_000
            }
        );
        assert_eq!(
            t.compiles,
            Sum {
                n: 1,
                ns: 900,
                longest_ns: 900
            }
        );
        assert_eq!(
            t.blob_reads,
            Sum {
                n: 1,
                ns: 2_000_000,
                longest_ns: 2_000_000
            }
        );
        assert_eq!(t.blobs_queued, 1);
        assert!(!t.is_empty());
        assert!(
            t.text()
                .contains("drawing threads 1 in 15.0 ms (longest 15.0)")
        );
    }

    #[test]
    fn skipped_draws_alone_make_a_window_worth_a_line() {
        let mut t = Totals::default();
        t.async_skipped += 3;
        assert!(!t.is_empty());
        assert!(t.text().ends_with("(async world pipelines) 3"));
    }

    #[test]
    fn outside_translations_count_with_their_cache() {
        let mut t = Totals::default();
        t.add_outside(
            2_000_000,
            &Loose {
                hits: 0,
                misses: 1,
                written: 1,
            },
        );
        assert_eq!(
            t.outside,
            Sum {
                n: 1,
                ns: 2_000_000,
                longest_ns: 2_000_000
            }
        );
        assert_eq!(t.translations.n, 1);
        assert_eq!((t.hits, t.misses, t.written), (0, 1, 1));
        assert_eq!(t.drawing.n + t.worker.n + t.other.n, 0);
    }
}
