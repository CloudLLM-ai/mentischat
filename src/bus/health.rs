//! Persistence health: which required SQLite writes failed, what is waiting
//! to be reconciled, and how optional telemetry failures are kept apart.
//!
//! Required mutations (agents, rooms, signed journals) are applied in memory
//! first and then written. When the write fails the entity is marked
//! *dirty*: the bus reports [`PersistenceStatus::Degraded`] until a later
//! write of the same entity, or [`Bus::reconcile_persistence`], stores its
//! current live state (a deleted entity reconciles to a row delete). Optional
//! telemetry never degrades readiness; it only bumps a counter.
//!
//! Everything exposed here is a class and a count. Names, paths and SQLite
//! messages are never included.
//!
//! [`Bus::reconcile_persistence`]: super::Bus::reconcile_persistence

use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use serde::Serialize;

/// Class of a failed SQLite write, also the injectable fault for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreFault {
    /// The database stayed locked or busy past its timeout.
    Busy,
    /// The disk (or database size limit) is full.
    DiskFull,
    /// Any other write or I/O failure.
    Write,
}

impl StoreFault {
    /// Stable wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::DiskFull => "disk_full",
            Self::Write => "write",
        }
    }

    /// Classify a SQLite error without keeping its message.
    pub(super) fn classify(e: &rusqlite::Error) -> Self {
        use rusqlite::ErrorCode;
        match e {
            rusqlite::Error::SqliteFailure(f, _) => match f.code {
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => Self::Busy,
                ErrorCode::DiskFull => Self::DiskFull,
                _ => Self::Write,
            },
            _ => Self::Write,
        }
    }

    /// The SQLite error this fault stands for, as injected by tests.
    pub(super) fn to_sqlite(self) -> rusqlite::Error {
        let code = match self {
            Self::Busy => rusqlite::ffi::SQLITE_BUSY,
            Self::DiskFull => rusqlite::ffi::SQLITE_FULL,
            Self::Write => rusqlite::ffi::SQLITE_IOERR,
        };
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None)
    }
}

impl fmt::Display for StoreFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether required writes are keeping up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistenceStatus {
    /// Every required write is stored (or no store is attached).
    Healthy,
    /// At least one required write failed and is waiting to be reconciled.
    Degraded,
}

/// A point-in-time view of persistence health, safe to expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PersistenceHealth {
    /// Readiness: [`Degraded`](PersistenceStatus::Degraded) while any entity
    /// is dirty.
    pub status: PersistenceStatus,
    /// Entities whose latest state is not yet stored.
    pub dirty_entities: usize,
    /// Required writes that failed since start.
    pub failed_writes: u64,
    /// Class of the most recent required-write failure, if any.
    pub last_failure: Option<StoreFault>,
    /// Optional telemetry operations that failed since start. These never
    /// affect `status`.
    pub telemetry_failures: u64,
}

pub(super) const AGENT_PREFIX: &str = "agent:";
pub(super) const ROOM_PREFIX: &str = "room:";

pub(super) fn agent_entity(folded: &str) -> String {
    format!("{AGENT_PREFIX}{folded}")
}

pub(super) fn room_entity(folded: &str) -> String {
    format!("{ROOM_PREFIX}{folded}")
}

/// Interior-mutable tracker owned by the bus.
#[derive(Debug, Default)]
pub(super) struct PersistTracker {
    dirty: Mutex<HashSet<String>>,
    last_failure: Mutex<Option<StoreFault>>,
    failed_writes: AtomicU64,
    telemetry_failures: AtomicU64,
}

impl PersistTracker {
    pub(super) fn mark_failed(&self, entity: String, fault: StoreFault) {
        self.failed_writes.fetch_add(1, Ordering::Relaxed);
        *self.last_failure.lock() = Some(fault);
        self.dirty.lock().insert(entity);
    }

    pub(super) fn mark_stored(&self, entity: &str) {
        self.dirty.lock().remove(entity);
    }

    pub(super) fn dirty_keys(&self) -> Vec<String> {
        self.dirty.lock().iter().cloned().collect()
    }

    pub(super) fn telemetry_failed(&self) {
        self.telemetry_failures.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn snapshot(&self) -> PersistenceHealth {
        let dirty_entities = self.dirty.lock().len();
        PersistenceHealth {
            status: if dirty_entities == 0 {
                PersistenceStatus::Healthy
            } else {
                PersistenceStatus::Degraded
            },
            dirty_entities,
            failed_writes: self.failed_writes.load(Ordering::Relaxed),
            last_failure: *self.last_failure.lock(),
            telemetry_failures: self.telemetry_failures.load(Ordering::Relaxed),
        }
    }
}
