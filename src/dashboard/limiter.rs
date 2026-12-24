//! One serialized check at a time across both listeners. Persist a debit
//! before comparing, so cancellation, crashes and full disks cannot buy a
//! free guess. Refund a correct credential before issuing a session.

use crate::private::{open_secret, write_private_file};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

const FILE: &str = "dashboard.attempts";
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const DAILY: usize = 24;
const ABSOLUTE: u64 = 96;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Budget {
    // The daily cap also bounds the space needed for client history.
    recent: Vec<(IpAddr, u64)>,
    failures: u64,
}

impl Budget {
    fn lock(&self, client: IpAddr, now: u64, local: bool) -> Option<&'static str> {
        if !local && self.failures >= ABSOLUTE {
            return Some("remote until local login");
        }
        if self.recent.len() >= DAILY {
            return Some("daily");
        }
        if self
            .recent
            .iter()
            .filter(|(_, t)| now.saturating_sub(*t) < HOUR)
            .count()
            >= super::PIN_ATTEMPTS_TOTAL
        {
            return Some("hourly");
        }
        let mut own = self.recent.iter().filter(|(ip, _)| *ip == client);
        let count = own.clone().count();
        if count >= super::PIN_ATTEMPTS_PER_CLIENT {
            let delay = (super::LIMIT_WINDOW.as_secs()
                << (count - super::PIN_ATTEMPTS_PER_CLIENT).min(9))
            .min(DAY);
            if own
                .next_back()
                .is_some_and(|(_, t)| now.saturating_sub(*t) < delay)
            {
                return Some("client");
            }
        }
        None
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Counters {
    local: Budget,
    remote: Budget,
    quarantine_until: u64,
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
        let Some(file) = open_secret(path)? else {
            return Ok(Counters::default());
        };
        let (digest, state): ([u8; 32], Counters) = serde_json::from_reader(file)?;
        if digest != Self::checksum(&state)? {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(state)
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

    fn budget(&mut self, local: bool) -> &mut Budget {
        if local {
            &mut self.state.local
        } else {
            &mut self.state.remote
        }
    }

    fn blocked(&mut self, local: bool, client: IpAddr, now: u64) -> bool {
        if now < self.state.quarantine_until || (!local && self.state.quarantine_until != 0) {
            return true;
        }
        let b = self.budget(local);
        b.recent.retain(|(_, t)| now.saturating_sub(*t) < DAY);
        b.lock(client, now, local).is_some()
    }

    fn failed(&mut self, local: bool, client: IpAddr, now: u64) -> io::Result<()> {
        let b = self.budget(local);
        b.failures = b.failures.saturating_add(1);
        b.recent.push((client, now));
        self.save()
    }

    fn login(&mut self, local: bool) -> io::Result<u64> {
        let failures = self
            .state
            .remote
            .failures
            .saturating_add(self.state.local.failures);
        self.state.remote.failures = 0;
        self.state.local.failures = 0;
        if local {
            self.state.quarantine_until = 0;
            self.state.remote.recent.clear();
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
            if let Some(reason) = self.budget(local).lock(client, now, local) {
                tracing::warn!(local, reason, %client, "dashboard lockout");
            }
            return Ok(None);
        }
        if login {
            let mut next = self.clone();
            let count = next.login(local)?;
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

    fn peer(n: u8) -> IpAddr {
        [192, 0, 2, n].into()
    }

    #[test]
    fn rolling_caps_survive_rotation_restart_and_local_recovery() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Limiter::load(Some(d.path()), 0);
        let mut now = 0;
        for day in 0..4 {
            now = day * DAY;
            for hour in 0..4 {
                for n in 0..6 {
                    assert!(!l.blocked(false, peer(hour * 6 + n), now));
                    l.failed(false, peer(hour * 6 + n), now).unwrap();
                }
                l = Limiter::load(Some(d.path()), now);
                assert!(l.blocked(false, peer(250), now + HOUR - 1));
                now += HOUR;
            }
            assert!(l.blocked(false, peer(250), now));
        }
        assert_eq!(
            std::fs::metadata(d.path().join(FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        now += DAY;
        let mut l = Limiter::load(Some(d.path()), now);
        assert!(l.blocked(false, peer(1), now));
        let local = "::1".parse().unwrap();
        assert!(!l.blocked(true, local, now));
        assert_eq!(l.login(true).unwrap(), 96);
        assert!(!Limiter::load(Some(d.path()), now).blocked(false, peer(1), now));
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

    #[test]
    fn ipv6_prefix_backoff_doubles() {
        let a = super::super::client_key("2001:db8::a".parse().unwrap());
        let b = super::super::client_key("2001:db8::b".parse().unwrap());
        let mut l = Limiter::load(None, 0);
        for _ in 0..5 {
            l.failed(false, a, 0).unwrap();
        }
        assert!(l.blocked(false, b, 299));
        assert!(!l.blocked(false, b, 300));
        // The sixth miss also closes the hour. Space the first miss out
        // so that the client delay can be observed independently.
        let mut l = Limiter::load(None, 0);
        l.failed(false, a, 0).unwrap();
        for _ in 0..4 {
            l.failed(false, a, HOUR).unwrap();
        }
        l.failed(false, a, HOUR + 300).unwrap();
        assert!(l.blocked(false, b, HOUR + 899));
        assert!(!l.blocked(false, b, HOUR + 900));
    }
}
