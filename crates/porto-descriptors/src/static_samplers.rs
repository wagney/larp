//! The sorted table of static samplers (piece P10, part of N5; porto#478).
//!
//! A static sampler's place in a root signature must be the same in every
//! process, or a cache keyed on the signature's bytes recompiles everything
//! behind it (porto ADR 0041, section 3). The place is therefore never the
//! order a sampler was first met in: it is the sampler's position in a
//! table sorted by the sampler's own description, built once when the
//! shaders are translated and only read at runtime (ADR 0041, section 1).
//!
//! - [`SamplerState`] is one sampler's description: the fields of a static
//!   sampler that say how it samples, as plain numbers. Where a signature
//!   binds it (register, space, stage) is not part of it.
//! - [`SamplerTable::build`] sorts and deduplicates, so two processes that
//!   meet the same samplers in any order build the same table.
//! - [`SamplerTable::persist`] writes the table at translation, atomically,
//!   and leaves an identical file untouched; [`SamplerTable::load`] reads it
//!   at runtime and refuses a truncated, damaged, older or newer file.
//! - [`SamplerTable::place`] gives a sampler's place, or [`Missing`] with the
//!   sampler's key: a sampler met at runtime that the table lacks changes
//!   nothing (the caller keeps that pipeline out of the native cache).
//!
//! Pure Rust and std only: no graphics API type enters (ADR 0037). Written
//! for Porto from ADR 0041's text; no code is adapted from another source.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// The file's first four bytes.
pub const MAGIC: [u8; 4] = *b"PSST";
/// The file format this code writes and reads. A file of another version is
/// refused, never converted.
pub const VERSION: u32 = 1;
/// Bytes of one sampler in the file and in a key.
pub const KEY_BYTES: usize = 40;
/// Magic, version and count.
const HEADER_BYTES: usize = 12;
/// The checksum after the entries.
const CHECKSUM_BYTES: usize = 8;

/// One static sampler's description: how it samples, in the order of a
/// D3D12 static sampler description's own fields (ADR 0041, section 1).
///
/// - **Left out, on purpose:** where a signature binds the sampler (shader
///   register, register space, visibility). The layout carries the register
///   (each stage's samplers by register) and the visibility (the stage), so
///   two signatures that bind one sampler differently share its entry in
///   the table and still get different layouts.
/// - **Not covered by version 1:** the flags of the newer description
///   (integer border colour, non-normalized coordinates). Two samplers that
///   differ only there would share an entry; adding them changes the key's
///   size, so it needs a new [`VERSION`].
/// - **Floats as their bits, as given:** equal descriptions are equal byte
///   for byte and the order is total. `0.0` and `-0.0`, or two NaNs with
///   different payloads, are different entries: still deterministic, one
///   entry more than the graphics API would need.
///
/// The derived order is the table's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SamplerState {
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias_bits: u32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: u32,
    pub min_lod_bits: u32,
    pub max_lod_bits: u32,
}

impl SamplerState {
    /// The description, with its three floats as given.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        filter: u32,
        address: [u32; 3],
        mip_lod_bias: f32,
        max_anisotropy: u32,
        comparison_func: u32,
        border_color: u32,
        min_lod: f32,
        max_lod: f32,
    ) -> Self {
        Self {
            filter,
            address_u: address[0],
            address_v: address[1],
            address_w: address[2],
            mip_lod_bias_bits: mip_lod_bias.to_bits(),
            max_anisotropy,
            comparison_func,
            border_color,
            min_lod_bits: min_lod.to_bits(),
            max_lod_bits: max_lod.to_bits(),
        }
    }

    fn fields(&self) -> [u32; 10] {
        [
            self.filter,
            self.address_u,
            self.address_v,
            self.address_w,
            self.mip_lod_bias_bits,
            self.max_anisotropy,
            self.comparison_func,
            self.border_color,
            self.min_lod_bits,
            self.max_lod_bits,
        ]
    }

    /// The sampler's key: its ten fields, little-endian, in field order.
    pub fn key(&self) -> [u8; KEY_BYTES] {
        let mut key = [0; KEY_BYTES];
        for (chunk, field) in key.chunks_exact_mut(4).zip(self.fields()) {
            chunk.copy_from_slice(&field.to_le_bytes());
        }
        key
    }

    fn from_key(key: &[u8]) -> Self {
        let mut f = [0u32; 10];
        for (field, chunk) in f.iter_mut().zip(key.chunks_exact(4)) {
            *field = u32::from_le_bytes(chunk.try_into().expect("4 bytes"));
        }
        Self {
            filter: f[0],
            address_u: f[1],
            address_v: f[2],
            address_w: f[3],
            mip_lod_bias_bits: f[4],
            max_anisotropy: f[5],
            comparison_func: f[6],
            border_color: f[7],
            min_lod_bits: f[8],
            max_lod_bits: f[9],
        }
    }
}

/// A sampler the table does not hold, named by its key in hex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Missing(pub SamplerState);

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "static sampler missing from the table, key ")?;
        for byte in self.0.key() {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Missing {}

/// Why a table file was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum FileError {
    /// Fewer bytes than a header and a checksum.
    TooShort(usize),
    /// Not a sampler table.
    BadMagic,
    /// A version this code does not read; older and newer are both refused.
    Version(u32),
    /// The length does not match the count in the header.
    Length { expected: usize, found: usize },
    /// The checksum does not match the bytes.
    Checksum,
    /// The entries are not strictly ascending: not a table this code wrote.
    NotSorted,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FileError::TooShort(n) => write!(f, "sampler table of {n} bytes is too short"),
            FileError::BadMagic => write!(f, "not a sampler table"),
            FileError::Version(v) => {
                write!(f, "sampler table version {v}, this build reads {VERSION}")
            }
            FileError::Length { expected, found } => {
                write!(
                    f,
                    "sampler table of {found} bytes, its header says {expected}"
                )
            }
            FileError::Checksum => write!(f, "sampler table checksum does not match"),
            FileError::NotSorted => write!(f, "sampler table entries are not sorted"),
        }
    }
}

impl std::error::Error for FileError {}

/// What [`SamplerTable::persist`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persisted {
    /// The file was written.
    Written,
    /// The file already held these bytes and was not touched.
    Unchanged,
}

/// Every static sampler, sorted by [`SamplerState`]'s order, each once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplerTable {
    samplers: Vec<SamplerState>,
    /// The file's checksum, computed once when the table is made.
    checksum: u64,
}

impl Default for SamplerTable {
    fn default() -> Self {
        Self::from_sorted(Vec::new())
    }
}

impl SamplerTable {
    /// The table of the samplers met, in whatever order they were met.
    pub fn build(met: impl IntoIterator<Item = SamplerState>) -> Self {
        let mut samplers: Vec<SamplerState> = met.into_iter().collect();
        samplers.sort_unstable();
        samplers.dedup();
        Self::from_sorted(samplers)
    }

    pub fn len(&self) -> usize {
        self.samplers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samplers.is_empty()
    }

    pub fn samplers(&self) -> &[SamplerState] {
        &self.samplers
    }

    /// The sampler's place in the table.
    pub fn place(&self, sampler: &SamplerState) -> Result<u32, Missing> {
        let at = self
            .samplers
            .binary_search(sampler)
            .map_err(|_| Missing(*sampler))?;
        Ok(u32::try_from(at).expect("a table under 2^32 samplers"))
    }

    /// The table's identity: the checksum its file ends with. A layout
    /// carries it, so places mean the same samplers only with this table.
    pub fn checksum(&self) -> u64 {
        self.checksum
    }

    /// The table of samplers already sorted and unique, with its checksum.
    fn from_sorted(samplers: Vec<SamplerState>) -> Self {
        let mut table = Self {
            samplers,
            checksum: 0,
        };
        table.checksum = fnv1a(&table.body());
        table
    }

    /// Magic, version, count and keys: the file without its checksum.
    fn body(&self) -> Vec<u8> {
        let count = u32::try_from(self.samplers.len()).expect("a table under 2^32 samplers");
        let mut bytes = Vec::with_capacity(file_len(self.samplers.len()));
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
        for sampler in &self.samplers {
            bytes.extend_from_slice(&sampler.key());
        }
        bytes
    }

    /// The file's bytes: magic, version, count, each key, then an FNV-1a
    /// checksum of everything before it. All little-endian.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.body();
        bytes.extend_from_slice(&self.checksum.to_le_bytes());
        bytes
    }

    /// The table these bytes hold, or why they are refused.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FileError> {
        if bytes.len() < HEADER_BYTES + CHECKSUM_BYTES {
            return Err(FileError::TooShort(bytes.len()));
        }
        if bytes[..4] != MAGIC {
            return Err(FileError::BadMagic);
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes"));
        if version != VERSION {
            return Err(FileError::Version(version));
        }
        let count = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")) as usize;
        let expected = count
            .checked_mul(KEY_BYTES)
            .and_then(|n| n.checked_add(HEADER_BYTES + CHECKSUM_BYTES))
            .unwrap_or(usize::MAX);
        if bytes.len() != expected {
            return Err(FileError::Length {
                expected,
                found: bytes.len(),
            });
        }
        let (body, sum) = bytes.split_at(bytes.len() - CHECKSUM_BYTES);
        if fnv1a(body) != u64::from_le_bytes(sum.try_into().expect("8 bytes")) {
            return Err(FileError::Checksum);
        }
        let samplers: Vec<SamplerState> = body[HEADER_BYTES..]
            .chunks_exact(KEY_BYTES)
            .map(SamplerState::from_key)
            .collect();
        if samplers.windows(2).any(|w| w[0] >= w[1]) {
            return Err(FileError::NotSorted);
        }
        Ok(Self::from_sorted(samplers))
    }

    /// At translation: writes the table to `path`, through a temporary file
    /// beside it and a rename, so a reader never sees half a file. A file
    /// that already holds these bytes is left untouched, its time included;
    /// a file with other bytes is replaced. No `sync_all`: after a power
    /// loss the file may be cut short, and [`SamplerTable::load`] refuses it.
    ///
    /// **One writer per path:** the translation run. Each call writes its
    /// own temporary file (process id and a per-call counter, created new),
    /// so two calls never write the same temporary; but two renames onto
    /// one path can still fail on Windows, so the caller must not persist
    /// one path from two threads or processes at once.
    pub fn persist(&self, path: &Path) -> io::Result<Persisted> {
        let bytes = self.to_bytes();
        match fs::read(path) {
            Ok(old) if old == bytes => return Ok(Persisted::Unchanged),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let temp = new_temp(path, &bytes)?;
        fs::rename(&temp, path).inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })?;
        Ok(Persisted::Written)
    }

    /// At runtime: reads the table at `path`, read-only.
    pub fn load(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        Self::from_bytes(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// The per-call counter in temporary names.
static CALLS: AtomicU64 = AtomicU64::new(0);

/// Tries a temporary name beside `path` at a time (process id and a
/// per-call counter) and writes `bytes` to the first one that does not
/// exist yet. A name left by a process that died before its rename (a pid
/// reused) is skipped, never removed: it is not this call's file.
fn new_temp(path: &Path, bytes: &[u8]) -> io::Result<std::path::PathBuf> {
    const TRIES: u32 = 64;
    for _ in 0..TRIES {
        let call = CALLS.fetch_add(1, Ordering::Relaxed);
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}.{call}.tmp", std::process::id()));
        let temp = std::path::PathBuf::from(name);
        match write_new(&temp, bytes) {
            Ok(()) => return Ok(temp),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                // This call created the file and failed while writing it.
                let _ = fs::remove_file(&temp);
                return Err(e);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{TRIES} temporary names beside the table are all taken"),
    ))
}

/// Writes `bytes` to a file that must not exist yet.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(bytes)
}

fn file_len(count: usize) -> usize {
    HEADER_BYTES + count * KEY_BYTES + CHECKSUM_BYTES
}

/// 64-bit FNV-1a: a checksum against damage, not a defence against tampering.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(filter: u32, max_lod: f32) -> SamplerState {
        SamplerState::new(filter, [1, 1, 3], 0.0, 16, 0, 0, 0.0, max_lod)
    }

    fn some() -> Vec<SamplerState> {
        vec![
            sampler(0x55, f32::MAX),
            sampler(0x15, 0.0),
            sampler(0x55, 4.0),
            sampler(0x00, f32::MAX),
        ]
    }

    #[test]
    fn the_order_met_does_not_change_the_table() {
        let forward = SamplerTable::build(some());
        let backward = SamplerTable::build(some().into_iter().rev());
        assert_eq!(forward, backward);
        assert_eq!(forward.to_bytes(), backward.to_bytes());
    }

    #[test]
    fn a_sampler_met_twice_is_in_the_table_once() {
        let mut met = some();
        met.extend(some());
        assert_eq!(SamplerTable::build(met).len(), 4);
    }

    #[test]
    fn places_follow_the_sorted_order() {
        let table = SamplerTable::build(some());
        for (at, s) in table.samplers().iter().enumerate() {
            assert_eq!(table.place(s), Ok(at as u32));
        }
        assert!(table.samplers().windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn a_sampler_missing_from_the_table_is_named_by_its_key() {
        let table = SamplerTable::build(some());
        let absent = sampler(0x94, 1.0);
        let missing = table.place(&absent).unwrap_err();
        assert_eq!(missing, Missing(absent));
        let text = missing.to_string();
        let hex: String = absent.key().iter().map(|b| format!("{b:02x}")).collect();
        assert!(text.ends_with(&hex), "{text}");
    }

    #[test]
    fn the_bytes_round_trip() {
        let table = SamplerTable::build(some());
        assert_eq!(SamplerTable::from_bytes(&table.to_bytes()), Ok(table));
        let empty = SamplerTable::default();
        assert_eq!(SamplerTable::from_bytes(&empty.to_bytes()), Ok(empty));
    }

    #[test]
    fn a_truncated_file_is_refused() {
        let bytes = SamplerTable::build(some()).to_bytes();
        for cut in [0, 5, HEADER_BYTES, bytes.len() - 1, bytes.len() - KEY_BYTES] {
            assert!(
                SamplerTable::from_bytes(&bytes[..cut]).is_err(),
                "a file cut at {cut} bytes was read"
            );
        }
        assert_eq!(
            SamplerTable::from_bytes(&bytes[..bytes.len() - 1]),
            Err(FileError::Length {
                expected: bytes.len(),
                found: bytes.len() - 1
            })
        );
    }

    #[test]
    fn an_older_or_newer_file_is_refused() {
        let mut bytes = SamplerTable::build(some()).to_bytes();
        for version in [0, VERSION + 1] {
            bytes[4..8].copy_from_slice(&version.to_le_bytes());
            assert_eq!(
                SamplerTable::from_bytes(&bytes),
                Err(FileError::Version(version))
            );
        }
    }

    #[test]
    fn a_damaged_or_foreign_file_is_refused() {
        let bytes = SamplerTable::build(some()).to_bytes();
        let mut flipped = bytes.clone();
        flipped[HEADER_BYTES + 3] ^= 1;
        assert_eq!(SamplerTable::from_bytes(&flipped), Err(FileError::Checksum));
        let mut foreign = bytes.clone();
        foreign[0] = b'X';
        assert_eq!(SamplerTable::from_bytes(&foreign), Err(FileError::BadMagic));
    }

    #[test]
    fn entries_out_of_order_are_refused() {
        let table = SamplerTable::build(some());
        let mut body = Vec::new();
        body.extend_from_slice(&MAGIC);
        body.extend_from_slice(&VERSION.to_le_bytes());
        body.extend_from_slice(&(table.len() as u32).to_le_bytes());
        for s in table.samplers().iter().rev() {
            body.extend_from_slice(&s.key());
        }
        let sum = fnv1a(&body);
        body.extend_from_slice(&sum.to_le_bytes());
        assert_eq!(SamplerTable::from_bytes(&body), Err(FileError::NotSorted));
    }

    /// A fresh folder, removed when dropped, also when the test fails.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir()
                .join(format!("p10-unit-{name}-{}-{nanos}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_identical_file_is_left_untouched() {
        let dir = Folder::new("same");
        let path = dir.0.join("samplers.bin");
        let table = SamplerTable::build(some());
        assert_eq!(table.persist(&path).unwrap(), Persisted::Written);
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(table.persist(&path).unwrap(), Persisted::Unchanged);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
        assert_eq!(SamplerTable::load(&path).unwrap(), table);
    }

    #[test]
    fn a_file_with_another_table_is_replaced() {
        let dir = Folder::new("other");
        let path = dir.0.join("samplers.bin");
        let old = SamplerTable::build(some().into_iter().take(2));
        assert_eq!(old.persist(&path).unwrap(), Persisted::Written);
        let new = SamplerTable::build(some());
        assert_eq!(new.persist(&path).unwrap(), Persisted::Written);
        assert_eq!(SamplerTable::load(&path).unwrap(), new);
        let leftovers = fs::read_dir(&dir.0).unwrap().count();
        assert_eq!(leftovers, 1, "a temporary file was left beside the table");
    }

    #[test]
    fn threads_persisting_one_path_never_share_a_temporary_file() {
        // One writer per path is the contract; this checks that breaking
        // it cannot leave a damaged table or a stray temporary behind.
        let table = SamplerTable::build(some());
        for round in 0..16 {
            let dir = Folder::new(&format!("threads{round}"));
            let path = dir.0.join("samplers.bin");
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        let result = table.persist(&path);
                        // Two renames onto one path may fail on Windows;
                        // elsewhere every call must succeed.
                        #[cfg(unix)]
                        assert!(result.is_ok(), "{result:?}");
                        #[cfg(not(unix))]
                        let _ = result;
                    });
                }
            });
            assert_eq!(SamplerTable::load(&path).unwrap(), table);
            let left = fs::read_dir(&dir.0).unwrap().count();
            assert_eq!(left, 1, "a temporary file was left in round {round}");
        }
    }

    #[test]
    fn a_temporary_left_by_a_dead_process_is_skipped_not_removed() {
        let dir = Folder::new("stale");
        let path = dir.0.join("samplers.bin");
        // The next names this process would pick, as a dead process with
        // the same pid would have left them (fewer than the tries).
        let next = CALLS.load(Ordering::Relaxed);
        let mut stale = Vec::new();
        for n in next..next + 16 {
            let p = dir
                .0
                .join(format!("samplers.bin.{}.{n}.tmp", std::process::id()));
            fs::write(&p, b"stale").unwrap();
            stale.push(p);
        }
        let table = SamplerTable::build(some());
        assert_eq!(table.persist(&path).unwrap(), Persisted::Written);
        assert_eq!(SamplerTable::load(&path).unwrap(), table);
        assert!(stale.iter().all(|p| fs::read(p).unwrap() == b"stale"));
    }

    #[test]
    fn a_path_that_cannot_be_read_is_an_error_not_a_write() {
        let dir = Folder::new("unreadable");
        // A folder where the file should be: reading it fails with an error
        // other than NotFound, and persist must not try to write past it.
        let path = dir.0.join("samplers.bin");
        fs::create_dir_all(&path).unwrap();
        assert!(SamplerTable::build(some()).persist(&path).is_err());
        assert!(path.is_dir());
    }

    #[test]
    fn floats_are_kept_as_their_bits() {
        let plus = SamplerState::new(0x55, [1, 1, 1], 0.0, 16, 0, 0, 0.0, 1.0);
        let minus = SamplerState::new(0x55, [1, 1, 1], -0.0, 16, 0, 0, 0.0, 1.0);
        assert_ne!(plus, minus);
        assert_eq!(SamplerTable::build([plus, minus, plus]).len(), 2);
    }
}
