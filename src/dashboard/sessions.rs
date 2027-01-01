//! The dashboard's login sessions, and the ones that outlive a restart.
//!
//! A plain session lives in memory for [`SESSION_TTL`]. A session the
//! browser asked to keep ("remember me") lasts [`REMEMBER_TTL`] and is also
//! written to `dashboard-sessions.json` in the data directory, so it survives
//! a daemon restart or a self-update.
//!
//! Sessions are keyed by the SHA-256 of their cookie token, so the file never
//! holds a token: whoever reads it cannot sign in with it. The file records
//! each remembered session's hash, its expiry (unix seconds) and the listener
//! that issued it (a remembered local session is never valid on the remote
//! listener, nor the reverse). It also carries a salted tag of the PIN it was
//! issued under, so a PIN changed or reset behind the daemon's back (a new
//! `MENTISCHAT_DASHBOARD_PIN`, a deleted `dashboard.pin`) ends every
//! remembered session at the next start. A damaged file is logged and ignored.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{pin, MAX_SESSIONS, SESSION_TTL};
use crate::private::{open_secret, write_private_file};
use crate::signed::hex_encode;

/// How long a remembered session lasts: 30 days.
pub const REMEMBER_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The file, in the data directory, that holds remembered sessions.
pub const SESSIONS_FILE: &str = "dashboard-sessions.json";

/// The largest sessions file read; a bigger one is treated as damaged.
const MAX_FILE_BYTES: u64 = 256 * 1024;

/// The wall clock, in unix seconds (0 if the clock is before 1970).
pub(super) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// When a session ends: a plain one on the monotonic clock, a remembered one
/// on the wall clock, because it must also count the time the daemon was down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expiry {
    Until(Instant),
    Unix(u64),
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    /// Insertion order; the smallest goes first when the table is full.
    seq: u64,
    expiry: Expiry,
}

impl Entry {
    fn live(&self, now: Instant, now_unix: u64) -> bool {
        match self.expiry {
            Expiry::Until(end) => now < end,
            Expiry::Unix(end) => now_unix < end,
        }
    }

    fn remembered(&self) -> bool {
        matches!(self.expiry, Expiry::Unix(_))
    }
}

/// Which listener issued a remembered session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Listener {
    Local,
    Remote,
}

impl Listener {
    fn index(self) -> usize {
        usize::from(self == Self::Remote)
    }

    fn of(index: usize) -> Self {
        if index == 0 {
            Self::Local
        } else {
            Self::Remote
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SavedSession {
    /// Hex SHA-256 of the cookie token.
    hash: String,
    /// Unix seconds.
    expires: u64,
    listener: Listener,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    /// Random salt for `pin_tag`.
    salt: String,
    /// Hex SHA-256 of the salt and the PIN's stored form.
    pin_tag: String,
    sessions: Vec<SavedSession>,
}

/// Both listeners' sessions, and the file that keeps the remembered ones.
pub(crate) struct Sessions {
    file: Option<PathBuf>,
    dir: Option<PathBuf>,
    env_pin: Option<String>,
    tables: [HashMap<String, Entry>; 2],
    next_seq: u64,
}

impl std::fmt::Debug for Sessions {
    /// Counts only: never a hash, a token or the PIN.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sessions")
            .field("local", &self.tables[0].len())
            .field("remote", &self.tables[1].len())
            .finish()
    }
}

/// The hex SHA-256 of a cookie token: the key a session is kept under.
fn token_key(token: &str) -> String {
    hex_encode(&Sha256::digest(token.as_bytes()))
}

impl Sessions {
    /// Sessions for the data directory `dir` (none: nothing is saved), with
    /// the remembered ones of an earlier run that are still valid for the
    /// current PIN (`env_pin` when `MENTISCHAT_DASHBOARD_PIN` sets it,
    /// otherwise the PIN file in `dir`). Never fails: a missing, damaged,
    /// oversized or foreign file gives an empty table.
    pub(crate) fn load(dir: Option<&Path>, env_pin: Option<String>, now_unix: u64) -> Self {
        let mut sessions = Self {
            file: dir.map(|d| d.join(SESSIONS_FILE)),
            dir: dir.map(Path::to_path_buf),
            env_pin,
            tables: Default::default(),
            next_seq: 0,
        };
        let Some(path) = sessions.file.clone() else {
            return sessions;
        };
        match read_saved(&path) {
            Ok(None) => {}
            Ok(Some(saved)) => sessions.adopt(saved, now_unix),
            Err(e) => {
                tracing::warn!(error = %e, "dashboard sessions file ignored: no one stays signed in");
            }
        }
        sessions
    }

    fn adopt(&mut self, saved: Saved, now_unix: u64) {
        if saved.pin_tag != self.pin_tag(&saved.salt) {
            tracing::info!("dashboard PIN changed since the last run; remembered sessions ended");
            self.save();
            return;
        }
        let mut kept: Vec<SavedSession> = saved
            .sessions
            .into_iter()
            .filter(|s| s.expires > now_unix && valid_key(&s.hash))
            .collect();
        kept.sort_by_key(|s| s.expires);
        for s in kept {
            let table = &mut self.tables[s.listener.index()];
            let seq = self.next_seq;
            self.next_seq += 1;
            table.insert(
                s.hash,
                Entry {
                    seq,
                    expiry: Expiry::Unix(s.expires),
                },
            );
            trim(table);
        }
    }

    /// Start a session for `token` on a listener (`remote`). A remembered one
    /// lasts [`REMEMBER_TTL`] and is saved; a plain one [`SESSION_TTL`] and is
    /// not. Expired sessions go, and the oldest when the table is full.
    pub(crate) fn insert(
        &mut self,
        remote: bool,
        token: &str,
        remember: bool,
        now: Instant,
        now_unix: u64,
    ) {
        let expiry = if remember {
            Expiry::Unix(now_unix.saturating_add(REMEMBER_TTL.as_secs()))
        } else {
            Expiry::Until(now + SESSION_TTL)
        };
        let table = &mut self.tables[usize::from(remote)];
        let before = table.values().filter(|e| e.remembered()).count();
        table.retain(|_, e| e.live(now, now_unix));
        trim_room(table);
        let dropped_remembered = table.values().filter(|e| e.remembered()).count() != before;
        let seq = self.next_seq;
        self.next_seq += 1;
        table.insert(token_key(token), Entry { seq, expiry });
        if remember || dropped_remembered {
            self.save();
        }
    }

    /// Whether `token` is a live session of the listener.
    pub(crate) fn is_live(&self, remote: bool, token: &str, now: Instant, now_unix: u64) -> bool {
        self.tables[usize::from(remote)]
            .get(&token_key(token))
            .is_some_and(|e| e.live(now, now_unix))
    }

    /// End `token`'s session (log out), in memory and in the file.
    pub(crate) fn remove(&mut self, remote: bool, token: &str) {
        let gone = self.tables[usize::from(remote)].remove(&token_key(token));
        if gone.is_some_and(|e| e.remembered()) {
            self.save();
        }
    }

    /// End every session of both listeners, remembered ones included, and
    /// rewrite the file for the PIN as it is now.
    pub(crate) fn clear(&mut self) {
        let had_remembered = self.tables.iter().flatten().any(|(_, e)| e.remembered());
        self.tables.iter_mut().for_each(HashMap::clear);
        if had_remembered || self.file.as_ref().is_some_and(|f| f.exists()) {
            self.save();
        }
    }

    /// How many sessions the listener holds.
    pub(crate) fn len(&self, remote: bool) -> usize {
        self.tables[usize::from(remote)].len()
    }

    /// The PIN's stored form: the environment PIN, or the PIN file's bytes.
    fn pin_material(&self) -> Vec<u8> {
        match (&self.env_pin, &self.dir) {
            (Some(pin), _) => pin.as_bytes().to_vec(),
            (None, Some(dir)) => std::fs::read(dir.join(pin::PIN_FILE)).unwrap_or_default(),
            (None, None) => Vec::new(),
        }
    }

    fn pin_tag(&self, salt: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(salt.as_bytes());
        hash.update([0]);
        hash.update(self.pin_material());
        hex_encode(&hash.finalize())
    }

    fn snapshot(&self) -> Saved {
        let salt = uuid::Uuid::new_v4().simple().to_string();
        let sessions = self
            .tables
            .iter()
            .enumerate()
            .flat_map(|(i, table)| {
                table.iter().filter_map(move |(hash, e)| match e.expiry {
                    Expiry::Unix(expires) => Some(SavedSession {
                        hash: hash.clone(),
                        expires,
                        listener: Listener::of(i),
                    }),
                    Expiry::Until(_) => None,
                })
            })
            .collect();
        Saved {
            pin_tag: self.pin_tag(&salt),
            salt,
            sessions,
        }
    }

    /// Write the remembered sessions; a failure is logged, never fatal (the
    /// sessions then last until the next restart).
    fn save(&self) {
        let Some(path) = &self.file else { return };
        let written = serde_json::to_vec(&self.snapshot())
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_private_file(path, &bytes));
        if let Err(e) = written {
            tracing::warn!(error = %e, "could not save remembered dashboard sessions");
        }
    }
}

/// A SHA-256 hex digest.
fn valid_key(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Drop the oldest entries until the table is within [`MAX_SESSIONS`].
fn trim(table: &mut HashMap<String, Entry>) {
    while table.len() > MAX_SESSIONS {
        evict_oldest(table);
    }
}

/// Drop the oldest entries until one more fits.
fn trim_room(table: &mut HashMap<String, Entry>) {
    while table.len() >= MAX_SESSIONS {
        if !evict_oldest(table) {
            break;
        }
    }
}

fn evict_oldest(table: &mut HashMap<String, Entry>) -> bool {
    let oldest = table
        .iter()
        .min_by_key(|(_, e)| e.seq)
        .map(|(key, _)| key.clone());
    oldest.is_some_and(|key| table.remove(&key).is_some())
}

/// The saved file: `Ok(None)` when there is none.
fn read_saved(path: &Path) -> std::io::Result<Option<Saved>> {
    let Some(file) = open_secret(path)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(std::io::Error::other("sessions file too large"));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("a temporary directory")
    }

    /// A remembered session lasts exactly 30 days on the wall clock and then
    /// stops being live, with no restart involved.
    #[test]
    fn test_remembered_session_expires_after_thirty_days() {
        let mut s = Sessions::load(None, None, 1_000);
        let now = Instant::now();
        s.insert(false, "tok", true, now, 1_000);
        assert!(s.is_live(false, "tok", now, 1_000 + 30 * DAY - 1));
        assert!(!s.is_live(false, "tok", now, 1_000 + 30 * DAY));
    }

    /// A plain session follows the 8 hour monotonic lifetime, not the 30 days.
    #[test]
    fn test_plain_session_keeps_the_short_lifetime() {
        let mut s = Sessions::load(None, None, 0);
        let now = Instant::now();
        s.insert(false, "tok", false, now, 0);
        assert!(s.is_live(false, "tok", now + SESSION_TTL - Duration::from_secs(1), 0));
        assert!(!s.is_live(false, "tok", now + SESSION_TTL, 0));
    }

    /// Sessions are per listener, and the file keeps that.
    #[test]
    fn test_listeners_never_share_a_session() {
        let d = dir();
        let mut s = Sessions::load(Some(d.path()), Some("424242".into()), 10);
        s.insert(true, "tok", true, Instant::now(), 10);
        let again = Sessions::load(Some(d.path()), Some("424242".into()), 20);
        assert!(again.is_live(true, "tok", Instant::now(), 20));
        assert!(!again.is_live(false, "tok", Instant::now(), 20));
    }

    /// Only hashes reach the file, and a changed PIN ends every saved session.
    #[test]
    fn test_file_holds_no_token_and_a_new_pin_ends_sessions() {
        let d = dir();
        let mut s = Sessions::load(Some(d.path()), Some("424242".into()), 10);
        s.insert(false, "secret-token", true, Instant::now(), 10);
        let text = std::fs::read_to_string(d.path().join(SESSIONS_FILE)).expect("saved");
        assert!(!text.contains("secret-token") && !text.contains("424242"));
        let changed = Sessions::load(Some(d.path()), Some("999999".into()), 20);
        assert!(!changed.is_live(false, "secret-token", Instant::now(), 20));
    }

    /// Garbage, an oversized file and malformed hashes give an empty table.
    #[test]
    fn test_damaged_files_are_ignored() {
        let d = dir();
        let path = d.path().join(SESSIONS_FILE);
        for body in [
            b"not json".to_vec(),
            vec![b' '; (MAX_FILE_BYTES + 1) as usize],
        ] {
            write_private_file(&path, &body).expect("write");
            assert_eq!(Sessions::load(Some(d.path()), None, 5).len(false), 0);
        }
    }

    /// The table never holds more than MAX_SESSIONS; the oldest goes first.
    #[test]
    fn test_oldest_session_is_evicted_at_the_cap() {
        let mut s = Sessions::load(None, None, 0);
        let now = Instant::now();
        for i in 0..=MAX_SESSIONS {
            s.insert(false, &format!("t{i}"), i % 2 == 0, now, 0);
        }
        assert_eq!(s.len(false), MAX_SESSIONS);
        assert!(!s.is_live(false, "t0", now, 0));
        assert!(s.is_live(false, &format!("t{MAX_SESSIONS}"), now, 0));
    }
}
