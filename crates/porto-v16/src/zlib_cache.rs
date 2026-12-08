//! V16 Part 2: persistent decoded-result store for `zlib`-only
//! DirectStorage file requests (`LARP_V16_ZLIB_CACHE`, on by default; `0` disables).
//!
//! Kept in `<cache>/dstorage/v16-zlib/` separate from larp's `BCPack` store so
//! interleaved A/B runs with the switch off remain completely isolated.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::Instant;

const SUBDIR: &str = "v16-zlib";
const MAGIC: &[u8; 16] = b"larp v16zlib\0\0\0\0";
const FORMAT: u32 = 1;
const HEADER: u64 = 48;
const KEY_LEN: usize = 48;
/// `key` (48) + `offset` (8) + `path_len` (4) + `len` (4) + `crc` (4) + `own_crc` (4).
const INDEX_RECORD: usize = KEY_LEN + 8 + 4 + 4 + 4 + 4;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"VZLR");
/// `magic` (4) + `path_len` (4) + `key` (48).
const RECORD_HEAD: usize = 4 + 4 + KEY_LEN;
const QUEUE_BYTES: u64 = 256 << 20;
/// 32 by the maintainer's decision, 2026-12-08 (was 256); `LARP_DSTORAGE_CACHE_GB` overrides.
const DEFAULT_CAP_GB: u64 = 32;
const BATCH_ENTRIES: usize = 64;
const BATCH_BYTES: usize = 4 << 20;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

static NEXT_STORE_ID: AtomicU64 = AtomicU64::new(1);
static GLOBAL_STORE: OnceLock<Arc<ZlibStore>> = OnceLock::new();

thread_local! {
    static READERS: RefCell<Vec<(u64, File)>> = const { RefCell::new(Vec::new()) };
}

/// Whether `LARP_V16_ZLIB_CACHE` is active (on by default; `0` turns it off).
#[inline]
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_V16_ZLIB_CACHE").ok();
        let on = crate::parse_default_on_flag(raw.as_deref());
        tracing::info!(
            "v16 zlib cache (LARP_V16_ZLIB_CACHE, default on): {}",
            if on { "on" } else { "off (inert)" }
        );
        on
    })
}

/// Ensures `LARP_V16_ZLIB_CACHE` startup status is logged once.
pub fn init() {
    let _ = enabled();
}

/// Opens the isolated `v16-zlib` cache inside `dstorage_cache_dir` when
/// `LARP_V16_ZLIB_CACHE=1`. Does nothing when the switch is off.
pub fn open(dstorage_cache_dir: &Path) {
    if !enabled() {
        return;
    }
    let cap = parse_cap_bytes(std::env::var("LARP_DSTORAGE_CACHE_GB").ok().as_deref());
    let dir = dstorage_cache_dir.join(SUBDIR);
    let _ = GLOBAL_STORE.get_or_init(|| ZlibStore::open_at(dir, cap));
}

/// `LARP_DSTORAGE_CACHE_GB` in bytes, saturating. The old `<< 30` wrapped in
/// every build, `overflow-checks` or not — bits shifted out of a `u64` are
/// dropped, so `2^34` GB (bit 64) produced a cap of `0` and the store took
/// nothing.
fn parse_cap_bytes(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_GB)
        .saturating_mul(1 << 30)
}

/// Returns a lookup/store handle for a `zlib`-only DirectStorage request when
/// `LARP_V16_ZLIB_CACHE=1` and the request reads from an identifiable file.
#[allow(clippy::too_many_arguments)]
pub fn wanted(
    memory_source: bool,
    file: Option<(&str, u64, u64, u64)>,
    offset: u64,
    source_size: u32,
    destination_size: u32,
    decoding_options: u32,
) -> Option<Wanted> {
    if !enabled() {
        return None;
    }
    let store = GLOBAL_STORE.get()?;
    store.wanted(
        memory_source,
        file,
        offset,
        source_size,
        destination_size,
        decoding_options,
    )
}

/// Logs cumulative load-time stats for `v16-zlib` when `LARP_V16_ZLIB_CACHE=1`.
pub fn log_world_load(frame: u64, load_s: f64) {
    if !enabled() {
        return;
    }
    let Some(store) = GLOBAL_STORE.get() else {
        return;
    };
    tracing::info!("{}", store.format_load_summary(frame, load_s));
}

/// Logs the 5-second window + cumulative disk/populate report when `LARP_V16_ZLIB_CACHE=1`.
pub fn report_window(frames: f64) {
    if !enabled() || frames <= 0.0 {
        return;
    }
    let Some(store) = GLOBAL_STORE.get() else {
        return;
    };
    tracing::info!("{}", store.format_window_report(frames));
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; KEY_LEN]);

impl Key {
    fn of(
        path_hash: u64,
        file_size: u64,
        file_time: u64,
        offset: u64,
        source_size: u32,
        destination_size: u32,
        decoding: u32,
    ) -> Self {
        let mut key = [0u8; KEY_LEN];
        let words = [path_hash, file_size, file_time, offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        // `zlib`-only requests have no intermediate stage between two decoders.
        let small = [source_size, 0, destination_size, decoding];
        for (i, w) in small.iter().enumerate() {
            key[32 + i * 4..36 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        Self(key)
    }

    fn hash(&self) -> u64 {
        fnv(&self.0)
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(FNV_PRIME)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Loc {
    offset: u64,
    path_len: u32,
    len: u32,
    crc: u32,
}

impl Loc {
    fn record_len(self) -> u64 {
        (RECORD_HEAD + self.path_len as usize + self.len as usize) as u64
    }
}

struct Entry {
    key: Key,
    path: Box<str>,
    bytes: Kept,
}

/// Decoded `zlib` bytes queued for background persistence.
pub struct Kept {
    bytes: Vec<u8>,
    crc: u32,
    pending: Arc<AtomicU64>,
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.pending.fetch_sub(self.bytes.len() as u64, Relaxed);
    }
}

/// Cached `zlib` payload read and verified from `v16-zlib/data.bin`.
pub struct Stored {
    record: Vec<u8>,
    start: usize,
}

impl Stored {
    pub fn bytes(&self) -> &[u8] {
        &self.record[self.start..]
    }
}

/// Lookup and store handle bound to one `zlib`-only request.
pub struct Wanted {
    store: Arc<ZlibStore>,
    key: Key,
    path: Box<str>,
}

enum Unread {
    NoReader,
    Bad,
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    hit_bytes: AtomicU64,
    misses: AtomicU64,
    bad: AtomicU64,
    memory: AtomicU64,
    unready: AtomicU64,
    unknown_file: AtomicU64,
    stored: AtomicU64,
    stored_bytes: AtomicU64,
    write_ns: AtomicU64,
    duplicates: AtomicU64,
    dropped: AtomicU64,
    over_cap: AtomicU64,
}

#[derive(Clone, Copy, Default)]
struct CounterSnap {
    hits: u64,
    hit_bytes: u64,
    misses: u64,
    bad: u64,
    memory: u64,
    unready: u64,
    unknown_file: u64,
    stored: u64,
    stored_bytes: u64,
    write_ns: u64,
    duplicates: u64,
    dropped: u64,
    over_cap: u64,
}

impl Counters {
    fn snapshot(&self, reset: bool) -> CounterSnap {
        let take = |a: &AtomicU64| {
            if reset {
                a.swap(0, Relaxed)
            } else {
                a.load(Relaxed)
            }
        };
        CounterSnap {
            hits: take(&self.hits),
            hit_bytes: take(&self.hit_bytes),
            misses: take(&self.misses),
            bad: take(&self.bad),
            memory: take(&self.memory),
            unready: take(&self.unready),
            unknown_file: take(&self.unknown_file),
            stored: take(&self.stored),
            stored_bytes: take(&self.stored_bytes),
            write_ns: take(&self.write_ns),
            duplicates: take(&self.duplicates),
            dropped: take(&self.dropped),
            over_cap: take(&self.over_cap),
        }
    }
}

struct QueueState {
    items: VecDeque<Entry>,
    closed: bool,
}

/// Crash-safe persistent store for `zlib`-only DirectStorage outputs.
pub struct ZlibStore {
    id: u64,
    data_path: PathBuf,
    cap: u64,
    state: AtomicU8,
    writing: AtomicBool,
    full: AtomicBool,
    pending: Arc<AtomicU64>,
    index: RwLock<HashMap<u64, Loc>>,
    queue: Mutex<QueueState>,
    wake: Condvar,
    win: Counters,
    tot: Counters,
    entries: AtomicU64,
    data_bytes: AtomicU64,
    index_bytes: AtomicU64,
    load_ms: AtomicU64,
    initial_entries: AtomicU64,
    initial_disk_bytes: AtomicU64,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct Files {
    data: File,
    index: File,
    data_end: u64,
    index_end: u64,
}

impl ZlibStore {
    /// Opens or creates a `v16-zlib` store in `dir`, capped at `cap` data bytes.
    pub fn open_at(dir: PathBuf, cap: u64) -> Arc<Self> {
        let id = NEXT_STORE_ID.fetch_add(1, Relaxed);
        let store = Arc::new(Self {
            id,
            data_path: dir.join("data.bin"),
            cap,
            state: AtomicU8::new(LOADING),
            writing: AtomicBool::new(true),
            full: AtomicBool::new(false),
            pending: Arc::new(AtomicU64::new(0)),
            index: RwLock::new(HashMap::new()),
            queue: Mutex::new(QueueState {
                items: VecDeque::new(),
                closed: false,
            }),
            wake: Condvar::new(),
            win: Counters::default(),
            tot: Counters::default(),
            entries: AtomicU64::new(0),
            data_bytes: AtomicU64::new(0),
            index_bytes: AtomicU64::new(0),
            load_ms: AtomicU64::new(0),
            initial_entries: AtomicU64::new(0),
            initial_disk_bytes: AtomicU64::new(0),
            writer: Mutex::new(None),
        });
        let bg = Arc::clone(&store);
        let started = std::thread::Builder::new()
            .name("v16 zlib store".into())
            .spawn(move || match bg.load(&dir) {
                Ok(files) => {
                    bg.state.store(READY, Relaxed);
                    bg.write_loop(files);
                }
                Err(error) => {
                    bg.state.store(FAILED, Relaxed);
                    tracing::warn!(%error, "v16 zlib cache: cannot open store; falling back to inflate");
                }
            });
        match started {
            Ok(handle) => {
                *store.writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
            }
            Err(_) => {
                store.state.store(FAILED, Relaxed);
            }
        }
        store
    }

    /// Signals the background writer to finish pending entries and joins it.
    pub fn close_and_join(&self) {
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.closed = true;
            self.wake.notify_all();
        }
        if let Some(handle) = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }

    pub fn wanted(
        self: &Arc<Self>,
        memory_source: bool,
        file: Option<(&str, u64, u64, u64)>,
        offset: u64,
        source_size: u32,
        destination_size: u32,
        decoding_options: u32,
    ) -> Option<Wanted> {
        match self.state.load(Relaxed) {
            LOADING | READY => {}
            _ => return None,
        }
        if memory_source {
            self.record_memory();
            return None;
        }
        let Some((path, path_hash, file_size, file_time)) = file else {
            self.record_unknown_file();
            return None;
        };
        let key = Key::of(
            path_hash,
            file_size,
            file_time,
            offset,
            source_size,
            destination_size,
            decoding_options,
        );
        Some(Wanted {
            store: Arc::clone(self),
            key,
            path: path.into(),
        })
    }

    fn load(&self, dir: &Path) -> std::io::Result<Files> {
        let started = Instant::now();
        std::fs::create_dir_all(dir)?;
        let open_file = |name: &str| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(FILE_SHARE_READ)
                .open(dir.join(name))
        };
        let (data, index) = (open_file("data.bin")?, open_file("index.bin")?);
        let mut header = [0u8; HEADER as usize];
        header[..16].copy_from_slice(MAGIC);
        header[16..].copy_from_slice(&identity());
        let matches_header = |file: &File| {
            let mut found = [0u8; HEADER as usize];
            read_all_at(file, &mut found, 0).is_ok() && found == header
        };
        if !(matches_header(&data) && matches_header(&index)) {
            let emptied_mb = data.metadata()?.len() >> 20;
            data.set_len(0)?;
            index.set_len(0)?;
            write_all_at(&data, &header, 0)?;
            write_all_at(&index, &header, 0)?;
            self.data_bytes.store(HEADER, Relaxed);
            self.index_bytes.store(HEADER, Relaxed);
            self.initial_disk_bytes.store(HEADER * 2, Relaxed);
            self.load_ms
                .store(started.elapsed().as_millis() as u64, Relaxed);
            tracing::info!(
                emptied_mb,
                "v16 zlib cache: initialized clean store ({SUBDIR})"
            );
            return Ok(Files {
                data,
                index,
                data_end: HEADER,
                index_end: HEADER,
            });
        }
        let data_len = data.metadata()?.len();
        let index_len = index.metadata()?.len();
        let whole = (index_len - HEADER) as usize / INDEX_RECORD;
        let mut records = vec![0u8; whole * INDEX_RECORD];
        read_all_at(&index, &mut records, HEADER)?;
        let mut map = HashMap::with_capacity(whole);
        let (mut data_end, mut bad) = (HEADER, 0u64);
        for record in records.chunks_exact(INDEX_RECORD) {
            let word =
                |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().unwrap_or_default());
            let own = word(INDEX_RECORD - 4);
            let loc = Loc {
                offset: u64::from_le_bytes(
                    record[KEY_LEN..KEY_LEN + 8].try_into().unwrap_or_default(),
                ),
                path_len: word(KEY_LEN + 8),
                len: word(KEY_LEN + 12),
                crc: word(KEY_LEN + 16),
            };
            if zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]) != own
                || loc.offset < HEADER
                || loc.offset.saturating_add(loc.record_len()) > data_len
            {
                bad += 1;
                continue;
            }
            let key = Key(record[..KEY_LEN].try_into().unwrap_or([0; KEY_LEN]));
            map.insert(key.hash(), loc);
            data_end = data_end.max(loc.offset + loc.record_len());
        }
        let index_end = HEADER + (whole * INDEX_RECORD) as u64;
        if index_len > index_end {
            index.set_len(index_end)?;
        }
        if data_len > data_end {
            data.set_len(data_end)?;
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let entry_count = map.len() as u64;
        let disk_bytes = data_end + index_end;
        *self.index.write().unwrap_or_else(|e| e.into_inner()) = map;
        self.entries.store(entry_count, Relaxed);
        self.data_bytes.store(data_end, Relaxed);
        self.index_bytes.store(index_end, Relaxed);
        self.initial_entries.store(entry_count, Relaxed);
        self.initial_disk_bytes.store(disk_bytes, Relaxed);
        self.load_ms.store(elapsed_ms, Relaxed);
        tracing::info!(
            entries = entry_count,
            disk_mb = format_args!("{:.1}", disk_bytes as f64 / 1e6),
            data_mb = format_args!("{:.1}", data_end as f64 / 1e6),
            index_mb = format_args!("{:.1}", index_end as f64 / 1e6),
            cap_gb = self.cap >> 30,
            bad_records = bad,
            load_ms = elapsed_ms,
            "v16 zlib cache: loaded"
        );
        Ok(Files {
            data,
            index,
            data_end,
            index_end,
        })
    }

    fn write_loop(&self, mut files: Files) {
        let mut batch = Vec::with_capacity(BATCH_ENTRIES);
        let mut data_buf = Vec::new();
        let mut index_buf = Vec::new();
        let mut new_locs = Vec::with_capacity(BATCH_ENTRIES);
        loop {
            batch.clear();
            {
                let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                while q.items.is_empty() && !q.closed {
                    q = self.wake.wait(q).unwrap_or_else(|e| e.into_inner());
                }
                if q.items.is_empty() && q.closed {
                    return;
                }
                let mut batch_bytes = 0usize;
                while let Some(entry) = q.items.front() {
                    let len = entry.bytes.bytes.len();
                    if !batch.is_empty()
                        && (batch.len() >= BATCH_ENTRIES || batch_bytes + len > BATCH_BYTES)
                    {
                        break;
                    }
                    batch_bytes += len;
                    if let Some(item) = q.items.pop_front() {
                        batch.push(item);
                    }
                }
            }

            data_buf.clear();
            index_buf.clear();
            new_locs.clear();
            let batch_data_start = files.data_end;
            let mut next_data_end = files.data_end;
            let mut stored_bytes = 0u64;

            {
                let index = self.index.read().unwrap_or_else(|e| e.into_inner());
                for entry in &batch {
                    let hash = entry.key.hash();
                    if index.contains_key(&hash)
                        || new_locs.iter().any(|(h, _): &(u64, Loc)| *h == hash)
                    {
                        self.record_duplicate();
                        continue;
                    }
                    let bytes = &entry.bytes.bytes;
                    let loc = Loc {
                        offset: next_data_end,
                        path_len: entry.path.len() as u32,
                        len: bytes.len() as u32,
                        crc: entry.bytes.crc,
                    };
                    if next_data_end + loc.record_len() > self.cap {
                        if !self.full.swap(true, Relaxed) {
                            tracing::debug!(
                                cap_gb = self.cap >> 30,
                                "v16 zlib cache: full (LARP_DSTORAGE_CACHE_GB); nothing more is stored"
                            );
                        }
                        self.record_over_cap();
                        continue;
                    }

                    data_buf.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
                    data_buf.extend_from_slice(&loc.path_len.to_le_bytes());
                    data_buf.extend_from_slice(&entry.key.0);
                    data_buf.extend_from_slice(entry.path.as_bytes());
                    data_buf.extend_from_slice(bytes);

                    let rec_start = index_buf.len();
                    index_buf.extend_from_slice(&entry.key.0);
                    index_buf.extend_from_slice(&loc.offset.to_le_bytes());
                    for word in [loc.path_len, loc.len, loc.crc] {
                        index_buf.extend_from_slice(&word.to_le_bytes());
                    }
                    let own_crc = zlib_rs::crc32::crc32(0, &index_buf[rec_start..]);
                    index_buf.extend_from_slice(&own_crc.to_le_bytes());

                    next_data_end += loc.record_len();
                    stored_bytes += u64::from(loc.len);
                    new_locs.push((hash, loc));
                }
            }

            if new_locs.is_empty() {
                continue;
            }

            let started = Instant::now();
            // Data records are flushed to `data.bin` before index records reference them.
            let written = write_all_at(&files.data, &data_buf, batch_data_start)
                .and_then(|()| write_all_at(&files.index, &index_buf, files.index_end));
            if let Err(error) = written {
                self.writing.store(false, Relaxed);
                tracing::warn!(
                    %error,
                    "v16 zlib cache: write failed; nothing more is stored in this run"
                );
                self.queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .items
                    .clear();
                continue;
            }
            files.data_end = next_data_end;
            files.index_end += index_buf.len() as u64;

            let entries = {
                let mut index = self.index.write().unwrap_or_else(|e| e.into_inner());
                for &(hash, loc) in &new_locs {
                    index.insert(hash, loc);
                }
                index.len() as u64
            };
            let write_ns = started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
            let count = new_locs.len() as u64;
            self.record_stored(count, stored_bytes, write_ns);
            self.entries.store(entries, Relaxed);
            self.data_bytes.store(files.data_end, Relaxed);
            self.index_bytes.store(files.index_end, Relaxed);
        }
    }

    fn read_entry(&self, key: &Key, path: &str, loc: Loc) -> Result<Stored, Unread> {
        let mut record = vec![0u8; loc.record_len() as usize];
        let read_ok = READERS.with(|readers| {
            let mut readers = readers.borrow_mut();
            if let Some((_, file)) = readers.iter().find(|(id, _)| *id == self.id) {
                return Some(read_all_at(file, &mut record, loc.offset).is_ok());
            }
            let file = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(&self.data_path)
                .ok()?;
            let ok = read_all_at(&file, &mut record, loc.offset).is_ok();
            readers.push((self.id, file));
            Some(ok)
        });
        let Some(ok_read) = read_ok else {
            return Err(Unread::NoReader);
        };
        let start = RECORD_HEAD + loc.path_len as usize;
        let ok = ok_read
            && record[..4] == RECORD_MAGIC.to_le_bytes()
            && record[4..8] == loc.path_len.to_le_bytes()
            && record[8..RECORD_HEAD] == key.0
            && record[RECORD_HEAD..start] == *path.as_bytes()
            && zlib_rs::crc32::crc32(0, &record[start..]) == loc.crc;
        if ok {
            Ok(Stored { record, start })
        } else {
            Err(Unread::Bad)
        }
    }

    fn record_hit(&self, bytes: u64) {
        for c in [&self.win, &self.tot] {
            c.hits.fetch_add(1, Relaxed);
            c.hit_bytes.fetch_add(bytes, Relaxed);
        }
    }

    fn record_miss(&self) {
        self.win.misses.fetch_add(1, Relaxed);
        self.tot.misses.fetch_add(1, Relaxed);
    }

    fn record_bad(&self) {
        self.win.bad.fetch_add(1, Relaxed);
        self.tot.bad.fetch_add(1, Relaxed);
    }

    fn record_memory(&self) {
        self.win.memory.fetch_add(1, Relaxed);
        self.tot.memory.fetch_add(1, Relaxed);
    }

    fn record_unready(&self) {
        self.win.unready.fetch_add(1, Relaxed);
        self.tot.unready.fetch_add(1, Relaxed);
    }

    fn record_unknown_file(&self) {
        self.win.unknown_file.fetch_add(1, Relaxed);
        self.tot.unknown_file.fetch_add(1, Relaxed);
    }

    fn record_stored(&self, count: u64, bytes: u64, write_ns: u64) {
        for c in [&self.win, &self.tot] {
            c.stored.fetch_add(count, Relaxed);
            c.stored_bytes.fetch_add(bytes, Relaxed);
            c.write_ns.fetch_add(write_ns, Relaxed);
        }
    }

    fn record_duplicate(&self) {
        self.win.duplicates.fetch_add(1, Relaxed);
        self.tot.duplicates.fetch_add(1, Relaxed);
    }

    fn record_dropped(&self) {
        self.win.dropped.fetch_add(1, Relaxed);
        self.tot.dropped.fetch_add(1, Relaxed);
    }

    fn record_over_cap(&self) {
        self.win.over_cap.fetch_add(1, Relaxed);
        self.tot.over_cap.fetch_add(1, Relaxed);
    }

    pub fn format_load_summary(&self, frame: u64, load_s: f64) -> String {
        let tot = self.tot.snapshot(false);
        let entries = self.entries.load(Relaxed);
        let data_b = self.data_bytes.load(Relaxed);
        let index_b = self.index_bytes.load(Relaxed);
        let disk_b = data_b + index_b;
        let load_ms = self.load_ms.load(Relaxed);
        let init_entries = self.initial_entries.load(Relaxed);
        let init_disk_b = self.initial_disk_bytes.load(Relaxed);
        let lookups = tot.hits + tot.misses;
        let hit_pct = crate::hit_rate_pct(tot.hits, tot.misses);
        format!(
            "v16 zlib cache load (frame {frame}, boot_to_world {load_s:.2} s, init {load_ms} ms from \
             {init_entries} entries {:.1} MB): hits {}/{lookups} ({hit_pct:.1}%, {:.1} MB); \
             one-time populate: stored {} ({:.1} MB, write {:.1} ms, dup {}, drop {}, over_cap {}); \
             bypass mem {}/unready {}/unk {}, bad {}; disk {:.1} MB (data {:.1} + index {:.1} MB, \
             {entries} entries)",
            init_disk_b as f64 / 1e6,
            tot.hits,
            tot.hit_bytes as f64 / 1e6,
            tot.stored,
            tot.stored_bytes as f64 / 1e6,
            tot.write_ns as f64 / 1e6,
            tot.duplicates,
            tot.dropped,
            tot.over_cap,
            tot.memory,
            tot.unready,
            tot.unknown_file,
            tot.bad,
            disk_b as f64 / 1e6,
            data_b as f64 / 1e6,
            index_b as f64 / 1e6,
        )
    }

    pub fn format_window_report(&self, frames: f64) -> String {
        let win = self.win.snapshot(true);
        let tot = self.tot.snapshot(false);
        let entries = self.entries.load(Relaxed);
        let data_b = self.data_bytes.load(Relaxed);
        let index_b = self.index_bytes.load(Relaxed);
        let disk_b = data_b + index_b;
        let win_lookups = win.hits + win.misses;
        let win_pct = crate::hit_rate_pct(win.hits, win.misses);
        let tot_lookups = tot.hits + tot.misses;
        let tot_pct = crate::hit_rate_pct(tot.hits, tot.misses);
        format!(
            "v16 zlib cache/win ({frames:.0} frames): hits {win_pct:.1}% ({}/{win_lookups}, {:.1} MB; \
             cum {tot_pct:.1}% {}/{tot_lookups}, {:.1} MB); stored win {} ({:.1} MB, write {:.1} ms, \
             drop {}); cum stored {} ({:.1} MB, write {:.1} ms, dup {}, drop {}, over_cap {}); \
             disk {:.1} MB ({entries} entries, data {:.1} + index {:.1} MB)",
            win.hits,
            win.hit_bytes as f64 / 1e6,
            tot.hits,
            tot.hit_bytes as f64 / 1e6,
            win.stored,
            win.stored_bytes as f64 / 1e6,
            win.write_ns as f64 / 1e6,
            win.dropped,
            tot.stored,
            tot.stored_bytes as f64 / 1e6,
            tot.write_ns as f64 / 1e6,
            tot.duplicates,
            tot.dropped,
            tot.over_cap,
            disk_b as f64 / 1e6,
            data_b as f64 / 1e6,
            index_b as f64 / 1e6,
        )
    }
}

impl Wanted {
    /// Returns the stored verified `zlib` result if present and readable.
    pub fn get(&self) -> Option<Stored> {
        if self.store.state.load(Relaxed) != READY {
            self.store.record_unready();
            return None;
        }
        let hash = self.key.hash();
        let Some(loc) = self
            .store
            .index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&hash)
            .copied()
        else {
            self.store.record_miss();
            return None;
        };
        match self.store.read_entry(&self.key, &self.path, loc) {
            Ok(stored) => {
                self.store.record_hit(u64::from(loc.len));
                Some(stored)
            }
            Err(Unread::NoReader) => {
                self.store.record_unready();
                None
            }
            Err(Unread::Bad) => {
                self.store.record_bad();
                self.store.record_miss();
                let mut index = self.store.index.write().unwrap_or_else(|e| e.into_inner());
                if index.get(&hash) == Some(&loc) {
                    index.remove(&hash);
                }
                None
            }
        }
    }

    /// Copies `bytes` for the background writer if the queue is open and under cap.
    pub fn keep(&self, bytes: &[u8]) -> Option<Kept> {
        if !self.store.writing.load(Relaxed) || self.store.state.load(Relaxed) == FAILED {
            return None;
        }
        if self.store.full.load(Relaxed) {
            self.store.record_over_cap();
            return None;
        }
        let n = bytes.len() as u64;
        if self.store.pending.fetch_add(n, Relaxed) + n > QUEUE_BYTES {
            self.store.pending.fetch_sub(n, Relaxed);
            self.store.record_dropped();
            return None;
        }
        let crc = zlib_rs::crc32::crc32(0, bytes);
        Some(Kept {
            bytes: bytes.to_vec(),
            crc,
            pending: Arc::clone(&self.store.pending),
        })
    }

    /// Hands decoded bytes to the writer thread.
    pub fn put(self, bytes: Kept) {
        let mut q = self.store.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed {
            return;
        }
        q.items.push_back(Entry {
            key: self.key,
            path: self.path,
            bytes,
        });
        self.store.wake.notify_one();
    }
}

const ZLIB_RS_VERSION: &str = "0.6.8";

fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"porto-v16-zlib-store");
    hash.update(&FORMAT.to_le_bytes());
    hash.update(env!("CARGO_PKG_VERSION").as_bytes());
    hash.update(b"zlib-rs=");
    hash.update(ZLIB_RS_VERSION.as_bytes());
    *hash.finalize().as_bytes()
}

fn read_all_at(file: &File, mut out: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !out.is_empty() {
        match file.seek_read(out, at)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                out = &mut out[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn write_all_at(file: &File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let uniq = format!(
            "porto_v16_zlib_{name}_{}_{}",
            std::process::id(),
            NEXT_STORE_ID.fetch_add(1, Relaxed)
        );
        let dir = std::env::temp_dir().join(uniq);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn stores_persists_and_recovers_zlib_entries_across_reopen() {
        let dir = temp_dir("persist");
        let payload = b"hello decompressed zlib texture payload".to_vec();
        let store = ZlibStore::open_at(dir.clone(), 64 << 20);
        // Wait briefly for the background loader to finish `load` (<5 ms locally).
        for _ in 0..200 {
            if store.state.load(Relaxed) == READY {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(store.state.load(Relaxed), READY);

        let w = store
            .wanted(
                false,
                Some(("game:\\pack0.rpf", 123, 4096, 999)),
                64,
                512,
                1024,
                1,
            )
            .expect("wanted handle");
        assert!(w.get().is_none());
        let kept = w.keep(&payload).expect("keep payload");
        w.put(kept);
        store.close_and_join();

        assert_eq!(store.tot.stored.load(Relaxed), 1);
        assert_eq!(store.entries.load(Relaxed), 1);

        // Append torn trailing bytes to both files to simulate an interrupted write.
        let mut idx = OpenOptions::new()
            .append(true)
            .open(dir.join("index.bin"))
            .unwrap();
        std::io::Write::write_all(&mut idx, &[0xAA; 17]).unwrap();
        let mut dat = OpenOptions::new()
            .append(true)
            .open(dir.join("data.bin"))
            .unwrap();
        std::io::Write::write_all(&mut dat, &[0xBB; 33]).unwrap();
        drop((idx, dat));

        let reopened = ZlibStore::open_at(dir.clone(), 64 << 20);
        for _ in 0..200 {
            if reopened.state.load(Relaxed) == READY {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(reopened.entries.load(Relaxed), 1);
        let w2 = reopened
            .wanted(
                false,
                Some(("game:\\pack0.rpf", 123, 4096, 999)),
                64,
                512,
                1024,
                1,
            )
            .expect("wanted handle after reopen");
        let stored = w2.get().expect("cache hit after reopen");
        assert_eq!(stored.bytes(), &payload[..]);

        // Different offset or destination size must miss.
        let miss = reopened
            .wanted(
                false,
                Some(("game:\\pack0.rpf", 123, 4096, 999)),
                128,
                512,
                1024,
                1,
            )
            .expect("wanted miss");
        assert!(miss.get().is_none());

        reopened.close_and_join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drops_corrupted_record_and_enforces_cap() {
        let dir = temp_dir("corrupt_cap");
        let payload = vec![0x42u8; 4096];
        let small_cap = HEADER + RECORD_HEAD as u64 + 16 + payload.len() as u64 + 64;
        let store = ZlibStore::open_at(dir.clone(), small_cap);
        for _ in 0..200 {
            if store.state.load(Relaxed) == READY {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        let w1 = store
            .wanted(false, Some(("a.rpf", 1, 10, 20)), 0, 100, 4096, 1)
            .unwrap();
        let k1 = w1.keep(&payload).unwrap();
        w1.put(k1);
        let w2 = store
            .wanted(false, Some(("a.rpf", 1, 10, 20)), 200, 100, 4096, 1)
            .unwrap();
        let k2 = w2.keep(&payload).unwrap();
        w2.put(k2);
        store.close_and_join();

        assert_eq!(store.tot.stored.load(Relaxed), 1);
        assert_eq!(store.tot.over_cap.load(Relaxed), 1);

        // Corrupt the stored payload byte so CRC fails on next read.
        let dat = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("data.bin"))
            .unwrap();
        write_all_at(&dat, &[0xFF], HEADER + RECORD_HEAD as u64 + 5).unwrap();
        drop(dat);

        let reopened = ZlibStore::open_at(dir.clone(), small_cap);
        for _ in 0..200 {
            if reopened.state.load(Relaxed) == READY {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let w = reopened
            .wanted(false, Some(("a.rpf", 1, 10, 20)), 0, 100, 4096, 1)
            .unwrap();
        assert!(w.get().is_none());
        assert_eq!(reopened.tot.bad.load(Relaxed), 1);

        reopened.close_and_join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zlib_rs_version_matches_cargo_lock() {
        let lock = include_str!("../../../Cargo.lock");
        let version = lock
            .split("[[package]]")
            .find_map(|pkg| {
                if pkg
                    .lines()
                    .map(str::trim)
                    .any(|l| l == r#"name = "zlib-rs""#)
                {
                    pkg.lines()
                        .map(str::trim)
                        .find_map(|l| l.strip_prefix(r#"version = ""#)?.strip_suffix('"'))
                } else {
                    None
                }
            })
            .expect("zlib-rs package entry in Cargo.lock");
        assert_eq!(version, ZLIB_RS_VERSION);
    }

    #[test]
    fn cap_parsing_saturates_without_overflow() {
        assert_eq!(parse_cap_bytes(None), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("0")), 0);
        assert_eq!(parse_cap_bytes(Some(" 64 ")), 64 << 30);
        assert_eq!(parse_cap_bytes(Some("not-a-number")), DEFAULT_CAP_GB << 30);
        // 2^34 GB: the old `<< 30` wrapped to 0 here and the store took nothing.
        assert_eq!(parse_cap_bytes(Some("17179869184")), u64::MAX);
        assert_eq!(parse_cap_bytes(Some("18446744073709551615")), u64::MAX);
    }
}
