//! The dashboard PIN: where it comes from and how it is kept.
//!
//! `MENTISCHAT_DASHBOARD_PIN` wins and cannot be changed from the page.
//! Otherwise the PIN is the one set on the dashboard itself, the first time
//! it is opened, kept in `<data dir>/dashboard.pin` as a salted, iterated
//! SHA-256 (`0600`), never in the clear. Until one is set the dashboard shows
//! only the form that sets it.
//!
//! Anyone who can reach the loopback listener before the operator does could
//! set the PIN first; that is the same reach the daemon already trusts with
//! every unauthenticated read. Set `MENTISCHAT_DASHBOARD_PIN` to close it.

use std::io::Read;
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

use sha2::{Digest, Sha256};

use crate::signed::{hex_decode, hex_encode};

/// The file that keeps a PIN set on the dashboard.
pub const PIN_FILE: &str = "dashboard.pin";
/// Shortest PIN accepted.
pub const MIN_PIN_CHARS: usize = 6;
/// Longest PIN accepted.
pub const MAX_PIN_CHARS: usize = 128;
/// SHA-256 rounds over the salted PIN.
const ROUNDS: u32 = 100_000;

/// Where the PIN comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinSource {
    /// `MENTISCHAT_DASHBOARD_PIN`; fixed for the run.
    Env,
    /// Set on the dashboard; can be changed there.
    Dashboard,
    /// None yet: the dashboard asks for one.
    Unset,
}

#[derive(Clone)]
enum Secret {
    Env([u8; 32]),
    Hashed { salt: [u8; 16], hash: [u8; 32] },
}

/// The PIN and its file.
pub(super) struct Pin {
    env: bool,
    secret: Option<Secret>,
    file: Option<PathBuf>,
}

impl std::fmt::Debug for Pin {
    /// Never prints the PIN or its hash.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pin({:?})", self.source())
    }
}

fn hash(salt: &[u8; 16], pin: &str) -> [u8; 32] {
    let mut out: [u8; 32] = Sha256::new()
        .chain_update(salt)
        .chain_update(pin.as_bytes())
        .finalize()
        .into();
    for _ in 1..ROUNDS {
        out = Sha256::new()
            .chain_update(out)
            .chain_update(salt)
            .finalize()
            .into();
    }
    out
}

/// Check both bounds in Unicode scalar values, including for fixed PINs.
pub(crate) fn valid(pin: &str) -> bool {
    (MIN_PIN_CHARS..=MAX_PIN_CHARS).contains(&pin.chars().count())
}

/// Parse the saved verifier using the same rules as the listener.
pub(crate) fn saved(dir: &Path) -> bool {
    Pin::load(None, Some(dir)).source() == PinSource::Dashboard
}

/// Compare fixed-size digests even for unequal input lengths.
pub(super) fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    bool::from(
        Sha256::digest(a)
            .as_slice()
            .ct_eq(Sha256::digest(b).as_slice()),
    )
}

/// Why a new PIN was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinRefused {
    /// Shorter than [`MIN_PIN_CHARS`] or longer than [`MAX_PIN_CHARS`].
    Length,
    /// Fixed by `MENTISCHAT_DASHBOARD_PIN`.
    FromEnv,
    /// It could not be written.
    Storage,
}

impl Pin {
    /// The PIN from `env`, else from `dir/dashboard.pin`, else none.
    pub(super) fn load(env: Option<String>, dir: Option<&Path>) -> Self {
        let file = dir.map(|d| d.join(PIN_FILE));
        if let Some(pin) = env {
            return Self {
                env: true,
                secret: Some(Secret::Env(Sha256::digest(pin.as_bytes()).into())),
                file,
            };
        }
        let secret = file.as_deref().and_then(|path| {
            let mut file = match crate::private::open_secret(path) {
                Ok(Some(file)) => file,
                Ok(None) => return None,
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        file = %path.display(),
                        "ignoring an unsafe dashboard PIN file"
                    );
                    return None;
                }
            };
            let mut text = String::new();
            if let Err(e) = file.read_to_string(&mut text) {
                tracing::warn!(
                    error = %e,
                    file = %path.display(),
                    "ignoring a dashboard PIN file that could not be read"
                );
                return None;
            }
            let mut parts = text.split_whitespace();
            match (parts.next(), parts.next(), parts.next(), parts.next()) {
                (Some("v1"), Some(salt), Some(h), None) => Some(Secret::Hashed {
                    salt: hex_decode::<16>(salt).ok()?,
                    hash: hex_decode::<32>(h).ok()?,
                }),
                _ => {
                    tracing::warn!(file = %path.display(), "ignoring a dashboard PIN file this build cannot read");
                    None
                }
            }
        });
        Self {
            env: false,
            secret,
            file,
        }
    }

    pub(super) fn source(&self) -> PinSource {
        match (&self.secret, self.env) {
            (None, _) => PinSource::Unset,
            (Some(_), true) => PinSource::Env,
            (Some(_), false) => PinSource::Dashboard,
        }
    }

    /// Whether `given` is the PIN. Always false while none is set.
    pub(super) fn matches(&self, given: &str) -> bool {
        match &self.secret {
            None => false,
            Some(Secret::Env(pin)) => {
                bool::from(pin.ct_eq(Sha256::digest(given.as_bytes()).as_slice())) & valid(given)
            }
            Some(Secret::Hashed { salt, hash: h }) => {
                bool::from(h.ct_eq(&hash(salt, given))) & valid(given)
            }
        }
    }

    /// Replace the PIN with `new` (the caller checked the old one, or there
    /// was none), and write it to the file when there is one.
    pub(super) fn set(&mut self, new: &str) -> Result<(), PinRefused> {
        if self.env {
            return Err(PinRefused::FromEnv);
        }
        if !valid(new) {
            return Err(PinRefused::Length);
        }
        let mut salt = [0u8; 16];
        salt.copy_from_slice(&uuid::Uuid::new_v4().into_bytes());
        let h = hash(&salt, new);
        if let Some(path) = &self.file {
            write_private(path, &format!("v1 {} {}\n", hex_encode(&salt), hex_encode(&h)))
                .map_err(|e| {
                    tracing::error!(error = %e, file = %path.display(), "could not save the dashboard PIN");
                    PinRefused::Storage
                })?;
        }
        self.secret = Some(Secret::Hashed { salt, hash: h });
        Ok(())
    }
}

/// Write `text` to `path` through a `0600` temporary file and a rename.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        crate::private::ensure_private_dir(dir)?;
    }
    crate::private::write_private_file(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mc-pin-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn debug_never_shows_the_pin() {
        let pin = Pin::load(Some("hunter2hunter2".into()), None);
        let shown = format!("{pin:?}");
        assert_eq!(shown, "Pin(Env)");
        assert!(!shown.contains("hunter2"));
    }

    #[test]
    fn env_pin_matches_and_cannot_be_changed() {
        let mut pin = Pin::load(Some("secret-pin".into()), None);
        assert_eq!(pin.source(), PinSource::Env);
        assert!(pin.matches("secret-pin"));
        assert!(!pin.matches("secret-pio"));
        assert_eq!(pin.set("another-pin"), Err(PinRefused::FromEnv));
    }

    #[test]
    fn unset_pin_matches_nothing_and_enforces_length() {
        let mut pin = Pin::load(None, None);
        assert_eq!(pin.source(), PinSource::Unset);
        assert!(!pin.matches(""));
        assert_eq!(pin.set("short"), Err(PinRefused::Length));
        assert_eq!(
            pin.set(&"x".repeat(MAX_PIN_CHARS + 1)),
            Err(PinRefused::Length)
        );
        assert_eq!(pin.source(), PinSource::Unset);
        // No file: the PIN is kept in memory only.
        pin.set("memory-only").unwrap();
        assert_eq!(pin.source(), PinSource::Dashboard);
        assert!(pin.matches("memory-only"));
    }

    #[test]
    fn a_saved_pin_is_hashed_and_reloaded() {
        let d = dir("saved");
        let mut pin = Pin::load(None, Some(&d));
        pin.set("correct horse").unwrap();
        let text = fs::read_to_string(d.join(PIN_FILE)).unwrap();
        assert!(text.starts_with("v1 ") && !text.contains("correct horse"));
        let again = Pin::load(None, Some(&d));
        assert_eq!(again.source(), PinSource::Dashboard);
        assert!(again.matches("correct horse") && !again.matches("wrong horse"));
        // An env PIN wins over the file.
        assert_eq!(
            Pin::load(Some("env-pin-1".into()), Some(&d)).source(),
            PinSource::Env
        );
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unreadable_pin_files_are_ignored() {
        let d = dir("bad");
        for text in ["", "v2 aa bb\n", "v1 zz zz\n", "v1 00 00\n", "v1 a b c d\n"] {
            crate::private::write_private_file(&d.join(PIN_FILE), text.as_bytes()).unwrap();
            assert_eq!(
                Pin::load(None, Some(&d)).source(),
                PinSource::Unset,
                "{text:?}"
            );
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_failed_write_is_reported_as_storage() {
        let d = dir("storage");
        // The PIN file's directory is a regular file, so it cannot be written.
        let blocker = d.join("blocker");
        fs::write(&blocker, "x").unwrap();
        let mut pin = Pin::load(None, Some(&blocker));
        assert_eq!(pin.set("long enough"), Err(PinRefused::Storage));
        assert_eq!(pin.source(), PinSource::Unset);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn pin_storage_enforces_private_dir_and_file_checks() {
        use std::os::unix::fs::PermissionsExt;

        let root = dir("private");
        let sub = root.join("data");
        let mut pin = Pin::load(None, Some(&sub));
        pin.set("correct horse").unwrap();
        assert_eq!(
            fs::metadata(&sub).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let file = sub.join(PIN_FILE);
        assert_eq!(Pin::load(None, Some(&sub)).source(), PinSource::Dashboard);

        // Loose permissions on dashboard.pin are refused.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(Pin::load(None, Some(&sub)).source(), PinSource::Unset);

        // A symlinked dashboard.pin is refused even when its target is 0600.
        let target = root.join("elsewhere.pin");
        fs::rename(&file, &target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert_eq!(Pin::load(None, Some(&sub)).source(), PinSource::Unset);

        // Writing through a symlinked data folder is refused.
        let link_dir = root.join("linked");
        std::os::unix::fs::symlink(&sub, &link_dir).unwrap();
        let mut linked_pin = Pin::load(None, Some(&link_dir));
        assert_eq!(linked_pin.set("another secret"), Err(PinRefused::Storage));

        fs::remove_dir_all(root).unwrap();
    }
}
