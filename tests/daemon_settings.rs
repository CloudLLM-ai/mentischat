//! Test real startup in isolated child processes, including environment precedence.
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mentischat"));
    cmd.env_clear()
        .current_dir(dir)
        .env("HOME", dir)
        .env("MENTISCHAT_DIR", dir.join("data"))
        .env("MENTISCHAT_LISTEN_PORT", "0");
    cmd
}

fn settings(dir: &Path, body: &str, mode: u32) {
    fs::create_dir_all(dir).unwrap();
    let file = dir.join(".env");
    fs::write(&file, body).unwrap();
    fs::set_permissions(file, Permissions::from_mode(mode)).unwrap();
}

#[test]
fn missing_settings_and_unrelated_working_directory_are_ignored() {
    let root = tempfile::tempdir().unwrap();
    settings(root.path(), "broken syntax", 0o644);
    let out = command(root.path()).arg("check-config").output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"gateway: off\n");
}

#[test]
fn default_settings_apply_but_even_an_empty_process_value_wins() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".cloudllm/mentischat");
    settings(&dir, "export MENTISCHAT_LISTEN_PORT='invalid'\n", 0o600);
    let mut check = command(root.path());
    check
        .env_remove("MENTISCHAT_DIR")
        .env_remove("MENTISCHAT_LISTEN_PORT")
        .arg("check-config");
    let out = check.output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("MENTISCHAT_LISTEN_PORT"));
    let out = check.env("MENTISCHAT_LISTEN_PORT", "").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains(&format!(
        "settings loaded from {}",
        dir.join(".env").display()
    )));
}

#[test]
fn bad_assignment_names_its_physical_line_without_echoing_it() {
    let root = tempfile::tempdir().unwrap();
    settings(
        &root.path().join("data"),
        "# comment\n\nLABEL='one\ntwo'\ninvalid line sentinel\n",
        0o600,
    );
    let out = command(root.path()).arg("check-config").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(".env") && err.contains("line 5"));
    assert!(!err.contains("sentinel"));
}

#[test]
fn insecure_settings_stop_both_entry_points_before_validation() {
    let root = tempfile::tempdir().unwrap();
    settings(&root.path().join("data"), "X=1", 0o644);
    for args in [vec![], vec!["check-config"]] {
        let out = command(root.path())
            .env("MENTISCHAT_OBSERVE", "bad")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stderr).contains("chmod 600"));
    }
}

#[cfg(feature = "e2e")]
#[test]
fn standalone_client_ignores_daemon_settings() {
    let root = tempfile::tempdir().unwrap();
    settings(&root.path().join("data"), "broken syntax", 0o644);
    let out = command(root.path())
        .args(["client", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let out = command(root.path())
        .args(["client", "run"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--agent or --harness is required"));
}

#[test]
fn daemon_reads_settings_before_validating_and_logs_only_path() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    settings(&dir, "MENTISCHAT_OBSERVE=bad\nLABEL=sentinel\n", 0o600);
    let out = command(root.path())
        .env("MENTISCHAT_UNSIGNED", "bad")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("MENTISCHAT_OBSERVE"));
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(log.contains(&format!(
        "settings loaded from {}",
        dir.join(".env").display()
    )));
    assert!(!log.contains("sentinel"));
}

/// A setting the operator cleared in the dashboard stays cleared across the
/// restart: the restarted daemon is told which keys were cleared and drops
/// them after loading `.env`, so the file cannot bring the value back. Without
/// the marker `.env` applies as always.
#[test]
fn keys_cleared_before_a_restart_are_not_restored_from_settings_file() {
    let root = tempfile::tempdir().unwrap();
    settings(
        &root.path().join("data"),
        "MENTISCHAT_LISTEN_PORT='invalid'\n",
        0o600,
    );
    let out = command(root.path())
        .env_remove("MENTISCHAT_LISTEN_PORT")
        .arg("check-config")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), ".env supplies the bad value");
    let out = command(root.path())
        .env_remove("MENTISCHAT_LISTEN_PORT")
        .env("MENTISCHAT_CLEARED_KEYS", "MENTISCHAT_LISTEN_PORT")
        .arg("check-config")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What a restart validates is what the restarted daemon will see: every
/// setting is passed to it explicitly (set, or removed and then dropped after
/// `.env` loads), so a setting the operator cleared is neither validated
/// from the old process value nor brought back by `.env`.
#[test]
fn restart_validation_sees_cleared_settings_as_the_child_does() {
    use mentischat::config::{EnvKey, RuntimeConfig};
    let cfg = RuntimeConfig::from_env(
        |k| (k == "MENTISCHAT_LISTEN_PORT").then(|| "invalid".to_string()),
        false,
    );
    assert!(
        cfg.validate_for_restart().is_err(),
        "the bad value is refused"
    );
    cfg.set(EnvKey::ListenPort, None)
        .expect("clearing is allowed");
    assert!(
        cfg.validate_for_restart().is_ok(),
        "cleared, it is not validated"
    );
    let overrides = cfg.restart_env_overrides();
    assert_eq!(overrides.len(), EnvKey::ALL.len(), "every key is explicit");
    let port = overrides
        .iter()
        .find(|(k, _)| *k == "MENTISCHAT_LISTEN_PORT")
        .expect("listed");
    assert_eq!(
        port.1, None,
        "the child gets it removed, and .env is not re-applied"
    );
}
