//! The gateway's Cloudflare Access token check against a local certificates
//! server ([`common::access::TestAccess`]): what passes, each reason a token
//! is refused, key rotation, the refetch throttle, and serving cached keys
//! while the certificates are down.
#![cfg(feature = "e2e")]

mod common;

use common::access::{
    claims, claims_with, claims_without, jwk, key_set, now, sign, TestAccess, KEY_A_DER, KEY_A_N,
    KEY_B_DER, KEY_B_N, KID, TEAM,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use mentischat::client::gateway::access::{Access, AccessConfig, Caller, Denied};
use serde_json::json;

/// The caller the test tokens name.
fn someone() -> Caller {
    Caller {
        email: Some("someone@example.com".to_string()),
    }
}

async fn setup() -> (TestAccess, Access) {
    let server = TestAccess::start().await;
    let access = Access::new(server.config()).expect("access");
    (server, access)
}

#[tokio::test]
async fn a_token_access_would_send_passes() {
    let (server, access) = setup().await;
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
    // A second check is served from the cache.
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
    assert_eq!(server.hits(), 1);
    // A single-string aud passes too, as does a clone of the verifier.
    let token = sign(
        KEY_A_DER,
        Some(KID),
        &claims_with("aud", json!(server.config().audience)),
    );
    assert_eq!(access.clone().verify(&token).await, Ok(someone()));
}

#[tokio::test]
async fn no_token_is_missing() {
    let (server, access) = setup().await;
    assert_eq!(access.verify("").await, Err(Denied::Missing));
    assert_eq!(access.verify("   ").await, Err(Denied::Missing));
    assert_eq!(server.hits(), 0);
}

#[tokio::test]
async fn tokens_that_are_not_rs256_jwts_with_a_key_id_are_malformed() {
    let (server, access) = setup().await;
    for junk in ["abc", "a.b.c", "....", "eyJhbGciOiJSUzI1NiJ9.e30."] {
        assert_eq!(access.verify(junk).await, Err(Denied::Malformed), "{junk}");
    }
    let huge = "a".repeat(20 * 1024);
    assert_eq!(access.verify(&huge).await, Err(Denied::Malformed));
    let token = sign(KEY_A_DER, None, &claims());
    assert_eq!(access.verify(&token).await, Err(Denied::Malformed));
    // HS256 with the public modulus as the secret: the algorithm-confusion
    // attempt.
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some(KID.to_string());
    let secret = EncodingKey::from_secret(KEY_A_N.as_bytes()).expect("secret");
    let hs = jsonwebtoken::encode(&header, &claims(), &secret).expect("sign hs256");
    assert_eq!(access.verify(&hs).await, Err(Denied::Malformed));
    // Required claims, and one of the wrong type.
    for field in ["exp", "iss", "aud"] {
        let token = sign(KEY_A_DER, Some(KID), &claims_without(field));
        assert_eq!(
            access.verify(&token).await,
            Err(Denied::Malformed),
            "{field}"
        );
    }
    let token = sign(KEY_A_DER, Some(KID), &claims_with("exp", json!("tomorrow")));
    assert_eq!(access.verify(&token).await, Err(Denied::Malformed));
    // Only the claim checks needed the certificates, fetched once.
    assert_eq!(server.hits(), 1);
}

#[tokio::test]
async fn the_caller_is_the_tokens_email_when_it_has_one() {
    let (_server, access) = setup().await;
    let token = sign(KEY_A_DER, Some(KID), &claims_without("email"));
    assert_eq!(access.verify(&token).await, Ok(Caller { email: None }));
    let token = sign(
        KEY_A_DER,
        Some(KID),
        &claims_with("email", json!("a@b.example")),
    );
    assert_eq!(
        access.verify(&token).await,
        Ok(Caller {
            email: Some("a@b.example".to_string())
        })
    );
}

#[tokio::test]
async fn a_key_id_the_team_does_not_list_is_unknown() {
    let (server, access) = setup().await;
    assert_eq!(
        access.verify(&server.unknown_kid()).await,
        Err(Denied::UnknownKey)
    );
}

#[tokio::test]
async fn a_signature_by_another_key_is_bad() {
    let (server, access) = setup().await;
    assert_eq!(
        access.verify(&server.bad_signature()).await,
        Err(Denied::BadSignature)
    );
    // A payload swapped under a real signature.
    let good = server.token();
    let other = sign(
        KEY_A_DER,
        Some(KID),
        &claims_with("email", json!("x@evil.example")),
    );
    let parts: Vec<&str> = good.split('.').collect();
    let other_payload = other.split('.').nth(1).expect("payload");
    let forged = format!("{}.{}.{}", parts[0], other_payload, parts[2]);
    assert_eq!(access.verify(&forged).await, Err(Denied::BadSignature));
}

#[tokio::test]
async fn expiry_and_not_before_hold_with_30_seconds_of_leeway() {
    let (server, access) = setup().await;
    assert_eq!(access.verify(&server.expired()).await, Err(Denied::Expired));
    let token = sign(KEY_A_DER, Some(KID), &claims_with("exp", json!(now() - 10)));
    assert_eq!(access.verify(&token).await, Ok(someone()));
    let token = sign(
        KEY_A_DER,
        Some(KID),
        &claims_with("nbf", json!(now() + 300)),
    );
    assert_eq!(access.verify(&token).await, Err(Denied::NotYetValid));
    let token = sign(KEY_A_DER, Some(KID), &claims_with("nbf", json!(now() + 10)));
    assert_eq!(access.verify(&token).await, Ok(someone()));
}

#[tokio::test]
async fn another_team_or_another_app_is_refused() {
    let (server, access) = setup().await;
    assert_eq!(
        access.verify(&server.wrong_issuer()).await,
        Err(Denied::WrongIssuer)
    );
    assert_eq!(
        access.verify(&server.wrong_audience()).await,
        Err(Denied::WrongAudience)
    );
}

#[tokio::test]
async fn a_key_rotated_in_after_the_first_fetch_is_picked_up() {
    let (server, access) = setup().await;
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
    assert_eq!(server.hits(), 1);
    server.set_keys(key_set(&[jwk(KID, KEY_A_N), jwk("b", KEY_B_N)]));
    let b = sign(KEY_B_DER, Some("b"), &claims());
    assert_eq!(access.verify(&b).await, Ok(someone()));
    assert_eq!(server.hits(), 2);
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
}

#[tokio::test]
async fn a_refetch_replaces_the_set_so_a_withdrawn_key_stops_verifying() {
    let (server, access) = setup().await;
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
    server.set_keys(key_set(&[jwk("b", KEY_B_N)]));
    let b = sign(KEY_B_DER, Some("b"), &claims());
    assert_eq!(access.verify(&b).await, Ok(someone()));
    assert_eq!(
        access.verify(&server.token()).await,
        Err(Denied::UnknownKey)
    );
}

#[tokio::test]
async fn made_up_key_ids_cause_at_most_one_refetch_a_minute() {
    let (server, access) = setup().await;
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
    for i in 0..50 {
        let junk = sign(KEY_A_DER, Some(&format!("junk-{i}")), &claims());
        assert_eq!(access.verify(&junk).await, Err(Denied::UnknownKey));
    }
    // The first fill, then one refetch for the first unknown key id.
    assert_eq!(server.hits(), 2);
    // A real rotation inside the same minute waits for the next window.
    server.set_keys(key_set(&[jwk(KID, KEY_A_N), jwk("b", KEY_B_N)]));
    let b = sign(KEY_B_DER, Some("b"), &claims());
    assert_eq!(access.verify(&b).await, Err(Denied::UnknownKey));
    assert_eq!(server.hits(), 2);
}

#[tokio::test]
async fn concurrent_misses_share_one_fetch() {
    let (server, access) = setup().await;
    let token = server.token();
    let checks: Vec<_> = (0..20)
        .map(|_| {
            let access = access.clone();
            let token = token.clone();
            tokio::spawn(async move { access.verify(&token).await })
        })
        .collect();
    for check in checks {
        assert_eq!(check.await.expect("join"), Ok(someone()));
    }
    assert_eq!(server.hits(), 1);
}

#[tokio::test]
async fn cached_keys_keep_serving_while_the_certificates_are_down() {
    let (server, access) = setup().await;
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
    server.set_down(true);
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
    assert_eq!(
        access.verify(&server.unknown_kid()).await,
        Err(Denied::CertsUnavailable)
    );
    assert_eq!(access.verify(&server.token()).await, Ok(someone()));
    assert_eq!(server.hits(), 2);
}

#[tokio::test]
async fn with_no_certificates_ever_fetched_every_token_fails_closed_without_hammering() {
    let (server, access) = setup().await;
    server.set_down(true);
    for _ in 0..10 {
        assert_eq!(
            access.verify(&server.token()).await,
            Err(Denied::CertsUnavailable)
        );
    }
    assert_eq!(server.hits(), 1);
}

#[tokio::test]
async fn an_unreachable_or_garbled_certificates_url_fails_closed() {
    // Nothing listens on this port once the listener is dropped.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let server = TestAccess::start().await;
    let mut config = server.config();
    config.certs_url = Some(format!("http://{addr}/certs").parse().expect("url"));
    let unreachable = Access::new(config).expect("access");
    assert_eq!(
        unreachable.verify(&server.token()).await,
        Err(Denied::CertsUnavailable)
    );

    let (server, access) = setup().await;
    server.set_keys(json!("not a key set"));
    assert_eq!(
        access.verify(&server.token()).await,
        Err(Denied::CertsUnavailable)
    );

    // Keys that are not RS256 RSA keys, or lack a key id, are skipped.
    let (server, access) = setup().await;
    server.set_keys(key_set(&[
        json!({ "kid": KID, "kty": "EC", "crv": "P-256", "x": "AA", "y": "AA" }),
        json!({ "kid": "rs512", "kty": "RSA", "alg": "RS512", "e": "AQAB", "n": KEY_A_N.trim() }),
        json!({ "kty": "RSA", "alg": "RS256", "e": "AQAB", "n": KEY_A_N.trim() }),
    ]));
    assert_eq!(
        access.verify(&server.token()).await,
        Err(Denied::UnknownKey)
    );
    let rs512_tok = sign(KEY_A_DER, Some("rs512"), &claims());
    assert_eq!(access.verify(&rs512_tok).await, Err(Denied::UnknownKey));
}

#[test]
fn the_configuration_is_checked() {
    let config = |team: &str, audience: &str| AccessConfig {
        team: team.to_string(),
        audience: audience.to_string(),
        certs_url: None,
    };
    assert!(Access::new(config(TEAM, "tag")).is_ok());
    for team in ["", "Aseryx", "evil.example/", "a b", &"x".repeat(64)] {
        assert!(Access::new(config(team, "tag")).is_err(), "{team}");
    }
    assert!(Access::new(config(TEAM, " ")).is_err());
    let debug = format!(
        "{:?}",
        Access::new(config("aseryx", "tag")).expect("access")
    );
    assert!(debug.contains("https://aseryx.cloudflareaccess.com/cdn-cgi/access/certs"));
}

#[test]
fn every_reason_has_a_fixed_log_word() {
    let all = [
        (Denied::Missing, "missing"),
        (Denied::Malformed, "malformed"),
        (Denied::UnknownKey, "unknown_key"),
        (Denied::BadSignature, "bad_signature"),
        (Denied::Expired, "expired"),
        (Denied::NotYetValid, "not_yet_valid"),
        (Denied::WrongIssuer, "wrong_issuer"),
        (Denied::WrongAudience, "wrong_audience"),
        (Denied::CertsUnavailable, "certs_unavailable"),
    ];
    for (denied, word) in all {
        assert_eq!(denied.label(), word);
        assert_eq!(denied.to_string(), word);
    }
}

/// The certificates fetch does not follow redirects: a certificates URL that
/// redirects (to keys an attacker chose, or to an internal address) yields
/// no keys, so every token fails closed and the redirect target is never
/// asked.
#[tokio::test]
async fn the_certificates_fetch_does_not_follow_redirects() {
    let server = TestAccess::start().await;
    let target = server.config().certs_url.expect("certs url");
    let app = axum::Router::new().route(
        "/cdn-cgi/access/certs",
        axum::routing::get(move || {
            let target = target.to_string();
            async move { axum::response::Redirect::temporary(&target) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await });
    let mut config = server.config();
    config.certs_url = Some(
        format!("http://{addr}/cdn-cgi/access/certs")
            .parse()
            .expect("url"),
    );
    let access = Access::new(config).expect("access");
    assert_eq!(
        access.verify(&server.token()).await,
        Err(Denied::CertsUnavailable)
    );
    assert_eq!(server.hits(), 0, "the redirect target was not fetched");
}

/// Token length cap (`MAX_TOKEN_BYTES = 16 KiB`) and certificates document
/// cap (`MAX_CERTS_BYTES = 256 KiB`) are enforced at exact boundaries.
#[tokio::test]
async fn token_and_certs_size_limits_are_enforced_at_exact_boundaries() {
    use tokio::io::AsyncWriteExt;

    // 1. Valid RS256 JWT of exact 16 KiB passes; valid RS256 JWT of >16 KiB is Malformed.
    let (server, access) = setup().await;
    let base_len = sign(KEY_A_DER, Some(KID), &claims_with("pad", json!(""))).len();
    // Each 3 raw bytes adds 4 base64url chars; binary-search / adjust exact encoded length.
    let target = 16 * 1024;
    let mut raw_pad = (target - base_len) * 3 / 4;
    let mut exact_tok = sign(
        KEY_A_DER,
        Some(KID),
        &claims_with("pad", json!("a".repeat(raw_pad))),
    );
    while exact_tok.len() < target {
        raw_pad += 1;
        exact_tok = sign(
            KEY_A_DER,
            Some(KID),
            &claims_with("pad", json!("a".repeat(raw_pad))),
        );
    }
    while exact_tok.len() > target {
        raw_pad -= 1;
        exact_tok = sign(
            KEY_A_DER,
            Some(KID),
            &claims_with("pad", json!("a".repeat(raw_pad))),
        );
    }
    assert!(
        exact_tok.len() <= target && exact_tok.len() >= target - 3,
        "len={}",
        exact_tok.len()
    );
    // Pad trailing whitespace? No, trim() strips whitespace; exact_tok.len() is within 3 bytes of 16384.
    // Adjust exact length to 16384 using a 0..=2 byte shorter key name if needed.
    let mut exact_16k = None;
    for extra_key in ["p", "pa", "pad", "padd"] {
        for delta in 0..4usize {
            let tok = sign(
                KEY_A_DER,
                Some(KID),
                &claims_with(extra_key, json!("a".repeat(raw_pad + delta))),
            );
            if tok.len() == target {
                exact_16k = Some(tok);
                break;
            }
        }
        if exact_16k.is_some() {
            break;
        }
    }
    let exact_16k = exact_16k.expect("constructed exact 16 KiB JWT");
    assert_eq!(exact_16k.len(), 16 * 1024);
    assert_eq!(access.verify(&exact_16k).await, Ok(someone()));

    let over_16k = sign(
        KEY_A_DER,
        Some(KID),
        &claims_with("pad", json!("a".repeat(raw_pad + 16))),
    );
    assert!(over_16k.len() > 16 * 1024);
    assert_eq!(access.verify(&over_16k).await, Err(Denied::Malformed));

    // 2. Certs document of exact 256 KiB (with Content-Length) passes.
    let jwks = key_set(&[jwk(KID, KEY_A_N)]).to_string();
    let max_certs = 256 * 1024;
    let exact_body = format!("{jwks}{}", " ".repeat(max_certs - jwks.len()));
    assert_eq!(exact_body.len(), max_certs);

    let serve_raw = |response_bytes: Vec<u8>| async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
                let _ = sock.write_all(&response_bytes).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}/certs")
    };

    let exact_http = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        exact_body.len(),
        exact_body
    );
    let mut cfg = server.config();
    cfg.certs_url = Some(serve_raw(exact_http.into_bytes()).await.parse().unwrap());
    let ok_access = Access::new(cfg).unwrap();
    assert_eq!(ok_access.verify(&server.token()).await, Ok(someone()));

    // 3. Chunked certs document of 256 KiB + 1 (no Content-Length) is rejected by body.len() > MAX_CERTS_BYTES.
    let over_body = format!("{jwks}{}", " ".repeat(max_certs + 1 - jwks.len()));
    assert_eq!(over_body.len(), max_certs + 1);
    let chunked_http = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        over_body.len(),
        over_body
    );
    let mut cfg = server.config();
    cfg.certs_url = Some(serve_raw(chunked_http.into_bytes()).await.parse().unwrap());
    let over_access = Access::new(cfg).unwrap();
    assert_eq!(
        over_access.verify(&server.token()).await,
        Err(Denied::CertsUnavailable)
    );
}
