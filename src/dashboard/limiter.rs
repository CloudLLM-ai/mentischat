//! The dashboard's PIN lockout. One serialized check at a time across both
//! listeners. Persist a debit before comparing, so cancellation, crashes and
//! full disks cannot buy a free guess. Refund a correct credential before
//! issuing a session.
//!
//! # Budgets
//!
//! Failures are counted **per client address** on the remote listener, so one
//! address that has used its budget does not lock the operator out from
//! another. A client is an IPv4 address or an IPv6 /64.
//!
//! * Per address: five misses within a rolling day start an exponential wait
//!   (five minutes, doubled for each further miss, up to a day) and an address
//!   that has missed [`ADDR_CEILING`] times since the last good sign-in is
//!   blocked until a local sign-in. That is at most about 13 guesses a day
//!   from one address and 24 in all, which is below [`ABSOLUTE`]: one address
//!   can never lock the others out alone.
//! * Across all addresses: [`ABSOLUTE`] (96) remote misses since the last good
//!   sign-in block the remote listener until a local sign-in. This is the
//!   brute-force bound, whatever the number of addresses a guesser has: at
//!   most 96 guesses between sign-ins, 96 / 1,000,000 = 0.0096% against a
//!   uniformly random six-digit PIN. It is also the safety net when a TLS
//!   proxy gives every remote client one address.
//! * The table of addresses holds [`MAX_ADDRS`] entries. A new address
//!   evicts the entry with the fewest misses (the oldest among those), so a
//!   flood of one-miss addresses pushes out only each other. An evicted
//!   address starts afresh, but its misses stay in the global count.
//!
//! The local (loopback) listener has no address to tell clients apart: any
//! process on the host reaches it, and `127.0.0.0/8` has many source
//! addresses. It has one budget that is a short backoff, never a lockout: five
//! free misses, then a wait of 30 s doubling to a ceiling of 15 minutes
//! ([`LOCAL_CAP`]) until the next correct PIN. That bounds a local guesser to
//! about 100 guesses a day (the same order as the remote bound) while the
//! operator is never out for longer than 15 minutes, and a local sign-in
//! also clears every remote lockout, so remote floods cannot take the
//! recovery path away.
//!
//! Everything is persisted in `dashboard.attempts` so a restart keeps it.

use crate::private::{open_secret, write_private_file};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

const FILE: &str = "dashboard.attempts";
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// Remote misses, across all addresses, since the last good sign-in after
/// which the remote listener waits for a local sign-in.
const ABSOLUTE: u64 = 96;
/// Misses from one address since the last good sign-in after which that
/// address waits for a local sign-in. Well below [`ABSOLUTE`].
const ADDR_CEILING: u64 = 24;
/// Most addresses remembered at once.
const MAX_ADDRS: usize = 128;
/// Local misses that cost nothing, matching the per-address count.
const LOCAL_FREE: u64 = super::PIN_ATTEMPTS_PER_CLIENT as u64;
/// The wait after the first miss past [`LOCAL_FREE`], in seconds.
const LOCAL_BASE: u64 = 30;
/// The longest local wait, in seconds.
const LOCAL_CAP: u64 = 15 * 60;

/// What the remote listener remembers about one client address.
#[derive(Clone, Serialize, Deserialize)]
struct Addr {
    ip: IpAddr,
    /// Misses since the last good sign-in of this address or a local one.
    failures: u64,
    /// Times of the misses within the rolling day, oldest first.
    recent: Vec<u64>,
}

impl Addr {
    fn last(&self) -> u64 {
        self.recent.last().copied().unwrap_or(0)
    }

    /// Why this address may not be tried now, if it may not.
    fn lock(&self, now: u64) -> Option<&'static str> {
        if self.failures >= ADDR_CEILING {
            return Some("address until local login");
        }
        let count = self.recent.len();
        if count >= super::PIN_ATTEMPTS_PER_CLIENT {
            let shift = (count - super::PIN_ATTEMPTS_PER_CLIENT).min(9);
            let delay = (super::LIMIT_WINDOW.as_secs() << shift).min(DAY);
            if now.saturating_sub(self.last()) < delay {
                return Some("client");
            }
        }
        None
    }
}

/// The remote listener's budget: a global count and a bounded address table.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Remote {
    failures: u64,
    addrs: Vec<Addr>,
}

impl Remote {
    fn lock(&self, client: IpAddr, now: u64) -> Option<&'static str> {
        if self.failures >= ABSOLUTE {
            return Some("remote until local login");
        }
        self.addrs
            .iter()
            .find(|a| a.ip == client)
            .and_then(|a| a.lock(now))
    }

    fn failed(&mut self, client: IpAddr, now: u64) {
        self.failures = self.failures.saturating_add(1);
        let at = match self.addrs.iter().position(|a| a.ip == client) {
            Some(at) => at,
            None => self.make_room(client),
        };
        if let Some(a) = self.addrs.get_mut(at) {
            a.failures = a.failures.saturating_add(1);
            a.recent.push(now);
        }
    }

    /// Add an empty entry for `client`, evicting the least-missed, then oldest,
    /// entry when the table is full. Returns the entry's index.
    fn make_room(&mut self, client: IpAddr) -> usize {
        if self.addrs.len() >= MAX_ADDRS {
            let weakest = self
                .addrs
                .iter()
                .enumerate()
                .min_by_key(|(_, a)| (a.failures, a.last()))
                .map(|(i, _)| i);
            if let Some(i) = weakest {
                self.addrs.swap_remove(i);
            }
        }
        self.addrs.push(Addr {
            ip: client,
            failures: 0,
            recent: Vec::new(),
        });
        self.addrs.len() - 1
    }
}

/// The local listener's budget: consecutive misses and the time of the last.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Local {
    streak: u64,
    last: u64,
}

impl Local {
    fn lock(&self, now: u64) -> Option<&'static str> {
        let over = self.streak.checked_sub(LOCAL_FREE)?;
        let delay = (LOCAL_BASE << over.min(5)).min(LOCAL_CAP);
        (now.saturating_sub(self.last) < delay).then_some("local backoff")
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Counters {
    local: Local,
    remote: Remote,
    quarantine_until: u64,
}

/// The file layout of 0.6.1 to 0.6.x: one shared budget per listener. Read
/// once to carry counts over an upgrade.
#[derive(Clone, Default, Serialize, Deserialize)]
struct LegacyBudget {
    recent: Vec<(IpAddr, u64)>,
    failures: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct LegacyCounters {
    local: LegacyBudget,
    remote: LegacyBudget,
    quarantine_until: u64,
}

impl From<LegacyCounters> for Counters {
    fn from(old: LegacyCounters) -> Self {
        let mut remote = Remote {
            failures: old.remote.failures,
            addrs: Vec::new(),
        };
        for (ip, t) in old.remote.recent {
            let at = match remote.addrs.iter().position(|a| a.ip == ip) {
                Some(at) => at,
                None => remote.make_room(ip),
            };
            if let Some(a) = remote.addrs.get_mut(at) {
                a.failures = a.failures.saturating_add(1);
                a.recent.push(t);
            }
        }
        Self {
            local: Local {
                streak: old.local.failures,
                last: old.local.recent.iter().map(|(_, t)| *t).max().unwrap_or(0),
            },
            remote,
            quarantine_until: old.quarantine_until,
        }
    }
}

#[derive(Clone)]
pub(super) struct Limiter {
    file: Option<PathBuf>,
    state: Counters,
}

pub(super) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Limiter {
    pub(super) fn load(dir: Option<&Path>, now: u64) -> Self {
        let mut l = Self {
            file: dir.map(|d| d.join(FILE)),
            state: Counters::default(),
        };
        if let Some(path) = &l.file {
            match Self::read(path) {
                Ok(state) => l.state = state,
                Err(_) => {
                    tracing::warn!("dashboard counters unreadable: local lockout for one hour, remote locked until local login");
                    l.state.quarantine_until = now.saturating_add(HOUR);
                    if l.save().is_err() {
                        tracing::warn!("could not persist dashboard quarantine");
                    }
                }
            }
        }
        l
    }

    fn read(path: &Path) -> io::Result<Counters> {
        let Some(mut file) = open_secret(path)? else {
            return Ok(Counters::default());
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if let Ok((digest, state)) = serde_json::from_slice::<([u8; 32], Counters)>(&bytes) {
            return match digest == Self::checksum(&state)? {
                true => Ok(state),
                false => Err(io::ErrorKind::InvalidData.into()),
            };
        }
        let (digest, old): ([u8; 32], LegacyCounters) = serde_json::from_slice(&bytes)?;
        if digest.as_slice() != Sha256::digest(serde_json::to_vec(&old)?).as_slice() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(old.into())
    }

    fn checksum(state: &Counters) -> io::Result<[u8; 32]> {
        Ok(Sha256::digest(serde_json::to_vec(state)?).into())
    }

    fn save(&self) -> io::Result<()> {
        if let Some(path) = &self.file {
            let bytes = serde_json::to_vec(&(Self::checksum(&self.state)?, &self.state))?;
            write_private_file(path, &bytes)?;
            if let Some(dir) = path.parent() {
                std::fs::File::open(dir)?.sync_all()?;
            }
        }
        Ok(())
    }

    fn lock(&self, local: bool, client: IpAddr, now: u64) -> Option<&'static str> {
        if local {
            self.state.local.lock(now)
        } else {
            self.state.remote.lock(client, now)
        }
    }

    fn blocked(&mut self, local: bool, client: IpAddr, now: u64) -> bool {
        if now < self.state.quarantine_until || (!local && self.state.quarantine_until != 0) {
            return true;
        }
        for a in &mut self.state.remote.addrs {
            a.recent.retain(|t| now.saturating_sub(*t) < DAY);
        }
        self.lock(local, client, now).is_some()
    }

    fn failed(&mut self, local: bool, client: IpAddr, now: u64) -> io::Result<()> {
        if local {
            let l = &mut self.state.local;
            l.streak = l.streak.saturating_add(1);
            l.last = now;
        } else {
            self.state.remote.failed(client, now);
        }
        self.save()
    }

    /// Forget the misses a correct PIN refunds and return how many there were.
    /// A local sign-in also ends every remote lockout; a remote one forgets
    /// only its own address.
    fn login(&mut self, local: bool, client: IpAddr) -> io::Result<u64> {
        let failures = self
            .state
            .remote
            .failures
            .saturating_add(self.state.local.streak);
        self.state.remote.failures = 0;
        self.state.local = Local::default();
        if local {
            self.state.quarantine_until = 0;
            self.state.remote.addrs.clear();
        } else {
            self.state.remote.addrs.retain(|a| a.ip != client);
        }
        self.save()?;
        Ok(failures)
    }

    /// Called under the shared mutex on a blocking worker. A successful
    /// current-PIN or setup-code check does not reset the login counter.
    pub(super) fn check(
        &mut self,
        local: bool,
        client: IpAddr,
        login: bool,
        verify: impl FnOnce() -> bool,
    ) -> io::Result<Option<u64>> {
        let now = now();
        if self.blocked(local, client, now) {
            return Ok(None);
        }
        let mut debit = self.clone();
        debit.failed(local, client, now)?;
        if !verify() {
            *self = debit;
            if let Some(reason) = self.lock(local, client, now) {
                tracing::warn!(local, reason, %client, "dashboard lockout");
            }
            return Ok(None);
        }
        if login {
            let mut next = self.clone();
            let count = next.login(local, client)?;
            *self = next;
            Ok(Some(count))
        } else {
            self.save()?;
            Ok(Some(0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn peer(n: u32) -> IpAddr {
        std::net::Ipv4Addr::from(0xC000_0200 + n).into()
    }

    fn local() -> IpAddr {
        "::1".parse().unwrap()
    }

    fn miss(l: &mut Limiter, local: bool, who: IpAddr, n: usize, now: u64) {
        for _ in 0..n {
            l.failed(local, who, now).unwrap();
        }
    }

    /// An address that has used its budget is locked, and no other address
    /// is: the old shared hourly total locked everyone after six misses.
    #[test]
    fn one_address_exhausting_its_budget_does_not_lock_out_another() {
        let mut l = Limiter::load(None, 0);
        miss(&mut l, false, peer(1), 5, 0);
        assert!(l.blocked(false, peer(1), 1));
        assert!(!l.blocked(false, peer(2), 1));
        miss(&mut l, false, peer(2), 5, 1);
        assert!(l.blocked(false, peer(2), 2));
        assert!(!l.blocked(false, peer(3), 2));
    }

    /// Misses spread over many addresses still reach the global ceiling,
    /// and it holds across a restart.
    #[test]
    fn the_global_ceiling_blocks_every_remote_address_and_survives_restart() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Limiter::load(Some(d.path()), 0);
        for n in 0..ABSOLUTE as u32 - 1 {
            assert!(!l.blocked(false, peer(n), 0), "address {n}");
            l.failed(false, peer(n), 0).unwrap();
        }
        assert!(!l.blocked(false, peer(500), 0));
        l.failed(false, peer(500), 0).unwrap();
        let mut l = Limiter::load(Some(d.path()), 5 * DAY);
        assert!(l.blocked(false, peer(777), 5 * DAY));
        assert!(!l.blocked(true, local(), 5 * DAY));
    }

    /// One address, however patient, is stopped by its own ceiling before it
    /// can use up the global one that would lock every address.
    #[test]
    fn a_single_address_cannot_reach_the_global_ceiling_alone() {
        let mut l = Limiter::load(None, 0);
        let mut now = 0;
        for _ in 0..200 {
            if !l.blocked(false, peer(1), now) {
                l.failed(false, peer(1), now).unwrap();
            }
            now += 2 * DAY;
        }
        assert_eq!(l.state.remote.failures, ADDR_CEILING);
        assert!(l.blocked(false, peer(1), now));
        assert!(!l.blocked(false, peer(2), now));
    }

    /// A single address keeps to about thirteen guesses a day.
    #[test]
    fn one_address_gets_few_guesses_in_a_day() {
        let mut l = Limiter::load(None, 0);
        let mut guesses = 0;
        for now in 0..DAY {
            if !l.blocked(false, peer(1), now) {
                l.failed(false, peer(1), now).unwrap();
                guesses += 1;
            }
        }
        assert!((5..=14).contains(&guesses), "{guesses} guesses");
    }

    /// The table of addresses never grows past its cap, keeps the heavier
    /// offenders against a flood of fresh addresses, and the file stays small.
    #[test]
    fn the_address_table_is_bounded_and_keeps_heavy_offenders() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Limiter::load(None, 0);
        miss(&mut l, false, peer(9_999), 3, 0);
        for n in 0..5_000 {
            l.failed(false, peer(n), 1 + u64::from(n)).unwrap();
            assert!(l.state.remote.addrs.len() <= MAX_ADDRS);
        }
        assert!(l.state.remote.addrs.iter().any(|a| a.ip == peer(9_999)));
        assert_eq!(l.state.remote.failures, 5_003);
        l.file = Some(d.path().join(FILE));
        l.save().unwrap();
        let size = std::fs::metadata(d.path().join(FILE)).unwrap().len();
        assert!(size < 64 * 1024, "{size} bytes");
        assert!(l.blocked(false, peer(4_000), 5_000));
    }

    /// Counts are written before a guess is checked and read back by the
    /// next process, with the file private.
    #[test]
    fn a_restart_keeps_the_counts() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Limiter::load(Some(d.path()), 0);
        miss(&mut l, false, peer(1), 5, 100);
        miss(&mut l, true, local(), 7, 100);
        let mut l = Limiter::load(Some(d.path()), 150);
        assert!(l.blocked(false, peer(1), 150));
        assert!(!l.blocked(false, peer(2), 150));
        assert!(l.blocked(true, local(), 150));
        assert_eq!((l.state.remote.failures, l.state.local.streak), (5, 7));
        assert_eq!(
            std::fs::metadata(d.path().join(FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    /// With every remote address locked, the local sign-in is still open and
    /// ends the remote lockout.
    #[test]
    fn local_recovery_works_after_remote_lockout() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Limiter::load(Some(d.path()), 0);
        for n in 0..ABSOLUTE as u32 {
            l.failed(false, peer(n), 0).unwrap();
        }
        assert!(l.blocked(false, peer(1_000), 1));
        let reply = l.check(true, local(), true, || true).unwrap();
        assert_eq!(reply, Some(ABSOLUTE));
        let mut l = Limiter::load(Some(d.path()), 2);
        assert!(!l.blocked(false, peer(1), 2));
        assert!(l.state.remote.addrs.is_empty());
    }

    /// Local misses cost a short, doubling wait that stops at fifteen
    /// minutes: a process hammering loopback never earns a day-long lockout.
    #[test]
    fn local_backoff_doubles_and_stops_at_its_cap() {
        let mut l = Limiter::load(None, 0);
        miss(&mut l, true, local(), 4, 0);
        assert!(!l.blocked(true, local(), 0));
        l.failed(true, local(), 0).unwrap();
        assert!(l.blocked(true, local(), 0));
        assert!(!l.blocked(true, local(), LOCAL_BASE));
        l.failed(true, local(), LOCAL_BASE).unwrap();
        assert!(l.blocked(true, local(), LOCAL_BASE + 2 * LOCAL_BASE - 1));
        assert!(!l.blocked(true, local(), LOCAL_BASE + 2 * LOCAL_BASE));
        miss(&mut l, true, local(), 500, 1_000);
        assert!(l.blocked(true, local(), 1_000 + LOCAL_CAP - 1));
        assert!(!l.blocked(true, local(), 1_000 + LOCAL_CAP));
        assert!(!l.blocked(false, peer(1), 1_000));
        miss(&mut l, true, local(), 1, now());
        assert_eq!(l.check(true, local(), true, || true).unwrap(), None);
        assert_eq!(
            l.check(true, local(), true, || true).unwrap(),
            None,
            "a blocked attempt must not test the PIN"
        );
    }

    /// A correct remote PIN forgets that address alone.
    #[test]
    fn a_remote_sign_in_forgets_only_its_own_address() {
        let mut l = Limiter::load(None, 0);
        miss(&mut l, false, peer(1), 3, now());
        miss(&mut l, false, peer(2), 3, now());
        assert_eq!(l.check(false, peer(1), true, || true).unwrap(), Some(6));
        assert!(l.state.remote.addrs.iter().all(|a| a.ip != peer(1)));
        assert!(l.state.remote.addrs.iter().any(|a| a.ip == peer(2)));
        assert_eq!(l.state.remote.failures, 0);
    }

    /// A counter file in the 0.6.1 layout is carried over, not quarantined.
    #[test]
    fn a_file_from_the_shared_budget_layout_is_migrated() {
        let d = tempfile::tempdir().unwrap();
        let old = LegacyCounters {
            local: LegacyBudget {
                recent: vec![(local(), 10)],
                failures: 1,
            },
            remote: LegacyBudget {
                recent: vec![(peer(1), 10), (peer(1), 20), (peer(2), 30)],
                failures: 3,
            },
            quarantine_until: 0,
        };
        let digest: [u8; 32] = Sha256::digest(serde_json::to_vec(&old).unwrap()).into();
        let bytes = serde_json::to_vec(&(digest, &old)).unwrap();
        write_private_file(&d.path().join(FILE), &bytes).unwrap();
        let l = Limiter::load(Some(d.path()), 100);
        assert_eq!(l.state.quarantine_until, 0);
        assert_eq!((l.state.remote.failures, l.state.local.streak), (3, 1));
        let counts: Vec<_> = l.state.remote.addrs.iter().map(|a| a.failures).collect();
        assert_eq!(counts, [2, 1]);
    }

    #[test]
    fn corrupt_is_quarantined_across_restart_and_requires_local_recovery() {
        let d = tempfile::tempdir().unwrap();
        crate::private::write_private_file(&d.path().join(FILE), b"{}").unwrap();
        let mut l = Limiter::load(Some(d.path()), 100);
        assert!(l.blocked(true, peer(1), 100));
        let mut l = Limiter::load(Some(d.path()), 100 + HOUR);
        assert!(l.blocked(false, peer(1), 100 + HOUR));
        assert!(!l.blocked(true, peer(1), 100 + HOUR));
    }

    #[test]
    fn unwritable_counters_never_check_a_credential() {
        let dir = tempfile::tempdir().unwrap();
        let mut l = Limiter::load(Some(dir.path()), now());
        std::fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(l
            .check(false, peer(1), true, || panic!("free guess"))
            .is_err());
    }

    /// Two addresses in one IPv6 /64 share a budget, and its wait doubles.
    #[test]
    fn ipv6_prefix_backoff_doubles() {
        let a = super::super::client_key("2001:db8::a".parse().unwrap());
        let b = super::super::client_key("2001:db8::b".parse().unwrap());
        let mut l = Limiter::load(None, 0);
        miss(&mut l, false, a, 5, 0);
        assert!(l.blocked(false, b, 299));
        assert!(!l.blocked(false, b, 300));
        l.failed(false, a, 300).unwrap();
        assert!(l.blocked(false, b, 300 + 599));
        assert!(!l.blocked(false, b, 300 + 600));
    }
}
