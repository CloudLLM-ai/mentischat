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

/// A data folder named with a trailing slash would make the link check follow
/// the link (the kernel resolves `link/`), so it is refused outright.
#[test]
fn test_a_data_folder_with_a_trailing_slash_is_refused() {
    let base = tempfile::tempdir().unwrap();
    let real = base.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = base.path().join("link");
    symlink(&real, &link).unwrap();
    let with_slash = format!("{}/", link.display());
    let err = mentischat::private::ensure_private_dir(Path::new(&with_slash)).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(err.to_string().contains("trailing slash"), "{err}");
}

/// The fix text names the file in a form that survives a space in the path
/// (single-quoted for the shell), and the path itself is shown escaped.
#[test]
fn test_error_text_quotes_a_path_with_a_space() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("my data");
    mentischat::private::ensure_private_dir(&dir).unwrap();
    let file = dir.join("seed");
    std::fs::write(&file, "x").unwrap();
    chmod(&file, 0o644);
    let err = mentischat::private::check_secret_file(&file).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("chmod 600 '"), "{text}");
    assert!(text.contains("my data"), "{text}");
}

/// A secret opened through `open_secret` is the file that was checked: a link
/// is refused, a permissive file is refused, a private one opens.
#[test]
fn test_open_secret_refuses_a_link_and_a_permissive_file() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("d");
    mentischat::private::ensure_private_dir(&dir).unwrap();
    let real = dir.join("real");
    std::fs::write(&real, "hello").unwrap();
    chmod(&real, 0o600);
    let link = dir.join("link");
    symlink(&real, &link).unwrap();
    assert!(mentischat::private::open_secret(&link).is_err());
    chmod(&real, 0o640);
    assert!(mentischat::private::open_secret(&real).is_err());
    chmod(&real, 0o600);
    let mut text = String::new();
    mentischat::private::open_secret(&real)
        .unwrap()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "hello");
    assert!(mentischat::private::open_secret(&dir.join("missing"))
        .unwrap()
        .is_none());
}

/// Two writes of the same file never share a temporary name, so a stale or
/// planted `<file>.tmp` is neither reused nor written through.
#[test]
fn test_write_private_file_ignores_a_planted_fixed_name() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("d");
    mentischat::private::ensure_private_dir(&dir).unwrap();
    let target = dir.join("seed");
    let victim = dir.join("victim");
    std::fs::write(&victim, "untouched").unwrap();
    symlink(&victim, dir.join("seed.tmp")).unwrap();
    mentischat::private::write_private_file(&target, b"secret").unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"secret");
    assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
    assert_eq!(mode(&target), 0o600);
}

#[test]
fn test_secrets_in_one_folder_are_read_by_many_threads_at_once() {
    let dir = tempfile::tempdir().unwrap();
    chmod(dir.path(), 0o700);
    let path = dir.path().join("seed");
    mentischat::private::write_private_file(&path, SEED.as_bytes()).unwrap();
    let failed: Vec<String> = std::thread::scope(|scope| {
        let readers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    (0..200)
                        .filter_map(|_| mentischat::private::open_secret(&path).err())
                        .map(|e| e.to_string())
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        readers
            .into_iter()
            .flat_map(|r| r.join().unwrap())
            .collect()
    });
    assert!(
        failed.is_empty(),
        "{} of 1600 reads failed: {:?}",
        failed.len(),
        failed.first()
    );
}

/// A volume may show this process's files under another user id (a network
/// share that maps every user to one), so what one folder answers says nothing
/// about another: a secret is checked against its own folder, asked each time.
#[test]
fn test_a_secrets_owner_is_asked_of_its_own_folder() {
    let first = tempfile::tempdir().unwrap();
    mentischat::private::ensure_private_dir(first.path()).unwrap();
    let second = tempfile::tempdir().unwrap();
    chmod(second.path(), 0o700);
    let path = second.path().join("seed");
    mentischat::private::write_private_file(&path, SEED.as_bytes()).unwrap();
    // Asking a folder makes and removes a file there, which touches it.
    let long_ago = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
    std::fs::File::open(second.path())
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    assert!(mentischat::private::open_secret(&path).unwrap().is_some());
    let touched = std::fs::metadata(second.path())
        .unwrap()
        .modified()
        .unwrap();
    assert!(touched > long_ago, "another folder's answer was used");
}
