//! The shared ring file: message bodies that local clients read straight from
//! a file instead of receiving them over the socket.
//!
//! A daemon serving its local Unix socket (see [`crate::local`]) can write
//! every pushed message once into a fixed-size circular file and push each
//! local stream only where the message sits (`{"type":"messages_ref"}`, see
//! [`crate::ws`]). A room message pushed to 128 members is written once and
//! read 128 times from the operating system's page cache, instead of being
//! sent 128 times through the kernel's socket buffers.
//!
//! The daemon is the file's only writer: it has already checked the sender's
//! signature, the room's membership and the message's order, exactly as for a
//! message sent inline. A client only reads, with ordinary positional reads
//! (no memory mapping, so no `unsafe`), and only the records the daemon
//! pointed it at. Nothing about delivery changes: pushed mail is leased and
//! acknowledged by id as before.
//!
//! # Format
//!
//! All integers are little-endian.
//!
//! The file starts with a [`HEADER_LEN`]-byte header:
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 8 | magic `MCRING01` |
//! | 8 | 4 | format version, [`FORMAT_VERSION`] |
//! | 12 | 4 | reserved, zero |
//! | 16 | 8 | generation: a random number chosen when the file is created |
//! | 24 | 8 | capacity of the data area in bytes |
//!
//! The data area follows and is used as a ring. A record is
//! [`RECORD_HEADER_LEN`] bytes of header, then the payload (one message's wire
//! JSON), padded to a multiple of 8:
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 4 | record magic `MCR1` |
//! | 4 | 4 | payload length |
//! | 8 | 8 | message id |
//! | 16 | 8 | checksum of length, id and payload (see [`checksum`]) |
//!
//! A record never wraps: one that would run past the end of the data area
//! starts again at its beginning, and the bytes it skipped are never read. A
//! [`RingRef`] names a record by its *position*, the count of data-area bytes
//! the writer had used before it, so `position % capacity` is where it starts
//! and `position + capacity` is the count at which the writer begins to
//! overwrite it.
//!
//! # Reading safely
//!
//! A reader can lose a race with the writer: the record it was pointed at may
//! have been overwritten (the ring went round) or be half rewritten while it
//! reads. Both show up as a wrong magic, length, id or checksum, which
//! [`RingReader::read`] reports as [`RingError::Stale`]. The client then drops
//! the whole push and reconnects without the ring, and the daemon, which never
//! had that push acknowledged, sends the messages again inline. A record is
//! never trusted without its checksum, and a payload is never longer than the
//! reference says.
//!
//! # Example
//!
//! ```
//! use mentischat::ring::{RingReader, RingWriter, MIN_CAPACITY};
//!
//! let dir = tempfile::tempdir().unwrap();
//! let path = dir.path().join("demo.ring");
//! let writer = RingWriter::create(&path, MIN_CAPACITY, 7).unwrap();
//! let refs = writer.append(&[(1, br#"{"id":"1"}"#.as_slice())]).unwrap();
//!
//! let reader = RingReader::open(&path, 7, None).unwrap();
//! assert_eq!(reader.read(&refs[0]).unwrap(), br#"{"id":"1"}"#);
//! ```

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

/// Bytes of the file header that precedes the data area.
pub const HEADER_LEN: u64 = 4096;

/// Bytes of the header in front of each record's payload.
pub const RECORD_HEADER_LEN: u64 = 24;

/// The format version written to, and required in, the header.
pub const FORMAT_VERSION: u32 = 1;

/// The smallest data area [`RingWriter::create`] accepts: 64 KiB.
pub const MIN_CAPACITY: u64 = 64 * 1024;

/// The largest data area [`RingWriter::create`] accepts: 4 GiB.
pub const MAX_CAPACITY: u64 = 4 << 30;

const FILE_MAGIC: &[u8; 8] = b"MCRING01";
const RECORD_MAGIC: &[u8; 4] = b"MCR1";

/// Where one record is: what a `messages_ref` push carries for each message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingRef {
    /// Data-area bytes the writer had used before this record (see the
    /// [module docs](self)).
    pub pos: u64,
    /// Payload length in bytes.
    pub len: u32,
    /// The message's id, also stored in the record.
    pub id: u64,
}

impl RingRef {
    /// The `[pos, len, id]` triple a `messages_ref` frame carries.
    ///
    /// ```
    /// use mentischat::ring::RingRef;
    ///
    /// let r = RingRef { pos: 64, len: 10, id: 9 };
    /// assert_eq!(r.to_json(), serde_json::json!([64, 10, 9]));
    /// assert_eq!(RingRef::from_json(&r.to_json()), Some(r));
    /// ```
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!([self.pos, self.len, self.id])
    }

    /// Read a `[pos, len, id]` triple; `None` for anything else.
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let [pos, len, id] = value.as_array()?.as_slice() else {
            return None;
        };
        Some(Self {
            pos: pos.as_u64()?,
            len: u32::try_from(len.as_u64()?).ok()?,
            id: id.as_u64()?,
        })
    }
}

/// Why a ring could not be opened or a record not read.
#[derive(Debug)]
pub enum RingError {
    /// The file could not be opened or read.
    Io(io::Error),
    /// The file is not a ring this build can read: the reason says which
    /// check failed (magic, version, capacity, size, owner or kind).
    NotARing(&'static str),
    /// The file is a ring from another run of the daemon.
    Generation {
        /// The generation the daemon announced.
        expected: u64,
        /// The generation in the file.
        found: u64,
    },
    /// The reference does not fit this ring (outside the data area,
    /// misaligned, or longer than a record can be).
    BadRef,
    /// The record was overwritten, or is being rewritten, since the daemon
    /// pointed at it.
    Stale,
}

impl std::fmt::Display for RingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "ring file: {e}"),
            Self::NotARing(why) => write!(f, "not a mentischat ring file: {why}"),
            Self::Generation { expected, found } => write!(
                f,
                "ring file is from another daemon run (generation {found}, expected {expected})"
            ),
            Self::BadRef => f.write_str("ring reference is outside the ring"),
            Self::Stale => f.write_str("ring record was overwritten before it was read"),
        }
    }
}

impl std::error::Error for RingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for RingError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// The largest payload a ring of `capacity` bytes stores: a quarter of the
/// data area less a record header, so one big message cannot push out the
/// whole ring at once. A larger message is sent inline.
///
/// ```
/// use mentischat::ring::{max_payload, MIN_CAPACITY};
///
/// assert_eq!(max_payload(MIN_CAPACITY), 16 * 1024 - 24);
/// ```
pub const fn max_payload(capacity: u64) -> usize {
    (capacity / 4 - RECORD_HEADER_LEN) as usize
}

/// Bytes a record of `len` payload bytes takes in the data area.
pub(crate) const fn record_size(len: u64) -> u64 {
    (RECORD_HEADER_LEN + len + 7) & !7
}

/// The record checksum: FNV-1a 64 steps over 8-byte little-endian words of
/// the length, the id and the payload (its last word padded with zeros), so
/// a 32 KiB record costs about 4,000 multiplications rather than 32,000. It
/// catches a record that was overwritten or torn, not a deliberate forgery:
/// the file is the daemon's, mode 0600 in a 0700 folder, and messages carry
/// their own signatures.
///
/// ```
/// use mentischat::ring::checksum;
///
/// assert_ne!(checksum(3, 1, b"abc"), checksum(3, 2, b"abc"));
/// assert_ne!(checksum(3, 1, b"abc"), checksum(3, 1, b"abd"));
/// assert_ne!(checksum(8, 1, b"12345678"), checksum(8, 1, b"12345679"));
/// ```
pub fn checksum(len: u32, id: u64, payload: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let step = |hash: u64, word: u64| (hash ^ word).wrapping_mul(PRIME);
    let mut hash = step(step(OFFSET, u64::from(len)), id);
    let (words, rest) = payload.as_chunks::<8>();
    for word in words {
        hash = step(hash, u64::from_le_bytes(*word));
    }
    if !rest.is_empty() {
        let mut last = [0u8; 8];
        last[..rest.len()].copy_from_slice(rest);
        hash = step(hash, u64::from_le_bytes(last));
    }
    hash
}

/// The daemon's side: creates the file and appends records.
#[derive(Debug)]
pub struct RingWriter {
    file: File,
    path: PathBuf,
    generation: u64,
    capacity: u64,
    /// Data-area bytes used so far (the next record's position, before any
    /// skip to the start).
    written: Mutex<u64>,
}

impl RingWriter {
    /// Create (or replace) the ring at `path` with a data area of `capacity`
    /// bytes, stamped with `generation`.
    ///
    /// A file already at `path` is removed first, and the new one is created
    /// exclusively with mode 0600, so a planted symbolic link is not followed.
    /// The file is sized at once but sparse: it uses disk only as it fills.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] for a capacity outside
    /// [`MIN_CAPACITY`]..=[`MAX_CAPACITY`] or not a multiple of 8, else the
    /// error from creating, sizing or writing the file.
    pub fn create(path: &Path, capacity: u64, generation: u64) -> io::Result<Self> {
        if !(MIN_CAPACITY..=MAX_CAPACITY).contains(&capacity) || !capacity.is_multiple_of(8) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("ring capacity must be a multiple of 8 from {MIN_CAPACITY} to {MAX_CAPACITY} bytes"),
            ));
        }
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.set_len(HEADER_LEN + capacity)?;
        let mut header = [0u8; 32];
        header[..8].copy_from_slice(FILE_MAGIC);
        header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        header[16..24].copy_from_slice(&generation.to_le_bytes());
        header[24..32].copy_from_slice(&capacity.to_le_bytes());
        file.write_all_at(&header, 0)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
            generation,
            capacity,
            written: Mutex::new(0),
        })
    }

    /// Where the file is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The generation stamped in the header.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The data area's size in bytes.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// The largest payload this ring stores (see [`max_payload`]).
    pub fn max_payload(&self) -> usize {
        max_payload(self.capacity)
    }

    /// Data-area bytes used so far, wrapped or not.
    pub fn written(&self) -> u64 {
        *self.written.lock()
    }

    /// Whether the record at `pos` is still intact: the writer has not yet
    /// come round to it again.
    ///
    /// ```
    /// use mentischat::ring::{RingWriter, MIN_CAPACITY};
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let ring = RingWriter::create(&dir.path().join("r"), MIN_CAPACITY, 1).unwrap();
    /// let first = ring.append(&[(1, b"x".as_slice())]).unwrap()[0];
    /// assert!(ring.is_live(first.pos));
    /// let big = vec![b'y'; ring.max_payload()];
    /// for id in 2..8 {
    ///     ring.append(&[(id, big.as_slice())]).unwrap();
    /// }
    /// assert!(!ring.is_live(first.pos));
    /// ```
    pub fn is_live(&self, pos: u64) -> bool {
        self.written() <= pos.saturating_add(self.capacity)
    }

    /// Append one record per `(id, payload)`, in order, and return where each
    /// went. Records next to each other are written with one system call.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] when a payload is longer than
    /// [`max_payload`](Self::max_payload); nothing is written then. Else the
    /// error from writing the file, after which the space is spent and no
    /// reference is returned.
    pub fn append(&self, items: &[(u64, &[u8])]) -> io::Result<Vec<RingRef>> {
        let max = self.max_payload();
        if items.iter().any(|(_, payload)| payload.len() > max) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("a ring record holds at most {max} bytes"),
            ));
        }
        let mut refs = Vec::with_capacity(items.len());
        let mut written = self.written.lock();
        let mut pos = *written;
        // The run of records being built, and where in the data area it starts.
        let mut run: Vec<u8> = Vec::new();
        let mut run_start = pos % self.capacity;
        let mut result = Ok(());
        for (id, payload) in items {
            let len = payload.len() as u64;
            let size = record_size(len);
            let offset = pos % self.capacity;
            if offset + size > self.capacity {
                // No room before the end: flush, then start over at zero.
                if result.is_ok() {
                    result = self.write_run(&run, run_start);
                }
                run.clear();
                pos += self.capacity - offset;
                run_start = 0;
            }
            let len32 = len as u32;
            run.extend_from_slice(RECORD_MAGIC);
            run.extend_from_slice(&len32.to_le_bytes());
            run.extend_from_slice(&id.to_le_bytes());
            run.extend_from_slice(&checksum(len32, *id, payload).to_le_bytes());
            run.extend_from_slice(payload);
            run.resize(run.len() + (size - RECORD_HEADER_LEN - len) as usize, 0);
            refs.push(RingRef {
                pos,
                len: len32,
                id: *id,
            });
            pos += size;
        }
        if result.is_ok() {
            result = self.write_run(&run, run_start);
        }
        *written = pos;
        result.map(|()| refs)
    }

    fn write_run(&self, run: &[u8], start: u64) -> io::Result<()> {
        if run.is_empty() {
            return Ok(());
        }
        self.file.write_all_at(run, HEADER_LEN + start)
    }
}

/// A client's side: opens the file read-only and reads the records it is
/// pointed at.
#[derive(Debug)]
pub struct RingReader {
    file: File,
    capacity: u64,
}

impl RingReader {
    /// Open the ring at `path`, which the daemon announced with `generation`.
    /// With `owner`, the file must belong to that user id (the client passes
    /// its own, which the daemon's socket already proved is the daemon's).
    ///
    /// # Errors
    ///
    /// [`RingError::Io`] when it cannot be opened or read,
    /// [`RingError::NotARing`] when it is not a regular file, belongs to
    /// someone else, or its header is not one this build reads, and
    /// [`RingError::Generation`] when it is another run's ring.
    pub fn open(path: &Path, generation: u64, owner: Option<u32>) -> Result<Self, RingError> {
        let link = std::fs::symlink_metadata(path)?;
        if !link.file_type().is_file() {
            return Err(RingError::NotARing("not a regular file"));
        }
        let file = File::open(path)?;
        let meta = file.metadata()?;
        // The same file as the one checked, not one swapped in since.
        if meta.ino() != link.ino() || meta.dev() != link.dev() {
            return Err(RingError::NotARing("file changed while opening"));
        }
        if owner.is_some_and(|uid| uid != meta.uid()) {
            return Err(RingError::NotARing("owned by another user"));
        }
        let mut header = [0u8; 32];
        file.read_exact_at(&mut header, 0)?;
        if &header[..8] != FILE_MAGIC {
            return Err(RingError::NotARing("bad magic"));
        }
        if u32::from_le_bytes(header[8..12].try_into().unwrap_or_default()) != FORMAT_VERSION {
            return Err(RingError::NotARing("unknown version"));
        }
        let found = u64::from_le_bytes(header[16..24].try_into().unwrap_or_default());
        if found != generation {
            return Err(RingError::Generation {
                expected: generation,
                found,
            });
        }
        let capacity = u64::from_le_bytes(header[24..32].try_into().unwrap_or_default());
        if !(MIN_CAPACITY..=MAX_CAPACITY).contains(&capacity) || !capacity.is_multiple_of(8) {
            return Err(RingError::NotARing("bad capacity"));
        }
        if meta.len() < HEADER_LEN + capacity {
            return Err(RingError::NotARing("file shorter than its capacity"));
        }
        Ok(Self { file, capacity })
    }

    /// The data area's size in bytes.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// The payload of the record `r` points at.
    ///
    /// # Errors
    ///
    /// [`RingError::BadRef`] for a reference that cannot be in this ring,
    /// [`RingError::Stale`] when the record there is not the one it names
    /// (overwritten or being rewritten), [`RingError::Io`] when the read
    /// fails.
    pub fn read(&self, r: &RingRef) -> Result<Vec<u8>, RingError> {
        let len = u64::from(r.len);
        let size = record_size(len);
        let offset = r.pos % self.capacity;
        if len > max_payload(self.capacity) as u64
            || !r.pos.is_multiple_of(8)
            || offset + size > self.capacity
        {
            return Err(RingError::BadRef);
        }
        let mut record = vec![0u8; (RECORD_HEADER_LEN + len) as usize];
        self.file.read_exact_at(&mut record, HEADER_LEN + offset)?;
        let (head, payload) = record.split_at(RECORD_HEADER_LEN as usize);
        let field = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().unwrap_or_default());
        let stored_len = u32::from_le_bytes(head[4..8].try_into().unwrap_or_default());
        if &head[..4] != RECORD_MAGIC
            || stored_len != r.len
            || field(8) != r.id
            || field(16) != checksum(r.len, r.id, payload)
        {
            return Err(RingError::Stale);
        }
        record.drain(..RECORD_HEADER_LEN as usize);
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(capacity: u64) -> (tempfile::TempDir, RingWriter) {
        let dir = tempfile::tempdir().unwrap();
        let writer = RingWriter::create(&dir.path().join("t.ring"), capacity, 42).unwrap();
        (dir, writer)
    }

    #[test]
    fn records_round_trip_in_one_batch() {
        let (_dir, w) = ring(MIN_CAPACITY);
        let refs = w
            .append(&[
                (1, b"one".as_slice()),
                (2, b"".as_slice()),
                (3, b"three!!!".as_slice()),
            ])
            .unwrap();
        assert_eq!(refs[0].pos, 0);
        assert_eq!(refs[1].pos, 32, "24-byte header + 3 bytes, padded to 8");
        let r = RingReader::open(w.path(), 42, None).unwrap();
        assert_eq!(r.read(&refs[0]).unwrap(), b"one");
        assert_eq!(r.read(&refs[1]).unwrap(), b"");
        assert_eq!(r.read(&refs[2]).unwrap(), b"three!!!");
    }

    #[test]
    fn a_record_that_would_cross_the_end_starts_again_at_zero() {
        let (_dir, w) = ring(MIN_CAPACITY);
        let body = vec![7u8; 10_000];
        let mut last = None;
        for id in 0..8 {
            last = Some(w.append(&[(id, body.as_slice())]).unwrap()[0]);
        }
        let last = last.unwrap();
        assert!(last.pos % w.capacity() + 10_024 <= w.capacity());
        let r = RingReader::open(w.path(), 42, None).unwrap();
        assert_eq!(r.read(&last).unwrap(), body);
    }

    #[test]
    fn an_overwritten_record_reads_as_stale_never_as_other_data() {
        let (_dir, w) = ring(MIN_CAPACITY);
        let first = w.append(&[(1, b"first".as_slice())]).unwrap()[0];
        let filler = vec![0u8; w.max_payload()];
        for id in 2..10 {
            w.append(&[(id, filler.as_slice())]).unwrap();
        }
        assert!(!w.is_live(first.pos));
        let r = RingReader::open(w.path(), 42, None).unwrap();
        assert!(matches!(r.read(&first), Err(RingError::Stale)));
    }

    #[test]
    fn a_corrupted_payload_fails_its_checksum() {
        let (_dir, w) = ring(MIN_CAPACITY);
        let r0 = w.append(&[(5, b"hello".as_slice())]).unwrap()[0];
        w.file
            .write_all_at(b"J", HEADER_LEN + RECORD_HEADER_LEN)
            .unwrap();
        let r = RingReader::open(w.path(), 42, None).unwrap();
        assert!(matches!(r.read(&r0), Err(RingError::Stale)));
    }

    #[test]
    fn a_reference_with_the_wrong_id_or_length_is_stale() {
        let (_dir, w) = ring(MIN_CAPACITY);
        let good = w.append(&[(5, b"hello".as_slice())]).unwrap()[0];
        let r = RingReader::open(w.path(), 42, None).unwrap();
        assert!(matches!(
            r.read(&RingRef { id: 6, ..good }),
            Err(RingError::Stale)
        ));
        assert!(matches!(
            r.read(&RingRef { len: 4, ..good }),
            Err(RingError::Stale)
        ));
    }

    #[test]
    fn references_outside_the_ring_are_refused_before_reading() {
        let (_dir, w) = ring(MIN_CAPACITY);
        let r = RingReader::open(w.path(), 42, None).unwrap();
        let bad = |pos, len| r.read(&RingRef { pos, len, id: 1 });
        assert!(matches!(bad(3, 1), Err(RingError::BadRef)), "misaligned");
        assert!(
            matches!(bad(MIN_CAPACITY - 8, 100), Err(RingError::BadRef)),
            "past the end"
        );
        assert!(
            matches!(bad(0, u32::MAX), Err(RingError::BadRef)),
            "too long"
        );
    }

    #[test]
    fn oversized_payloads_are_refused_and_nothing_is_written() {
        let (_dir, w) = ring(MIN_CAPACITY);
        let big = vec![0u8; w.max_payload() + 1];
        let err = w
            .append(&[(1, b"ok".as_slice()), (2, big.as_slice())])
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(w.written(), 0);
    }

    #[test]
    fn another_generation_or_owner_is_refused() {
        let (_dir, w) = ring(MIN_CAPACITY);
        assert!(matches!(
            RingReader::open(w.path(), 41, None),
            Err(RingError::Generation {
                expected: 41,
                found: 42
            })
        ));
        let mine = std::fs::metadata(w.path()).unwrap().uid();
        assert!(RingReader::open(w.path(), 42, Some(mine)).is_ok());
        assert!(matches!(
            RingReader::open(w.path(), 42, Some(mine.wrapping_add(1))),
            Err(RingError::NotARing("owned by another user"))
        ));
    }

    #[test]
    fn a_file_that_is_not_a_ring_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain");
        std::fs::write(&path, vec![0u8; 8192]).unwrap();
        assert!(matches!(
            RingReader::open(&path, 1, None),
            Err(RingError::NotARing("bad magic"))
        ));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(matches!(
            RingReader::open(&link, 1, None),
            Err(RingError::NotARing("not a regular file"))
        ));
    }

    #[test]
    fn create_replaces_a_planted_symlink_instead_of_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("victim");
        std::fs::write(&target, b"keep me").unwrap();
        let path = dir.path().join("r.ring");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        RingWriter::create(&path, MIN_CAPACITY, 1).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(meta.mode() & 0o777, 0o600);
    }

    #[test]
    fn capacity_bounds_are_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("r");
        for bad in [MIN_CAPACITY - 8, MIN_CAPACITY + 1, MAX_CAPACITY + 8] {
            assert_eq!(
                RingWriter::create(&p, bad, 1).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn ring_ref_json_rejects_wrong_shapes() {
        use serde_json::json;
        assert_eq!(RingRef::from_json(&json!([1, 2])), None);
        assert_eq!(RingRef::from_json(&json!([1, -2, 3])), None);
        assert_eq!(RingRef::from_json(&json!([1, 5_000_000_000u64, 3])), None);
        assert_eq!(RingRef::from_json(&json!({"pos": 1})), None);
    }
}
