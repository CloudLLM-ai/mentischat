//! Archive format and content guarantees: the stored key-derivation cost, the
//! passphrase rule, old archives still opening, hostile header costs and the
//! refusal of a key registry that appoints a role for a key it never binds.
mod common;
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{aead::AeadInPlace, KeyInit, XChaCha20Poly1305, XNonce};
use common::process::{command, Running};
use std::{fs, path::Path};
use tempfile::tempdir;

const STRONG: &[u8] = b"a passphrase of twelve+";

fn data_dir(root: &Path) -> std::path::PathBuf {
    let dir = root.join("live");
    assert!(Running::start(command(&dir)).terminate().success());
    dir
}

fn key(pass: &[u8], salt: &[u8], m: u32, t: u32, p: u32) -> XChaCha20Poly1305 {
    let params = Params::new(m, t, p, Some(32)).unwrap();
    let mut out = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(pass, salt, &mut out)
        .unwrap();
    XChaCha20Poly1305::new((&out).into())
}

fn nonce(prefix: &[u8], index: u64) -> XNonce {
    let mut n = [0u8; 24];
    n[..16].copy_from_slice(prefix);
    n[16..].copy_from_slice(&index.to_le_bytes());
    XNonce::from(n)
}

/// Rewrite a current archive as an `MCBACK02` one (legacy Argon2 cost, no
/// parameters in the header), the way an older daemon wrote it.
fn downgrade_to_v2(v3: &[u8], pass: &[u8]) -> Vec<u8> {
    let (salt, prefix) = (&v3[8..24], &v3[24..40]);
    let current = key(pass, salt, 64 * 1024, 3, 1);
    let legacy = key(pass, salt, 19 * 1024, 2, 1);
    let mut out = b"MCBACK02".to_vec();
    out.extend_from_slice(&v3[8..40]);
    let records: Vec<&[u8]> = v3[52..].chunks(1024 * 1024 + 16).collect();
    for (i, record) in records.iter().enumerate() {
        let last = i + 1 == records.len();
        let (aad_new, aad_old): (&[u8], &[u8]) = if last {
            (b"MCBACK03-final", b"MCBACK02-final")
        } else {
            (b"MCBACK03", b"MCBACK02")
        };
        let mut buf = record.to_vec();
        current
            .decrypt_in_place(&nonce(prefix, i as u64), aad_new, &mut buf)
            .unwrap();
        legacy
            .encrypt_in_place(&nonce(prefix, i as u64), aad_old, &mut buf)
            .unwrap();
        out.extend_from_slice(&buf);
    }
    out
}

#[test]
fn new_archives_carry_their_argon2_cost_under_the_new_magic() {
    let root = tempdir().unwrap();
    let dir = data_dir(root.path());
    let archive = mentischat::backup::create(&dir, None, Some(STRONG), None).unwrap();
    let bytes = fs::read(&archive).unwrap();
    assert_eq!(&bytes[..8], b"MCBACK03");
    let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    assert_eq!((word(40), word(44), word(48)), (64 * 1024, 3, 1));
    assert!(mentischat::backup::verify(&archive, Some(STRONG)).is_ok());
}

#[test]
fn older_mcback02_archives_still_open_with_their_old_cost() {
    let root = tempdir().unwrap();
    let dir = data_dir(root.path());
    let archive = mentischat::backup::create(&dir, None, Some(STRONG), None).unwrap();
    let legacy = root.path().join("legacy.mentischat");
    fs::write(
        &legacy,
        downgrade_to_v2(&fs::read(&archive).unwrap(), STRONG),
    )
    .unwrap();
    let checked = mentischat::backup::verify(&legacy, Some(STRONG)).expect("legacy archive opens");
    assert!(checked.includes_keys());
    assert!(mentischat::backup::verify(&legacy, Some(b"not the passphrase!!")).is_err());
}

#[test]
fn a_header_demanding_huge_memory_is_refused_before_any_derivation() {
    let root = tempdir().unwrap();
    let dir = data_dir(root.path());
    let archive = mentischat::backup::create(&dir, None, Some(STRONG), None).unwrap();
    let mut bytes = fs::read(&archive).unwrap();
    bytes[40..44].copy_from_slice(&(4u32 * 1024 * 1024).to_le_bytes());
    fs::write(&archive, &bytes).unwrap();
    let started = std::time::Instant::now();
    let err = mentischat::backup::verify(&archive, Some(STRONG))
        .map(|_| ())
        .expect_err("refused");
    assert!(err.to_string().contains("key derivation"), "{err}");
    assert!(
        started.elapsed().as_secs() < 2,
        "no derivation was attempted"
    );
}

#[test]
fn passphrases_under_twelve_characters_cannot_encrypt_an_archive() {
    let root = tempdir().unwrap();
    let dir = data_dir(root.path());
    for short in [&b"x"[..], b"elevenchars"] {
        let err = mentischat::backup::create(&dir, None, Some(short), None).expect_err("refused");
        assert!(err.to_string().contains("at least 12"), "{err}");
    }
    assert!(mentischat::backup::create(&dir, None, Some(b"twelve chars"), None).is_ok());
    assert!(
        dir.join("backups").read_dir().unwrap().count() <= 1,
        "no partial archive left behind"
    );
}

#[test]
fn a_registry_that_appoints_a_role_for_an_unbound_key_is_refused() {
    let root = tempdir().unwrap();
    let dir = data_dir(root.path());
    let key = "ab".repeat(32);
    let bind = format!(r#"{{"bind":{{"agent":"Mallory","key":"{key}","proof":"00"}}}}"#);
    let role = format!(r#"{{"role":{{"agent":"Mallory","key":"{key}","role":"chief_of_staff"}}}}"#);
    let make = |lines: &str, name: &str| {
        fs::write(dir.join("keys.jsonl"), lines).unwrap();
        mentischat::backup::create(&dir, Some(&root.path().join(name)), None, None).unwrap()
    };
    let forged = make(&format!("{role}\n"), "forged");
    let err = mentischat::backup::verify(&forged, None)
        .map(|_| ())
        .expect_err("forged registry refused");
    assert!(err.to_string().contains("role"), "{err}");
    let honest = make(&format!("{bind}\n{role}\n"), "honest");
    assert!(mentischat::backup::verify(&honest, None).is_ok());
    // A role for a different agent or key than the binding is still unbound.
    let other = role.replace("Mallory", "Eve");
    let mismatched = make(&format!("{bind}\n{other}\n"), "mismatched");
    assert!(mentischat::backup::verify(&mismatched, None).is_err());
}

#[test]
fn the_cli_refuses_a_short_passphrase_and_names_the_rule() {
    let root = tempdir().unwrap();
    let dir = data_dir(root.path());
    let out = command(&dir)
        .env("MENTISCHAT_BACKUP_PASSPHRASE", "short")
        .env_remove("MENTISCHAT_TLS_CERT")
        .env_remove("MENTISCHAT_TLS_KEY")
        .args(["backup", "--include-keys", "--output"])
        .arg(root.path().join("x"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("at least 12 characters"));
}
