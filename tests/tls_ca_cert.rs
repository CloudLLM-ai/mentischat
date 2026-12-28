//! Issue #76: `openssl req -x509` makes a CA:TRUE certificate unless told
//! `CA:FALSE`, and clients refuse one as a server certificate
//! (`CaUsedAsEndEntity`). `mentischat check-config` warns about it, and the
//! README's command keeps the constraint.

mod common;

use common::process::command;
use std::process::Stdio;

/// Write a certificate and key for `ca` and run `check-config` on them.
/// Returns the exit code and stderr.
fn check_with(ca: rcgen::IsCa) -> (Option<i32>, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let key = rcgen::KeyPair::generate().expect("key");
    let mut params =
        rcgen::CertificateParams::new(vec!["203.0.113.7".to_string()]).expect("params");
    params.is_ca = ca;
    let cert = params.self_signed(&key).expect("self signed");
    let (cert_path, key_path) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, key.serialize_pem()).unwrap();
    let out = command(dir.path())
        .arg("check-config")
        .env("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0")
        .env("MENTISCHAT_PUBLIC_HOST", "*")
        .env("MENTISCHAT_TLS_CERT", &cert_path)
        .env("MENTISCHAT_TLS_KEY", &key_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("runs");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A CA:TRUE certificate is warned about, with the fixed command, and
/// check-config still succeeds: a warning, not a refusal.
#[test]
fn test_check_config_warns_for_a_ca_true_certificate() {
    let (code, stderr) = check_with(rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained));
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stderr.contains("CA:TRUE"), "{stderr}");
    assert!(stderr.contains("CaUsedAsEndEntity"), "{stderr}");
    assert!(
        stderr.contains("basicConstraints=critical,CA:FALSE"),
        "{stderr}"
    );
}

/// A certificate that is not a CA (no constraint, or an explicit cA false)
/// draws no warning.
#[test]
fn test_check_config_does_not_warn_for_a_ca_false_certificate() {
    for ca in [rcgen::IsCa::NoCa, rcgen::IsCa::ExplicitNoCa] {
        let (code, stderr) = check_with(ca);
        assert_eq!(code, Some(0), "{stderr}");
        assert!(!stderr.contains("CA:TRUE"), "{stderr}");
    }
}

/// The README's self-signed command keeps `CA:FALSE`, and every `openssl req`
/// in the docs carries it.
#[test]
fn test_readme_self_signed_command_keeps_ca_false() {
    let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"))
        .expect("README.md");
    let commands = readme.matches("openssl req").count();
    assert!(commands >= 1, "the README has the self-signed command");
    assert!(
        readme.matches("basicConstraints=critical,CA:FALSE").count() >= commands,
        "every `openssl req` in the README needs -addext basicConstraints=critical,CA:FALSE"
    );
}
