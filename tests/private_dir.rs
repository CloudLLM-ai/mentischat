//! The data folder and the operator's seed are the daemon's identity: they are
//! made private before they are read, and a seed another account could read is
//! refused instead of trusted. (Third review of the operator feature: the seed
//! could be read from a traversable folder before the folder was protected,
//! a permissive leftover temporary file kept its mode, and neither path was
//! checked for ownership or links.)

mod common;

use std::io::Read;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

use common::process::{command, wait_exit, Running};

const SEED: &str = "0909090909090909090909090909090909090909090909090909090909090909";

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

fn chmod(path: &Path, bits: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
}

fn run_to_exit(mut cmd: Command) -> (Option<i32>, String) {
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let status = wait_exit(&mut child);
    (status.code(), reader.join().unwrap())
}

/// A traversable folder holding a world-readable seed: refused with the fix
/// named, the seed never used, the folder made private anyway, in both the
/// persistent and the ephemeral run.
#[test]
fn test_a_readable_seed_in_a_traversable_folder_is_refused() {
    for persist in ["1", "0"] {
        let dir = tempfile::tempdir().unwrap();
        chmod(dir.path(), 0o755);
        let seed = dir.path().join("operator.key");
        std::fs::write(&seed, format!("{SEED}\n")).unwrap();
        chmod(&seed, 0o644);
        let mut cmd = command(dir.path());
        cmd.env("MENTISCHAT_PERSIST", persist);
        let (code, err) = run_to_exit(cmd);
        assert_eq!(code, Some(2), "persist {persist}: {err}");
        assert!(err.contains("chmod 600"), "{err}");
        assert_eq!(
            mode(dir.path()),
            0o700,
            "the folder is private before any read"
        );
        assert_eq!(mode(&seed), 0o644, "the seed is left for its owner to fix");
        assert_eq!(std::fs::read_to_string(&seed).unwrap(), format!("{SEED}\n"));
    }
}

/// With the mode fixed the same seed is accepted.
#[test]
fn test_a_private_seed_in_a_widened_folder_starts() {
    let dir = tempfile::tempdir().unwrap();
    chmod(dir.path(), 0o755);
    let seed = dir.path().join("operator.key");
    std::fs::write(&seed, format!("{SEED}\n")).unwrap();
    chmod(&seed, 0o600);
    let daemon = Running::start(command(dir.path()));
    assert_eq!(daemon.terminate().code(), Some(0));
    assert_eq!(mode(dir.path()), 0o700);
}

/// A seed that is a link is refused (what it points at could be anyone's).
#[test]
fn test_a_symlinked_seed_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let real = elsewhere.path().join("seed");
    std::fs::write(&real, format!("{SEED}\n")).unwrap();
    chmod(&real, 0o600);
    symlink(&real, dir.path().join("operator.key")).unwrap();
    let (code, err) = run_to_exit(command(dir.path()));
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("regular file"), "{err}");
}

/// A data folder that is itself a link is refused before anything in it is read.
#[test]
fn test_a_symlinked_data_folder_is_refused() {
    let real = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let link = parent.path().join("data");
    symlink(real.path(), &link).unwrap();
    let (code, err) = run_to_exit(command(&link));
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("symbolic link"), "{err}");
    assert!(std::fs::read_dir(real.path()).unwrap().next().is_none());
}

/// A leftover temporary file with a permissive mode is never reused: the new
/// seed is private from its first byte, and what the leftover held is gone.
#[test]
fn test_a_stale_permissive_temporary_file_does_not_make_the_seed_readable() {
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().join("operator.key.tmp");
    std::fs::write(&tmp, "stale").unwrap();
    chmod(&tmp, 0o666);
    let daemon = Running::start(command(dir.path()));
    assert_eq!(daemon.terminate().code(), Some(0));
    let seed = dir.path().join("operator.key");
    assert_eq!(mode(&seed), 0o600);
    assert!(!std::fs::read_to_string(&seed).unwrap().contains("stale"));
}

/// A temporary file that is a link is not written through.
#[test]
fn test_a_temporary_file_that_is_a_link_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let victim = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(victim.path(), "keep me").unwrap();
    symlink(victim.path(), dir.path().join("operator.key.tmp")).unwrap();
    let daemon = Running::start(command(dir.path()));
    assert_eq!(daemon.terminate().code(), Some(0));
    assert_eq!(std::fs::read_to_string(victim.path()).unwrap(), "keep me");
    assert_eq!(mode(&dir.path().join("operator.key")), 0o600);
}

/// The key registry is held to the same rules as the seed.
#[test]
fn test_a_readable_key_registry_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("keys.jsonl");
    std::fs::write(&registry, "").unwrap();
    chmod(&registry, 0o644);
    let (code, err) = run_to_exit(command(dir.path()));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("chmod 600"), "{err}");
}
