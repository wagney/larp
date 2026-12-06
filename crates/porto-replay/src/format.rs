//! The frame file (piece P26, part of N3b; porto#508).
//!
//! One synthetic frame: a manifest, one ordered event log with a view per thread, opaque
//! context images, and inter-submission CPU memory deltas. The event log is one global order;
//! a thread's stream is a filtered view, so file order is playback order and the decoder never
//! sorts.
//!
//! The file carries no graphics API type and no game bytes. The manifest's translator version
//! is supplied by the caller: this crate cannot import the shader translator's constant
//! without crossing the Porto dependency boundary (ADR 0037).
//!
//! **Storage:** little-endian, a fixed 20-byte preamble, tagged sections in a fixed order, and
//! an FNV-1a checksum. Counts and lengths are canonical varints; a decoded file re-encodes to
//! the same bytes. The writer refuses a path outside a lowercase `private/` directory.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path};

use porto_types::{ContextId, GameAddress, GameRange};

/// The file's magic.
pub const MAGIC: [u8; 8] = *b"PORTOFRM";
/// The format version this code writes and accepts.
pub const FORMAT_VERSION: u16 = 1;

const MANIFEST: u16 = 1;
const THREADS: u16 = 2;
const EVENTS: u16 = 3;
const CONTEXTS: u16 = 4;
const DELTAS: u16 = 5;
const END: u16 = 0xffff;

/// A position in the global event order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sequence(pub u64);

/// The translator version a recording was made with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TranslatorVersion(pub u32);

/// A thread's index in the file's thread table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThreadId(pub u32);

/// A portable event kind. The payload is opaque to this container.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventKind(pub u16);

/// The console profile of the recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleProfile {
    SeriesS,
    SeriesX,
}

impl ConsoleProfile {
    fn code(self) -> u8 {
        match self {
            Self::SeriesS => 0,
            Self::SeriesX => 1,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::SeriesS),
            1 => Some(Self::SeriesX),
            _ => None,
        }
    }
}

/// A 32-byte build identity, supplied by the recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BuildHash(pub [u8; 32]);

/// The frame's provenance and version pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub frame_count: u64,
    pub game_build: BuildHash,
    pub translator_version: TranslatorVersion,
    pub console: ConsoleProfile,
    pub switches: Vec<(String, String)>,
    pub adapter: String,
    pub driver: String,
}

impl Manifest {
    /// Refuse a recording made by another translator version (ADR 0037 rule 3).
    pub fn require_translator(&self, current: TranslatorVersion) -> Result<(), TranslatorMismatch> {
        if self.translator_version == current {
            Ok(())
        } else {
            Err(TranslatorMismatch {
                recorded: self.translator_version,
                current,
            })
        }
    }
}

/// One event in the global order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub sequence: Sequence,
    pub thread: ThreadId,
    pub kind: EventKind,
    pub payload: Vec<u8>,
}

/// One context's opaque initial bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextBytes {
    pub context: ContextId,
    pub bytes: Vec<u8>,
}

/// One CPU-written range in a memory delta.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryRange {
    pub at: GameAddress,
    pub bytes: Vec<u8>,
}

/// The CPU deltas after one submission, and the words the card wrote that must not be
/// overwritten.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryDelta {
    pub after: Sequence,
    pub ranges: Vec<MemoryRange>,
    pub card_words: Vec<GameRange>,
}

/// A frame file: one manifest, threads, events, contexts and deltas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameFile {
    manifest: Manifest,
    threads: Vec<String>,
    events: Vec<Event>,
    contexts: Vec<ContextBytes>,
    deltas: Vec<MemoryDelta>,
}

impl FrameFile {
    /// A frame with no threads, events, contexts or deltas.
    pub fn new(manifest: Manifest) -> Self {
        Self {
            manifest,
            threads: Vec::new(),
            events: Vec::new(),
            contexts: Vec::new(),
            deltas: Vec::new(),
        }
    }

    /// The manifest.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Add a thread and return its id.
    pub fn add_thread(&mut self, name: impl Into<String>) -> ThreadId {
        let id = ThreadId(self.threads.len() as u32);
        self.threads.push(name.into());
        id
    }

    /// The thread names, in id order.
    pub fn threads(&self) -> &[String] {
        &self.threads
    }

    /// Append an event to `thread` and return its global sequence.
    pub fn push_event(
        &mut self,
        thread: ThreadId,
        kind: EventKind,
        payload: Vec<u8>,
    ) -> Result<Sequence, BuildError> {
        if thread.0 as usize >= self.threads.len() {
            return Err(BuildError::UnknownThread(thread));
        }
        let sequence = Sequence(self.events.len() as u64);
        self.events.push(Event {
            sequence,
            thread,
            kind,
            payload,
        });
        Ok(sequence)
    }

    /// The global event log.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    /// One thread's events, in global order.
    pub fn thread_events(&self, thread: ThreadId) -> impl Iterator<Item = &Event> {
        self.events
            .iter()
            .filter(move |event| event.thread == thread)
    }

    /// Set one context's initial bytes. A second set for the same context is refused.
    pub fn set_context_bytes(
        &mut self,
        context: ContextId,
        bytes: Vec<u8>,
    ) -> Result<(), BuildError> {
        if self.contexts.iter().any(|entry| entry.context == context) {
            return Err(BuildError::DuplicateContext(context));
        }
        self.contexts.push(ContextBytes { context, bytes });
        Ok(())
    }

    /// The context images.
    pub fn contexts(&self) -> &[ContextBytes] {
        &self.contexts
    }

    /// Append a CPU delta after an existing event.
    pub fn push_delta(&mut self, delta: MemoryDelta) -> Result<(), BuildError> {
        if delta.after.0 >= self.events.len() as u64 {
            return Err(BuildError::DeltaOrder {
                after: delta.after,
                last: self.events.len().checked_sub(1).map(|n| Sequence(n as u64)),
            });
        }
        if let Some(previous) = self.deltas.last()
            && delta.after <= previous.after
        {
            return Err(BuildError::DeltaOrder {
                after: delta.after,
                last: Some(previous.after),
            });
        }
        validate_delta(&delta)?;
        self.deltas.push(delta);
        Ok(())
    }

    /// The deltas, in file order.
    pub fn deltas(&self) -> &[MemoryDelta] {
        &self.deltas
    }

    /// Encode the whole frame.
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Vec::new();
        put_section(&mut body, MANIFEST, &self.manifest_bytes());
        put_section(&mut body, THREADS, &self.thread_bytes());
        put_section(&mut body, EVENTS, &self.event_bytes());
        put_section(&mut body, CONTEXTS, &self.context_bytes());
        put_section(&mut body, DELTAS, &self.delta_bytes());
        put_section(&mut body, END, &[]);

        let total = 20 + body.len() + 8;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&MAGIC);
        put_u16(&mut out, FORMAT_VERSION);
        put_u16(&mut out, 0);
        put_u64(&mut out, total as u64);
        out.extend_from_slice(&body);
        let sum = fnv1a(&out);
        put_u64(&mut out, sum);
        out
    }

    /// Decode a whole frame.
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        if bytes.len() < 20 {
            return Err(DecodeError::cut(0, 20, bytes.len()));
        }
        if bytes[..8] != MAGIC {
            return Err(DecodeError {
                offset: 0,
                kind: DecodeErrorKind::NotAFrame,
            });
        }
        let version = u16::from_le_bytes([bytes[8], bytes[9]]);
        if version != FORMAT_VERSION {
            return Err(DecodeError {
                offset: 8,
                kind: if version < FORMAT_VERSION {
                    DecodeErrorKind::OlderFormat {
                        found: version,
                        current: FORMAT_VERSION,
                    }
                } else {
                    DecodeErrorKind::NewerFormat {
                        found: version,
                        current: FORMAT_VERSION,
                    }
                },
            });
        }
        let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
        if flags != 0 {
            return Err(DecodeError {
                offset: 10,
                kind: DecodeErrorKind::UnknownFlags(flags),
            });
        }
        let total = u64::from_le_bytes(bytes[12..20].try_into().unwrap());
        let total = usize::try_from(total).map_err(|_| DecodeError {
            offset: 12,
            kind: DecodeErrorKind::CountTooLarge,
        })?;
        if total > bytes.len() {
            return Err(DecodeError::cut(20, total, bytes.len()));
        }
        if total < bytes.len() {
            return Err(DecodeError {
                offset: total,
                kind: DecodeErrorKind::TrailingBytes {
                    extra: (bytes.len() - total) as u64,
                },
            });
        }
        if total < 28 {
            return Err(DecodeError::cut(20, 28, total));
        }
        let expected = u64::from_le_bytes(bytes[total - 8..].try_into().unwrap());
        let found = fnv1a(&bytes[..total - 8]);
        if expected != found {
            return Err(DecodeError {
                offset: total - 8,
                kind: DecodeErrorKind::Checksum { expected, found },
            });
        }

        let mut cursor = Cursor::new(&bytes[20..total - 8]);
        let manifest = read_section(&mut cursor, MANIFEST, Manifest::decode)?;
        let threads = read_section(&mut cursor, THREADS, read_threads)?;
        let events = read_section(&mut cursor, EVENTS, |bytes| {
            read_events(bytes, threads.len())
        })?;
        let contexts = read_section(&mut cursor, CONTEXTS, read_contexts)?;
        let deltas = read_section(&mut cursor, DELTAS, |bytes| {
            read_deltas(bytes, events.len())
        })?;
        read_section(&mut cursor, END, |bytes| {
            if bytes.is_empty() {
                Ok(())
            } else {
                Err(DecodeError {
                    offset: 0,
                    kind: DecodeErrorKind::BadDelta("END has a payload"),
                })
            }
        })?;
        if !cursor.is_done() {
            return Err(cursor.error(DecodeErrorKind::BadDelta("bytes after END")));
        }

        Ok(Self {
            manifest,
            threads,
            events,
            contexts,
            deltas,
        })
    }

    /// Write the frame to `path`, which must be inside a lowercase `private/` directory.
    pub fn write(&self, path: &Path) -> Result<(), WriteError> {
        if !is_inside_private(path) {
            return Err(WriteError::NotInsidePrivate);
        }
        let parent = path.parent().ok_or(WriteError::ParentMissing)?;
        let canonical = fs::canonicalize(parent).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => WriteError::ParentMissing,
            kind => WriteError::Io(kind),
        })?;
        if !contains_private(&canonical) {
            return Err(WriteError::NotInsidePrivate);
        }
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(WriteError::Symlink);
        }
        fs::write(path, self.encode()).map_err(|e| WriteError::Io(e.kind()))
    }

    /// Read a frame from `path`.
    pub fn read(path: &Path) -> Result<Self, ReadError> {
        let bytes = fs::read(path).map_err(|e| ReadError::Io(e.kind()))?;
        Self::decode(&bytes).map_err(ReadError::Decode)
    }

    fn manifest_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.manifest.frame_count);
        out.extend_from_slice(&self.manifest.game_build.0);
        put_u32(&mut out, self.manifest.translator_version.0);
        out.push(self.manifest.console.code());
        put_varint(&mut out, self.manifest.switches.len() as u64);
        for (name, value) in &self.manifest.switches {
            put_string(&mut out, name);
            put_string(&mut out, value);
        }
        put_string(&mut out, &self.manifest.adapter);
        put_string(&mut out, &self.manifest.driver);
        out
    }

    fn thread_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.threads.len() as u64);
        for name in &self.threads {
            put_string(&mut out, name);
        }
        out
    }

    fn event_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.events.len() as u64);
        for (index, event) in self.events.iter().enumerate() {
            put_varint(&mut out, index as u64);
            put_varint(&mut out, u64::from(event.thread.0));
            put_u16(&mut out, event.kind.0);
            put_varint(&mut out, event.payload.len() as u64);
            out.extend_from_slice(&event.payload);
        }
        out
    }

    fn context_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.contexts.len() as u64);
        for context in &self.contexts {
            put_varint(&mut out, context.context.0);
            put_varint(&mut out, context.bytes.len() as u64);
            out.extend_from_slice(&context.bytes);
        }
        out
    }

    fn delta_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.deltas.len() as u64);
        for delta in &self.deltas {
            put_varint(&mut out, delta.after.0);
            put_varint(&mut out, delta.ranges.len() as u64);
            for range in &delta.ranges {
                put_varint(&mut out, range.at.0);
                put_varint(&mut out, range.bytes.len() as u64);
                out.extend_from_slice(&range.bytes);
            }
            put_varint(&mut out, delta.card_words.len() as u64);
            for word in &delta.card_words {
                put_varint(&mut out, word.start().0);
                put_varint(&mut out, word.end().0 - word.start().0);
            }
        }
        out
    }
}

impl Manifest {
    fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut cursor = Cursor::new(bytes);
        let frame_count = cursor.varint()?;
        let game_build = BuildHash(cursor.bytes(32)?.try_into().unwrap());
        let translator_version = TranslatorVersion(cursor.u32()?);
        let console_code = cursor.u8()?;
        let console = ConsoleProfile::from_code(console_code).ok_or(DecodeError {
            offset: cursor.at - 1,
            kind: DecodeErrorKind::UnknownConsole(console_code),
        })?;
        let switch_count = cursor.count()?;
        let mut switches = Vec::with_capacity(capacity::<(String, String)>(
            switch_count,
            cursor.remaining(),
        ));
        for _ in 0..switch_count {
            switches.push((cursor.string()?, cursor.string()?));
        }
        let adapter = cursor.string()?;
        let driver = cursor.string()?;
        cursor.expect_end()?;
        Ok(Self {
            frame_count,
            game_build,
            translator_version,
            console,
            switches,
            adapter,
            driver,
        })
    }
}

fn read_threads(bytes: &[u8]) -> Result<Vec<String>, DecodeError> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.count()?;
    let mut threads = Vec::with_capacity(capacity::<String>(count, cursor.remaining()));
    for _ in 0..count {
        threads.push(cursor.string()?);
    }
    cursor.expect_end()?;
    Ok(threads)
}

fn read_events(bytes: &[u8], threads: usize) -> Result<Vec<Event>, DecodeError> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.count()?;
    let mut events = Vec::with_capacity(capacity::<Event>(count, cursor.remaining()));
    for index in 0..count {
        let sequence = cursor.varint()?;
        if sequence != index as u64 {
            return Err(cursor.error(DecodeErrorKind::Sequence {
                expected: index as u64,
                found: sequence,
            }));
        }
        let raw_thread = cursor.varint()?;
        let thread = u32::try_from(raw_thread)
            .ok()
            .filter(|thread| (*thread as usize) < threads)
            .ok_or_else(|| {
                cursor.error(DecodeErrorKind::UnknownThread(
                    u32::try_from(raw_thread).unwrap_or(u32::MAX),
                ))
            })?;
        let kind = EventKind(cursor.u16()?);
        let len = cursor.count()?;
        events.push(Event {
            sequence: Sequence(sequence),
            thread: ThreadId(thread),
            kind,
            payload: cursor.bytes(len)?.to_vec(),
        });
    }
    cursor.expect_end()?;
    Ok(events)
}

fn read_contexts(bytes: &[u8]) -> Result<Vec<ContextBytes>, DecodeError> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.count()?;
    let mut contexts: Vec<ContextBytes> =
        Vec::with_capacity(capacity::<ContextBytes>(count, cursor.remaining()));
    let mut seen = BTreeSet::new();
    for _ in 0..count {
        let context = ContextId(cursor.varint()?);
        if !seen.insert(context.0) {
            return Err(cursor.error(DecodeErrorKind::DuplicateContext(context.0)));
        }
        let len = cursor.count()?;
        contexts.push(ContextBytes {
            context,
            bytes: cursor.bytes(len)?.to_vec(),
        });
    }
    cursor.expect_end()?;
    Ok(contexts)
}

fn read_deltas(bytes: &[u8], events: usize) -> Result<Vec<MemoryDelta>, DecodeError> {
    let mut cursor = Cursor::new(bytes);
    let count = cursor.count()?;
    let mut deltas: Vec<MemoryDelta> =
        Vec::with_capacity(capacity::<MemoryDelta>(count, cursor.remaining()));
    let mut last = None;
    for _ in 0..count {
        let after = Sequence(cursor.varint()?);
        if after.0 >= events as u64 {
            return Err(cursor.error(DecodeErrorKind::DeltaOrder));
        }
        if let Some(previous) = last
            && after <= previous
        {
            return Err(cursor.error(DecodeErrorKind::DeltaOrder));
        }
        last = Some(after);
        let range_count = cursor.count()?;
        let mut ranges =
            Vec::with_capacity(capacity::<MemoryRange>(range_count, cursor.remaining()));
        for _ in 0..range_count {
            let at = GameAddress(cursor.varint()?);
            let len = cursor.count()?;
            ranges.push(MemoryRange {
                at,
                bytes: cursor.bytes(len)?.to_vec(),
            });
        }
        let word_count = cursor.count()?;
        let mut card_words =
            Vec::with_capacity(capacity::<GameRange>(word_count, cursor.remaining()));
        for _ in 0..word_count {
            let at = GameAddress(cursor.varint()?);
            let len = cursor.varint()?;
            let word = GameRange::new(at, len).ok_or_else(|| {
                cursor.error(DecodeErrorKind::BadDelta("card word is empty or overflows"))
            })?;
            card_words.push(word);
        }
        let delta = MemoryDelta {
            after,
            ranges,
            card_words,
        };
        validate_delta_decode(&delta).map_err(|kind| cursor.error(kind))?;
        deltas.push(delta);
    }
    cursor.expect_end()?;
    Ok(deltas)
}

fn validate_delta(delta: &MemoryDelta) -> Result<(), BuildError> {
    let mut last_end = None;
    for range in &delta.ranges {
        if range.bytes.is_empty() {
            return Err(BuildError::BadRange);
        }
        let end = range
            .at
            .0
            .checked_add(range.bytes.len() as u64)
            .ok_or(BuildError::RangeOverflow)?;
        if let Some(previous) = last_end
            && range.at.0 < previous
        {
            return Err(BuildError::BadRange);
        }
        last_end = Some(end);
    }
    let mut last_end = None;
    for word in &delta.card_words {
        let start = word.start().0;
        let end = word.end().0;
        if start % 4 != 0 || (end - start) % 4 != 0 {
            return Err(BuildError::UnalignedCardWord(word.start()));
        }
        if let Some(previous) = last_end
            && start < previous
        {
            return Err(BuildError::BadRange);
        }
        last_end = Some(end);
    }
    Ok(())
}

fn validate_delta_decode(delta: &MemoryDelta) -> Result<(), DecodeErrorKind> {
    validate_delta(delta).map_err(|error| match error {
        BuildError::BadRange => {
            DecodeErrorKind::BadDelta("range is empty, unordered or overlapping")
        }
        BuildError::RangeOverflow => DecodeErrorKind::BadDelta("range overflows"),
        BuildError::UnalignedCardWord(_) => {
            DecodeErrorKind::BadDelta("card word is not 4-byte aligned")
        }
        BuildError::UnknownThread(_) => DecodeErrorKind::BadDelta("unknown thread"),
        BuildError::DuplicateContext(_) => DecodeErrorKind::BadDelta("duplicate context"),
        BuildError::DeltaOrder { .. } => DecodeErrorKind::DeltaOrder,
    })
}

fn read_section<T>(
    cursor: &mut Cursor<'_>,
    expected: u16,
    read: impl FnOnce(&[u8]) -> Result<T, DecodeError>,
) -> Result<T, DecodeError> {
    let tag = cursor.u16()?;
    if tag != expected {
        return Err(cursor.error(DecodeErrorKind::SectionOrder {
            expected,
            found: tag,
        }));
    }
    let len = cursor.count()?;
    let bytes = cursor.bytes(len)?;
    read(bytes)
}

fn put_section(out: &mut Vec<u8>, tag: u16, payload: &[u8]) {
    put_u16(out, tag);
    put_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn put_string(out: &mut Vec<u8>, value: &str) {
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Reserve no more than the bytes left can hold of `T`. A false count must not turn a small
/// file into a huge allocation.
fn capacity<T>(count: usize, remaining: usize) -> usize {
    let size = std::mem::size_of::<T>().max(1);
    count.min(remaining / size)
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Why a frame could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildError {
    UnknownThread(ThreadId),
    DuplicateContext(ContextId),
    DeltaOrder {
        after: Sequence,
        last: Option<Sequence>,
    },
    BadRange,
    RangeOverflow,
    UnalignedCardWord(GameAddress),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for BuildError {}

/// Why a byte stream is not a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeErrorKind {
    Cut { needed: usize, found: usize },
    NotAFrame,
    OlderFormat { found: u16, current: u16 },
    NewerFormat { found: u16, current: u16 },
    UnknownFlags(u16),
    TrailingBytes { extra: u64 },
    Checksum { expected: u64, found: u64 },
    SectionOrder { expected: u16, found: u16 },
    CountTooLarge,
    Truncated,
    Trailing,
    NonCanonicalVarint,
    VarintOverflow,
    InvalidUtf8,
    Sequence { expected: u64, found: u64 },
    UnknownThread(u32),
    DuplicateContext(u64),
    UnknownConsole(u8),
    DeltaOrder,
    BadDelta(&'static str),
}

/// A byte stream that is not a frame, and where reading stopped.
///
/// Preamble errors use a file offset. Errors inside a section use an offset relative to that
/// section's payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError {
    pub offset: usize,
    pub kind: DecodeErrorKind,
}

impl DecodeError {
    fn cut(offset: usize, needed: usize, found: usize) -> Self {
        Self {
            offset,
            kind: DecodeErrorKind::Cut { needed, found },
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at offset {:#x}", self.kind, self.offset)
    }
}

impl std::error::Error for DecodeError {}

/// Why a frame was not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteError {
    NotInsidePrivate,
    Symlink,
    ParentMissing,
    Io(io::ErrorKind),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for WriteError {}

/// Why a frame was not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    Io(io::ErrorKind),
    Decode(DecodeError),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(kind) => write!(f, "I/O error: {kind:?}"),
            Self::Decode(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// A translator version mismatch between a recording and the current binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranslatorMismatch {
    pub recorded: TranslatorVersion,
    pub current: TranslatorVersion,
}

/// Why two arms cannot be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareError {
    GameBuild {
        control: BuildHash,
        test: BuildHash,
    },
    ConsoleProfile {
        control: ConsoleProfile,
        test: ConsoleProfile,
    },
    TranslatorVersion {
        control: TranslatorVersion,
        test: TranslatorVersion,
    },
}

impl fmt::Display for CompareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for CompareError {}

/// Refuse an A/B pair that was not made on the same build, console profile and translator.
/// Switches, adapter, driver and frame count are provenance; they are not compared.
pub fn compare_arms(control: &FrameFile, test: &FrameFile) -> Result<(), CompareError> {
    let left = &control.manifest;
    let right = &test.manifest;
    if left.game_build != right.game_build {
        return Err(CompareError::GameBuild {
            control: left.game_build,
            test: right.game_build,
        });
    }
    if left.console != right.console {
        return Err(CompareError::ConsoleProfile {
            control: left.console,
            test: right.console,
        });
    }
    if left.translator_version != right.translator_version {
        return Err(CompareError::TranslatorVersion {
            control: left.translator_version,
            test: right.translator_version,
        });
    }
    Ok(())
}

/// True when `path` has an exact lowercase `private` component and a file after it.
pub fn is_inside_private(path: &Path) -> bool {
    let mut saw_private = false;
    let mut file_after = false;
    for component in path.components() {
        match component {
            Component::ParentDir => return false,
            Component::Normal(name) => {
                if saw_private {
                    file_after = true;
                }
                if name == "private" {
                    saw_private = true;
                }
            }
            Component::CurDir | Component::Prefix(_) | Component::RootDir => {}
        }
    }
    saw_private && file_after
}

/// True when `path` has an exact lowercase `private` component, even as its last one.
fn contains_private(path: &Path) -> bool {
    let mut saw = false;
    for component in path.components() {
        match component {
            Component::ParentDir => return false,
            Component::Normal(name) if name == "private" => saw = true,
            _ => {}
        }
    }
    saw
}

/// A CPU memory image that applies deltas without overwriting card-written words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryImage {
    base: GameAddress,
    bytes: Vec<u8>,
}

impl MemoryImage {
    /// An image of `bytes` at `base`.
    pub fn new(base: GameAddress, bytes: Vec<u8>) -> Self {
        Self { base, bytes }
    }

    /// The bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Apply one delta, skipping every 4-byte word the card wrote.
    ///
    /// The delta is validated first: a malformed card word must not silently disable the
    /// protection.
    pub fn apply(&mut self, delta: &MemoryDelta) -> Result<MergeReport, MergeError> {
        validate_delta(delta).map_err(|_| MergeError::BadDelta)?;
        let end = self
            .base
            .0
            .checked_add(self.bytes.len() as u64)
            .ok_or(MergeError::OutOfImage)?;
        for range in &delta.ranges {
            let range_end = range
                .at
                .0
                .checked_add(range.bytes.len() as u64)
                .ok_or(MergeError::OutOfImage)?;
            if range.at.0 < self.base.0 || range_end > end {
                return Err(MergeError::OutOfImage);
            }
        }
        for word in &delta.card_words {
            if word.start().0 < self.base.0 || word.end().0 > end {
                return Err(MergeError::OutOfImage);
            }
        }
        let mut protected = BTreeSet::new();
        for word in &delta.card_words {
            let mut at = word.start().0;
            while at < word.end().0 {
                protected.insert(at);
                at += 4;
            }
        }
        let mut report = MergeReport::default();
        let mut words = BTreeSet::new();
        for range in &delta.ranges {
            for (index, byte) in range.bytes.iter().enumerate() {
                let at = range.at.0 + index as u64;
                let word = at & !3;
                if protected.contains(&word) {
                    report.bytes_protected += 1;
                    words.insert(word);
                    if report.first_protected.is_none() {
                        report.first_protected = Some(GameAddress(word));
                    }
                    continue;
                }
                let offset = (at - self.base.0) as usize;
                self.bytes[offset] = *byte;
                report.bytes_written += 1;
            }
        }
        report.words_skipped = words.len() as u64;
        Ok(report)
    }
}

/// What applying a delta did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MergeReport {
    pub bytes_written: u64,
    pub bytes_protected: u64,
    pub words_skipped: u64,
    pub first_protected: Option<GameAddress>,
}

/// Why a delta could not be applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeError {
    OutOfImage,
    BadDelta,
}

impl fmt::Display for MergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for MergeError {}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn is_done(&self) -> bool {
        self.at == self.bytes.len()
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }

    fn error(&self, kind: DecodeErrorKind) -> DecodeError {
        DecodeError {
            offset: self.at,
            kind,
        }
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        let byte = *self
            .bytes
            .get(self.at)
            .ok_or_else(|| self.error(DecodeErrorKind::Truncated))?;
        self.at += 1;
        Ok(byte)
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    fn bytes(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .at
            .checked_add(len)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| {
                self.error(DecodeErrorKind::Cut {
                    needed: len,
                    found: self.remaining(),
                })
            })?;
        let bytes = &self.bytes[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    fn varint(&mut self) -> Result<u64, DecodeError> {
        let start = self.at;
        let mut value = 0u64;
        for index in 0..10 {
            let byte = self.u8()?;
            let low = u64::from(byte & 0x7f);
            if index == 9 && low > 1 {
                return Err(DecodeError {
                    offset: start,
                    kind: DecodeErrorKind::VarintOverflow,
                });
            }
            value |= low << (index * 7);
            if byte & 0x80 == 0 {
                if index > 0 && low == 0 {
                    return Err(DecodeError {
                        offset: start,
                        kind: DecodeErrorKind::NonCanonicalVarint,
                    });
                }
                return Ok(value);
            }
        }
        Err(DecodeError {
            offset: start,
            kind: DecodeErrorKind::VarintOverflow,
        })
    }

    fn count(&mut self) -> Result<usize, DecodeError> {
        let count = self.varint()?;
        let count =
            usize::try_from(count).map_err(|_| self.error(DecodeErrorKind::CountTooLarge))?;
        if count > self.remaining() {
            return Err(self.error(DecodeErrorKind::CountTooLarge));
        }
        Ok(count)
    }

    fn string(&mut self) -> Result<String, DecodeError> {
        let len = self.count()?;
        let bytes = self.bytes(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| DecodeError {
            offset: self.at - len,
            kind: DecodeErrorKind::InvalidUtf8,
        })
    }

    fn expect_end(&mut self) -> Result<(), DecodeError> {
        if self.is_done() {
            Ok(())
        } else {
            Err(self.error(DecodeErrorKind::Trailing))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn manifest(translator: u32) -> Manifest {
        Manifest {
            frame_count: 1,
            game_build: BuildHash([0x42; 32]),
            translator_version: TranslatorVersion(translator),
            console: ConsoleProfile::SeriesX,
            switches: vec![("VICTORY_N3B_RECORD".into(), "1".into())],
            adapter: "synthetic".into(),
            driver: "synthetic".into(),
        }
    }

    fn frame() -> FrameFile {
        let mut frame = FrameFile::new(manifest(12));
        let main = frame.add_thread("main");
        let render = frame.add_thread("render");
        frame
            .push_event(main, EventKind(1), vec![0x00, 0xff])
            .unwrap();
        frame
            .push_event(render, EventKind(2), vec![1, 2, 3])
            .unwrap();
        frame.push_event(main, EventKind(3), Vec::new()).unwrap();
        frame
            .set_context_bytes(ContextId(7), vec![0xaa; 16])
            .unwrap();
        frame
            .push_delta(MemoryDelta {
                after: Sequence(0),
                ranges: vec![MemoryRange {
                    at: GameAddress(0x1000),
                    bytes: vec![1, 2, 3, 4],
                }],
                card_words: vec![],
            })
            .unwrap();
        frame
    }

    fn reseal(mut bytes: Vec<u8>) -> Vec<u8> {
        let total = bytes.len();
        bytes[12..20].copy_from_slice(&(total as u64).to_le_bytes());
        let sum = fnv1a(&bytes[..total - 8]);
        let end = total - 8;
        bytes[end..].copy_from_slice(&sum.to_le_bytes());
        bytes
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir =
                std::env::temp_dir().join(format!("p26-{name}-{}-{nanos}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("private")).unwrap();
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_frame_round_trips() {
        let frame = frame();
        let bytes = frame.encode();
        let decoded = FrameFile::decode(&bytes).unwrap();
        assert_eq!(decoded, frame);
        assert_eq!(decoded.encode(), bytes);
    }

    #[test]
    fn events_keep_global_order_and_thread_views() {
        let frame = frame();
        assert_eq!(
            frame
                .events()
                .iter()
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            [Sequence(0), Sequence(1), Sequence(2)]
        );
        assert_eq!(
            frame
                .thread_events(ThreadId(0))
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            [Sequence(0), Sequence(2)]
        );
        assert_eq!(
            frame
                .thread_events(ThreadId(1))
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            [Sequence(1)]
        );
        assert_eq!(frame.events()[0].payload, [0x00, 0xff]);
    }

    #[test]
    fn an_empty_frame_round_trips() {
        let frame = FrameFile::new(manifest(12));
        let bytes = frame.encode();
        assert_eq!(FrameFile::decode(&bytes).unwrap(), frame);
    }

    #[test]
    fn every_prefix_is_cut() {
        let bytes = frame().encode();
        for cut in 0..bytes.len() {
            assert!(
                matches!(
                    FrameFile::decode(&bytes[..cut]),
                    Err(DecodeError {
                        kind: DecodeErrorKind::Cut { .. },
                        ..
                    })
                ),
                "cut {cut} was not a cut"
            );
        }
    }

    #[test]
    fn older_and_newer_versions_are_refused() {
        let bytes = frame().encode();
        for (version, older) in [(0u16, true), (2, false)] {
            let mut changed = bytes.clone();
            changed[8..10].copy_from_slice(&version.to_le_bytes());
            let error = FrameFile::decode(&changed).unwrap_err();
            if older {
                assert!(matches!(
                    error.kind,
                    DecodeErrorKind::OlderFormat {
                        found: 0,
                        current: FORMAT_VERSION
                    }
                ));
            } else {
                assert!(matches!(
                    error.kind,
                    DecodeErrorKind::NewerFormat {
                        found: 2,
                        current: FORMAT_VERSION
                    }
                ));
            }
        }
    }

    #[test]
    fn magic_flags_checksum_and_trailing_are_refused() {
        let bytes = frame().encode();
        let mut bad_magic = bytes.clone();
        bad_magic[0] ^= 1;
        assert!(matches!(
            FrameFile::decode(&bad_magic),
            Err(DecodeError {
                kind: DecodeErrorKind::NotAFrame,
                ..
            })
        ));

        let mut bad_flags = bytes.clone();
        bad_flags[10] = 1;
        assert!(matches!(
            FrameFile::decode(&bad_flags),
            Err(DecodeError {
                kind: DecodeErrorKind::UnknownFlags(1),
                ..
            })
        ));

        let mut bad_checksum = bytes.clone();
        *bad_checksum.last_mut().unwrap() ^= 1;
        assert!(matches!(
            FrameFile::decode(&bad_checksum),
            Err(DecodeError {
                kind: DecodeErrorKind::Checksum { .. },
                ..
            })
        ));

        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(matches!(
            FrameFile::decode(&trailing),
            Err(DecodeError {
                kind: DecodeErrorKind::TrailingBytes { extra: 1 },
                ..
            })
        ));
    }

    #[test]
    fn contexts_round_trip_and_duplicates_are_refused() {
        let mut frame = FrameFile::new(manifest(12));
        frame
            .set_context_bytes(ContextId(1), vec![1, 2, 3])
            .unwrap();
        assert_eq!(
            frame.set_context_bytes(ContextId(1), vec![4]),
            Err(BuildError::DuplicateContext(ContextId(1)))
        );
        let decoded = FrameFile::decode(&frame.encode()).unwrap();
        assert_eq!(decoded.contexts(), frame.contexts());
    }

    #[test]
    fn a_delta_must_follow_an_event_and_keep_order() {
        let mut frame = FrameFile::new(manifest(12));
        let first = MemoryDelta {
            after: Sequence(0),
            ranges: vec![],
            card_words: vec![],
        };
        assert!(matches!(
            frame.push_delta(first.clone()),
            Err(BuildError::DeltaOrder { .. })
        ));
        let main = frame.add_thread("main");
        frame.push_event(main, EventKind(1), Vec::new()).unwrap();
        frame.push_event(main, EventKind(2), Vec::new()).unwrap();
        frame.push_delta(first.clone()).unwrap();
        assert!(matches!(
            frame.push_delta(first.clone()),
            Err(BuildError::DeltaOrder { .. })
        ));
        let second = MemoryDelta {
            after: Sequence(1),
            ranges: vec![],
            card_words: vec![],
        };
        frame.push_delta(second).unwrap();
        assert!(matches!(
            frame.push_delta(first),
            Err(BuildError::DeltaOrder { .. })
        ));
    }

    #[test]
    fn a_false_count_reserves_only_what_the_bytes_can_hold() {
        assert_eq!(capacity::<MemoryDelta>(1_000_000, 16), 0);
        assert_eq!(capacity::<Event>(100, 400), 10);
        assert_eq!(capacity::<ContextBytes>(100, 0), 0);
    }

    #[test]
    fn a_card_word_is_not_overwritten() {
        let mut image = MemoryImage::new(GameAddress(0x1000), vec![0; 16]);
        let delta = MemoryDelta {
            after: Sequence(0),
            ranges: vec![MemoryRange {
                at: GameAddress(0x1000),
                bytes: vec![0xaa; 16],
            }],
            card_words: vec![GameRange::new(GameAddress(0x1004), 4).unwrap()],
        };
        let report = image.apply(&delta).unwrap();
        assert_eq!(
            image.bytes(),
            &[
                0xaa, 0xaa, 0xaa, 0xaa, 0, 0, 0, 0, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa
            ]
        );
        assert_eq!(report.bytes_written, 12);
        assert_eq!(report.bytes_protected, 4);
        assert_eq!(report.words_skipped, 1);
        assert_eq!(report.first_protected, Some(GameAddress(0x1004)));
    }

    #[test]
    fn a_partial_range_skips_only_the_card_word() {
        let mut image = MemoryImage::new(GameAddress(0x1000), vec![0; 16]);
        let delta = MemoryDelta {
            after: Sequence(0),
            ranges: vec![MemoryRange {
                at: GameAddress(0x1002),
                bytes: vec![0xbb; 8],
            }],
            card_words: vec![GameRange::new(GameAddress(0x1004), 4).unwrap()],
        };
        let report = image.apply(&delta).unwrap();
        assert_eq!(
            image.bytes(),
            &[0, 0, 0xbb, 0xbb, 0, 0, 0, 0, 0xbb, 0xbb, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(report.bytes_written, 4);
        assert_eq!(report.bytes_protected, 4);
        assert_eq!(report.words_skipped, 1);
    }

    #[test]
    fn an_out_of_image_delta_changes_nothing() {
        let mut image = MemoryImage::new(GameAddress(0x1000), vec![0; 16]);
        let delta = MemoryDelta {
            after: Sequence(0),
            ranges: vec![MemoryRange {
                at: GameAddress(0x100f),
                bytes: vec![1, 2, 3, 4],
            }],
            card_words: vec![],
        };
        assert_eq!(image.apply(&delta), Err(MergeError::OutOfImage));
        assert_eq!(image.bytes(), &[0; 16]);
    }

    #[test]
    fn translator_mismatch_is_refused() {
        let control = frame();
        let mut test = frame();
        test.manifest.translator_version = TranslatorVersion(13);
        assert_eq!(
            compare_arms(&control, &test),
            Err(CompareError::TranslatorVersion {
                control: TranslatorVersion(12),
                test: TranslatorVersion(13),
            })
        );
        assert_eq!(compare_arms(&control, &frame()), Ok(()));
        assert_eq!(
            control.manifest.require_translator(TranslatorVersion(13)),
            Err(TranslatorMismatch {
                recorded: TranslatorVersion(12),
                current: TranslatorVersion(13),
            })
        );
    }

    #[test]
    fn build_and_console_mismatch_are_refused() {
        let control = frame();
        let mut build = frame();
        build.manifest.game_build = BuildHash([0x24; 32]);
        assert!(matches!(
            compare_arms(&control, &build),
            Err(CompareError::GameBuild { .. })
        ));
        let mut console = frame();
        console.manifest.console = ConsoleProfile::SeriesS;
        assert!(matches!(
            compare_arms(&control, &console),
            Err(CompareError::ConsoleProfile { .. })
        ));
    }

    #[test]
    fn the_private_path_guard() {
        let folder = Folder::new("guard");
        let inside = folder.0.join("private").join("frame.bin");
        assert!(is_inside_private(&inside));
        frame().write(&inside).unwrap();
        assert_eq!(FrameFile::read(&inside).unwrap(), frame());

        assert!(!is_inside_private(&folder.0.join("frame.bin")));
        assert!(!is_inside_private(
            &folder.0.join("privatex").join("frame.bin")
        ));
        assert!(!is_inside_private(&folder.0.join("private")));
        assert!(!is_inside_private(
            &folder.0.join("private").join("..").join("frame.bin")
        ));
        assert_eq!(
            frame().write(&folder.0.join("frame.bin")),
            Err(WriteError::NotInsidePrivate)
        );
        assert_eq!(
            frame().write(&folder.0.join("private").join("missing").join("frame.bin")),
            Err(WriteError::ParentMissing)
        );
    }

    #[test]
    fn a_bad_section_order_is_refused() {
        let mut bytes = frame().encode();
        bytes[20] = 0;
        let bytes = reseal(bytes);
        assert!(matches!(
            FrameFile::decode(&bytes),
            Err(DecodeError {
                kind: DecodeErrorKind::SectionOrder {
                    expected: MANIFEST,
                    found: 0
                },
                ..
            })
        ));
    }

    #[test]
    fn a_non_canonical_varint_is_refused() {
        assert_eq!(
            Cursor::new(&[0x80, 0x00]).varint(),
            Err(DecodeError {
                offset: 0,
                kind: DecodeErrorKind::NonCanonicalVarint
            })
        );
        assert!(matches!(
            Cursor::new(&[0xff; 10]).varint(),
            Err(DecodeError {
                kind: DecodeErrorKind::VarintOverflow,
                ..
            })
        ));
    }

    #[test]
    fn a_duplicate_context_is_refused_on_decode() {
        let mut payload = Vec::new();
        put_varint(&mut payload, 2);
        for _ in 0..2 {
            put_varint(&mut payload, 1);
            put_varint(&mut payload, 0);
        }
        assert!(matches!(
            read_contexts(&payload),
            Err(DecodeError {
                kind: DecodeErrorKind::DuplicateContext(1),
                ..
            })
        ));
    }

    #[test]
    fn a_delta_order_is_refused_on_decode() {
        let mut payload = Vec::new();
        put_varint(&mut payload, 2);
        put_varint(&mut payload, 1);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0);
        assert!(matches!(
            read_deltas(&payload, 2),
            Err(DecodeError {
                kind: DecodeErrorKind::DeltaOrder,
                ..
            })
        ));
    }

    #[test]
    fn an_unknown_thread_and_a_sequence_mismatch_are_refused() {
        let mut unknown = Vec::new();
        put_varint(&mut unknown, 1);
        put_varint(&mut unknown, 0);
        put_varint(&mut unknown, 1);
        put_u16(&mut unknown, 0);
        put_varint(&mut unknown, 0);
        assert!(matches!(
            read_events(&unknown, 1),
            Err(DecodeError {
                kind: DecodeErrorKind::UnknownThread(1),
                ..
            })
        ));

        let mut sequence = Vec::new();
        put_varint(&mut sequence, 1);
        put_varint(&mut sequence, 1);
        put_varint(&mut sequence, 0);
        put_u16(&mut sequence, 0);
        put_varint(&mut sequence, 0);
        assert!(matches!(
            read_events(&sequence, 1),
            Err(DecodeError {
                kind: DecodeErrorKind::Sequence {
                    expected: 0,
                    found: 1
                },
                ..
            })
        ));
    }

    #[test]
    fn invalid_utf8_and_large_counts_are_refused() {
        let mut invalid = Vec::new();
        put_varint(&mut invalid, 1);
        put_varint(&mut invalid, 1);
        invalid.push(0xff);
        assert!(matches!(
            read_threads(&invalid),
            Err(DecodeError {
                kind: DecodeErrorKind::InvalidUtf8,
                ..
            })
        ));

        assert!(matches!(
            read_threads(&[5]),
            Err(DecodeError {
                kind: DecodeErrorKind::CountTooLarge,
                ..
            })
        ));
    }

    #[test]
    fn an_unknown_console_is_refused() {
        let mut payload = Vec::new();
        put_varint(&mut payload, 1);
        payload.extend_from_slice(&[0; 32]);
        put_u32(&mut payload, 0);
        payload.push(2);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0);
        put_varint(&mut payload, 0);
        assert!(matches!(
            Manifest::decode(&payload),
            Err(DecodeError {
                kind: DecodeErrorKind::UnknownConsole(2),
                ..
            })
        ));
    }

    #[test]
    fn an_unaligned_card_word_is_refused() {
        let delta = MemoryDelta {
            after: Sequence(0),
            ranges: vec![MemoryRange {
                at: GameAddress(0x1000),
                bytes: vec![1; 8],
            }],
            card_words: vec![GameRange::new(GameAddress(0x1002), 4).unwrap()],
        };
        let mut image = MemoryImage::new(GameAddress(0x1000), vec![0; 8]);
        assert_eq!(image.apply(&delta), Err(MergeError::BadDelta));
        assert_eq!(image.bytes(), &[0; 8]);

        let mut frame = FrameFile::new(manifest(12));
        let main = frame.add_thread("main");
        frame.push_event(main, EventKind(1), Vec::new()).unwrap();
        assert_eq!(
            frame.push_delta(delta),
            Err(BuildError::UnalignedCardWord(GameAddress(0x1002)))
        );
    }

    #[test]
    fn private_case_and_a_symlinked_private_are_refused() {
        let folder = Folder::new("case");
        assert!(!is_inside_private(
            &folder.0.join("PRIVATE").join("frame.bin")
        ));
        assert_eq!(
            frame().write(&folder.0.join("PRIVATE").join("frame.bin")),
            Err(WriteError::NotInsidePrivate)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_private_that_is_a_symlink_is_refused() {
        use std::os::unix::fs::symlink;

        let folder = Folder::new("symlink");
        let outside = folder.0.join("outside");
        fs::create_dir(&outside).unwrap();
        let private = folder.0.join("private");
        fs::remove_dir(&private).unwrap();
        symlink(&outside, &private).unwrap();
        assert!(is_inside_private(&private.join("frame.bin")));
        assert_eq!(
            frame().write(&private.join("frame.bin")),
            Err(WriteError::NotInsidePrivate)
        );
    }
}
