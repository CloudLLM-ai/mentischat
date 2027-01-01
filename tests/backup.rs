//! End-to-end archive guarantees through the operator CLI.
mod common;
use common::process::{command, Running};
use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

fn cli(dir: &Path, verb: &str, archive: &Path) -> Command {
    let mut cmd = command(dir);
    cmd.env_remove("MENTISCHAT_BACKUP_PASSPHRASE")
        .env_remove("MENTISCHAT_TLS_CERT")
        .env_remove("MENTISCHAT_TLS_KEY");
    cmd.args(verb.split_whitespace());
    if verb == "backup" {
        cmd.arg("--output");
    }
    cmd.arg(archive);
    cmd
}

fn ok(cmd: &mut Command) -> String {
    let out = cmd.output().expect("run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("stdout")
}

#[test]
fn live_snapshot_and_stopped_restore() {
    let root = tempdir().expect("temp");
    let dir = root.path().join("live");
    let archive = root.path().join("copy");
    let daemon = Running::start(command(&dir));
    let register = |i| {
        let body = format!(r#"{{"agent":"Writer{i}"}}"#);
        assert_eq!(
            common::process::http(daemon.addr, "POST", "/agents", Some(&body)).0,
            200
        );
    };
    register(0);
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| (1..50).for_each(register));
        ok(&mut cli(&dir, "backup", &archive));
        writer.join().expect("writer");
    });
    let list = ok(&mut cli(&dir, "backup inspect", &archive));
    assert!(list.contains("mentischat.db") && !list.contains("home.key"));
    assert!(!cli(&dir, "restore", &archive)
        .args(["--yes", "--overwrite"])
        .status()
        .expect("restore")
        .success());
    assert!(daemon.terminate().success());
    // The lock file survives exit. Only an active lock should block restore.
    assert!(dir.join("daemon.lock").is_file());
    ok(cli(&dir, "restore", &archive).arg("--yes"));
    let db = rusqlite::Connection::open(dir.join("mentischat.db")).expect("older daemon");
    db.execute_batch("BEGIN IMMEDIATE").expect("writer");
    assert!(!cli(&dir, "restore", &archive)
        .args(["--yes", "--overwrite"])
        .status()
        .expect("locked store")
        .success());
    drop(db);
    let target = root.path().join("new");
    ok(cli(&target, "restore", &archive).arg("--yes"));
    assert!(!target.join("home.key").exists());
    // The old operator name remains bound to the omitted private key.
    let mut fresh = command(&target);
    fresh.env("MENTISCHAT_OPERATOR", "Recovered");
    assert!(Running::start(fresh).terminate().success());
}

#[test]
fn protected_identity_and_overwrite() {
    let root = tempdir().expect("temp");
    let dir = root.path().join("live");
    let archive = root.path().join("copy");
    assert!(Running::start(command(&dir)).terminate().success());
    let pass = root.path().join("pass");
    fs::write(&pass, uuid::Uuid::new_v4().to_string()).expect("pass");
    fs::create_dir_all(dir.join("client")).expect("client");
    fs::write(dir.join("client/identity.key"), []).expect("client");
    assert!(!cli(&dir, "backup", &archive)
        .arg("--include-keys")
        .status()
        .expect("no pass")
        .success());
    let cert = root.path().join("cert");
    let key = root.path().join("key");
    fs::write(&cert, uuid::Uuid::new_v4().as_bytes()).expect("certificate fixture");
    fs::write(&key, uuid::Uuid::new_v4().as_bytes()).expect("key fixture");
    ok(cli(&dir, "backup", &archive)
        .env("MENTISCHAT_TLS_CERT", &cert)
        .env("MENTISCHAT_TLS_KEY", &key)
        .args(["--include-keys", "--passphrase-file"])
        .arg(&pass));
    let bytes = fs::read(&archive).expect("encrypted");
    assert!(!bytes.windows(8).any(|w| w == b"home.key"));
    let target = root.path().join("new");
    assert!(!cli(&target, "restore", &archive)
        .arg("--yes")
        .env(
            "MENTISCHAT_BACKUP_PASSPHRASE",
            uuid::Uuid::new_v4().to_string()
        )
        .status()
        .expect("wrong pass")
        .success());
    assert!(!target.exists());
    let restore = || {
        let mut cmd = cli(&target, "restore", &archive);
        cmd.env(
            "MENTISCHAT_BACKUP_PASSPHRASE",
            fs::read_to_string(&pass).expect("read"),
        );
        cmd
    };
    assert!(!restore().status().expect("no confirmation").success());
    assert!(!target.exists());
    ok(restore().arg("--yes"));
    assert!(!target.join("client").exists());
    for (file, source) in [
        ("server-cert.pem", cert),
        ("server-key.pem", key),
        ("operator.key", dir.join("operator.key")),
    ] {
        assert_eq!(
            fs::read(target.join(file)).expect("restored"),
            fs::read(source).expect("source")
        );
    }
    assert!(Running::start(command(&target)).terminate().success());
    let home = target.join("home.key");
    let original = fs::read(dir.join("home.key")).expect("source");
    assert_eq!(fs::read(&home).expect("restored"), original);
    fs::write(&home, []).expect("local");
    ok(restore().arg("--yes"));
    assert_eq!(fs::metadata(&home).expect("kept").len(), 0);
    ok(restore().args(["--yes", "--overwrite"]));
    assert_eq!(fs::read(&home).expect("replaced"), original);
    assert!(fs::read_dir(target).expect("list").flatten().any(|e| e
        .file_name()
        .to_string_lossy()
        .starts_with("home.key.pre-restore-")
        && e.metadata().expect("copy").len() == 0));
}

#[test]
fn verify_all_entries_before_touching_destination() {
    use std::io::{Read, Write};
    let root = tempdir().expect("temp");
    let dir = root.path().join("live");
    assert!(Running::start(command(&dir)).terminate().success());
    let archive = mentischat::backup::create(&dir, None, None, None).expect("server backup");
    assert!(archive.starts_with(dir.join("backups")));
    let mut original = zip::ZipArchive::new(fs::File::open(archive).expect("open")).expect("zip");
    for change in ["checksum", "path", "newer", "secret"] {
        let bad = root.path().join(change);
        let mut out = zip::ZipWriter::new(fs::File::create(&bad).expect("create"));
        for i in 0..original.len() {
            let mut file = original.by_index(i).expect("entry");
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).expect("content");
            let mut name = std::str::from_utf8(file.name_raw()).expect("name");
            if name == "mentischat.db" {
                match change {
                    "checksum" => bytes[100] ^= 1,
                    "path" => name = "../mentischat.db",
                    "secret" => name = "home.key",
                    _ => {}
                }
            }
            if change == "newer" && name == "mentischat.manifest.json" {
                let mut manifest: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
                manifest["store_schema_version"] = 999.into();
                bytes = serde_json::to_vec(&manifest).expect("json");
            }
            out.start_file(name, zip::write::SimpleFileOptions::default())
                .expect("start");
            out.write_all(&bytes).expect("entry");
        }
        out.finish().expect("zip");
        let target = root.path().join("absent");
        for verb in ["backup inspect", "restore"] {
            let mut cmd = cli(&target, verb, &bad);
            if verb == "restore" {
                cmd.arg("--yes");
            }
            assert!(!cmd.output().expect("verify").status.success(), "{change}");
            assert!(!target.exists());
        }
    }
}

#[test]
fn streamed_records_authenticate_order_and_end() {
    let root = tempdir().unwrap();
    let dir = root.path().join("live");
    assert!(Running::start(command(&dir)).terminate().success());
    let pass = uuid::Uuid::new_v4().to_string();
    let secret = Some(pass.as_bytes());
    let payload = vec![b'x'; 3 * 1024 * 1024];
    fs::write(dir.join("server-cert.pem"), &payload).unwrap();
    let archive = mentischat::backup::create(&dir, None, secret, None).unwrap();
    let verified = mentischat::backup::verify(&archive, secret).unwrap();
    let dest = root.path().join("restored");
    verified.restore(&dest, false).unwrap();
    assert_eq!(fs::read(dest.join("server-cert.pem")).unwrap(), payload);
    let mut bytes = fs::read(&archive).unwrap();
    let record = 1024 * 1024 + 16;
    let boundary = 40 + record;
    fs::write(&archive, &bytes[..boundary]).unwrap();
    assert!(mentischat::backup::verify(&archive, secret).is_err());
    bytes[40..boundary + record].rotate_left(record);
    fs::write(&archive, &bytes).unwrap();
    assert!(mentischat::backup::verify(&archive, secret).is_err());
}
