//! What the remote dashboard tells an agent about the server it is reached
//! at: its public address, from the `Host` the browser used, and, when the
//! server's certificate is self-signed, that certificate, which the agent
//! must trust with `--ca-file` because no public authority vouches for it.
//!
//! The loopback dashboard never uses this module: its prompt names the
//! daemon's own local address.

use std::path::Path;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;

use crate::prompt::PromptSpec;

/// Whether `hostport` is a `Host` worth copying into a prompt: a DNS name, an
/// IPv4 address or a bracketed IPv6 address, then optionally `:` and a port
/// from 1 to 65535. Nothing else (no user, path, space or control character)
/// is accepted, so a forged `Host` cannot smuggle text into the prompt.
///
/// # Examples
///
/// ```text
/// assert!(valid_host("203.0.113.10:9481"));
/// assert!(valid_host("chat.example.com"));
/// assert!(valid_host("[2001:db8::1]:9481"));
/// assert!(!valid_host("evil.example/path"));
/// assert!(!valid_host("user@evil.example"));
/// ```
pub(super) fn valid_host(hostport: &str) -> bool {
    let (host, port) = match hostport.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((host, "")) => (host, None),
            Some((host, tail)) => match tail.strip_prefix(':') {
                Some(port) => (host, Some(port)),
                None => return false,
            },
            None => return false,
        },
        None => match hostport.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (hostport, None),
        },
    };
    let bracketed = hostport.starts_with('[');
    let host_ok = if bracketed {
        host.parse::<std::net::Ipv6Addr>().is_ok()
    } else {
        valid_name(host)
    };
    host_ok && port.is_none_or(valid_port)
}

fn valid_port(port: &str) -> bool {
    port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u32>().is_ok_and(|p| (1..=65535).contains(&p))
}

/// A DNS name or dotted IPv4 address: labels of letters, digits and inner
/// hyphens, at most 63 characters each and 253 in all.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// One DER element: its tag, its content and what follows it.
fn tlv(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = der.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

/// Whether the certificate's issuer name is its subject name: it vouches for
/// itself, so only a copy of it can be trusted. `false` when `der` does not
/// parse.
pub(super) fn is_self_signed(der: &[u8]) -> bool {
    let issuer_and_subject = || {
        let (_, cert, _) = tlv(der)?;
        let (_, tbs, _) = tlv(cert)?;
        let mut rest = tbs;
        let (tag, _, after) = tlv(rest)?;
        if tag == 0xA0 {
            rest = after; // the optional version
        }
        let (_, _, rest) = tlv(rest)?; // serial number
        let (_, _, rest) = tlv(rest)?; // signature algorithm
        let (_, issuer, rest) = tlv(rest)?;
        let (_, _, rest) = tlv(rest)?; // validity
        let (_, subject, _) = tlv(rest)?;
        Some(issuer == subject)
    };
    issuer_and_subject().unwrap_or(false)
}

/// `spec` carrying `pem` as the certificate to trust, when there is one.
pub(super) fn with_ca<'a>(spec: PromptSpec<'a>, pem: Option<&'a str>) -> PromptSpec<'a> {
    match pem {
        Some(pem) => spec.with_ca(pem),
        None => spec,
    }
}

/// The server's certificate as PEM text, when the file at `path` holds a
/// single self-signed certificate (the one an agent has to be given); `None`
/// for a chain, a certificate another authority issued, or an unreadable file.
pub(super) fn self_signed_pem(path: &Path) -> Option<String> {
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(path)
        .ok()?
        .collect::<Result<_, _>>()
        .ok()?;
    let [only] = chain.as_slice() else {
        return None;
    };
    if !is_self_signed(only) {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let start = text.find("-----BEGIN CERTIFICATE-----")?;
    const END: &str = "-----END CERTIFICATE-----";
    let end = start + text[start..].find(END)? + END.len();
    Some(text[start..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names, addresses and ports a prompt may carry are accepted.
    #[test]
    fn test_valid_host_accepts_names_addresses_and_ports() {
        for ok in [
            "203.0.113.10:9481",
            "chat.example.com",
            "chat.example.com:443",
            "localhost",
            "[2001:db8::1]:9481",
            "[::1]",
        ] {
            assert!(valid_host(ok), "{ok}");
        }
    }

    /// Anything that could carry extra text is refused.
    #[test]
    fn test_valid_host_refuses_everything_else() {
        for bad in [
            "",
            "a b",
            "evil.example/path",
            "user@evil.example",
            "x:notaport",
            "x:0",
            "x:65536",
            "x:",
            "-a.example",
            "a..example",
            "ev!l.example",
            "[::1",
            "[::1]x",
            "[nope]",
            "evil.example:9481 && rm",
        ] {
            assert!(!valid_host(bad), "{bad}");
        }
    }

    /// A certificate that names itself as issuer is self-signed; one issued
    /// by another is not.
    #[test]
    fn test_is_self_signed_tells_a_root_from_a_leaf() {
        let root = rcgen::generate_simple_self_signed(vec!["a.example".into()]).unwrap();
        assert!(is_self_signed(root.cert.der()));

        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::new(vec![]).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Test CA");
        let issuer = rcgen::Issuer::new(ca_params, ca_key);
        let leaf_key = rcgen::KeyPair::generate().unwrap();
        let leaf = rcgen::CertificateParams::new(vec!["b.example".into()])
            .unwrap()
            .signed_by(&leaf_key, &issuer)
            .unwrap();
        assert!(!is_self_signed(leaf.der()));
        assert!(!is_self_signed(b"not a certificate"));
        assert!(!is_self_signed(&[]));
    }

    /// Only a file holding one self-signed certificate is offered as PEM.
    #[test]
    fn test_self_signed_pem_reads_only_a_lone_self_signed_certificate() {
        let dir = tempfile::tempdir().unwrap();
        let root = rcgen::generate_simple_self_signed(vec!["a.example".into()]).unwrap();
        let path = dir.path().join("cert.pem");
        std::fs::write(&path, format!("junk\n{}\nmore junk\n", root.cert.pem())).unwrap();
        let pem = self_signed_pem(&path).expect("a self-signed certificate");
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(pem.ends_with("-----END CERTIFICATE-----"));
        std::fs::write(&path, format!("{0}\n{0}", root.cert.pem())).unwrap();
        assert!(self_signed_pem(&path).is_none(), "a chain");
        assert!(self_signed_pem(&dir.path().join("missing.pem")).is_none());
    }
}
