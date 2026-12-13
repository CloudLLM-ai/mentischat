//! A stand-in for Cloudflare Access in tests: a local certificates server
//! (JWKS over HTTP on a port the OS chose) and tokens signed the way Access
//! signs them.
//!
//! The keys are the test-only RSA keys under `tests/fixtures/access/`, made
//! with `openssl genrsa 2048`: `key_*.der` is the PKCS#1 private key and
//! `key_*.n` its base64url modulus (exponent 65537). The server lists key `a`
//! under key id [`KID`]; key `b` signs the `bad_signature` token and can be
//! rotated in with [`TestAccess::set_keys`].

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use mentischat::client::gateway::access::AccessConfig;
use parking_lot::Mutex;
use serde_json::{json, Value};

/// The team the tokens are issued by.
pub const TEAM: &str = "testteam";
/// The Access app's AUD tag the tokens are issued for.
pub const AUDIENCE: &str = "test-app-aud-tag";
/// The issuer `TEAM` implies.
pub const ISSUER: &str = "https://testteam.cloudflareaccess.com";
/// The key id the server lists key `a` under.
pub const KID: &str = "test-key-a";

/// Key `a`, the one the server lists.
pub const KEY_A_DER: &[u8] = include_bytes!("../fixtures/access/key_a.der");
/// Key `a`'s modulus.
pub const KEY_A_N: &str = include_str!("../fixtures/access/key_a.n");
/// Key `b`, which the server does not list unless rotated in.
pub const KEY_B_DER: &[u8] = include_bytes!("../fixtures/access/key_b.der");
/// Key `b`'s modulus.
pub const KEY_B_N: &str = include_str!("../fixtures/access/key_b.n");

/// What the certificates server serves and has seen.
struct Certs {
    set: Mutex<Value>,
    hits: AtomicUsize,
    down: AtomicBool,
}

/// A running certificates server and the tokens that go with it. The server
/// runs on the test's runtime and stops with it.
pub struct TestAccess {
    certs: Arc<Certs>,
    certs_url: reqwest::Url,
}

async fn serve_certs(State(certs): State<Arc<Certs>>) -> Response {
    certs.hits.fetch_add(1, Ordering::SeqCst);
    if certs.down.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let body = certs.set.lock().to_string();
    ([("content-type", "application/json")], body).into_response()
}

/// A JWK for an RS256 key with modulus `n`.
pub fn jwk(kid: &str, n: &str) -> Value {
    json!({ "kid": kid, "kty": "RSA", "alg": "RS256", "use": "sig", "e": "AQAB", "n": n.trim() })
}

/// A key set as Access publishes it.
pub fn key_set(keys: &[Value]) -> Value {
    json!({ "keys": keys, "public_cert": {}, "public_certs": [] })
}

/// Seconds since the Unix epoch.
pub fn now() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    i64::try_from(secs).expect("time fits")
}

/// The claims Access sends, valid for five more minutes.
pub fn claims() -> Value {
    json!({
        "iss": ISSUER,
        "aud": [AUDIENCE],
        "email": "someone@example.com",
        "iat": now() - 10,
        "nbf": now() - 10,
        "exp": now() + 300,
        "sub": "user-id",
        "type": "app",
    })
}

/// [`claims`] with `field` set to `value`.
pub fn claims_with(field: &str, value: Value) -> Value {
    let mut c = claims();
    c[field] = value;
    c
}

/// [`claims`] without `field`.
pub fn claims_without(field: &str) -> Value {
    let mut c = claims();
    c.as_object_mut().expect("object").remove(field);
    c
}

/// `claims` signed RS256 with the PKCS#1 key `der`, under key id `kid`.
pub fn sign(der: &[u8], kid: Option<&str>, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = kid.map(str::to_string);
    jsonwebtoken::encode(&header, claims, &EncodingKey::from_rsa_der(der)).expect("sign")
}

impl TestAccess {
    /// A certificates server listing key `a` under [`KID`].
    pub async fn start() -> Self {
        Self::serving(&[jwk(KID, KEY_A_N)]).await
    }

    /// A certificates server listing `keys`.
    pub async fn serving(keys: &[Value]) -> Self {
        let certs = Arc::new(Certs {
            set: Mutex::new(key_set(keys)),
            hits: AtomicUsize::new(0),
            down: AtomicBool::new(false),
        });
        let app = Router::new()
            .route("/cdn-cgi/access/certs", get(serve_certs))
            .with_state(Arc::clone(&certs));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await });
        let certs_url = format!("http://{addr}/cdn-cgi/access/certs")
            .parse()
            .expect("url");
        Self { certs, certs_url }
    }

    /// The configuration that verifies this server's tokens.
    pub fn config(&self) -> AccessConfig {
        AccessConfig {
            team: TEAM.to_string(),
            audience: AUDIENCE.to_string(),
            certs_url: Some(self.certs_url.clone()),
        }
    }

    /// A token Access would send: passes.
    pub fn token(&self) -> String {
        sign(KEY_A_DER, Some(KID), &claims())
    }

    /// Expired two minutes ago, past the leeway.
    pub fn expired(&self) -> String {
        sign(
            KEY_A_DER,
            Some(KID),
            &claims_with("exp", json!(now() - 120)),
        )
    }

    /// Issued for another Access app.
    pub fn wrong_audience(&self) -> String {
        sign(
            KEY_A_DER,
            Some(KID),
            &claims_with("aud", json!(["another-app"])),
        )
    }

    /// Issued by another team.
    pub fn wrong_issuer(&self) -> String {
        sign(
            KEY_A_DER,
            Some(KID),
            &claims_with("iss", json!("https://otherteam.cloudflareaccess.com")),
        )
    }

    /// Under a key id the server does not list.
    pub fn unknown_kid(&self) -> String {
        sign(KEY_A_DER, Some("not-a-listed-key"), &claims())
    }

    /// Under [`KID`], but signed with key `b`.
    pub fn bad_signature(&self) -> String {
        sign(KEY_B_DER, Some(KID), &claims())
    }

    /// Requests the server has answered, failed ones included.
    pub fn hits(&self) -> usize {
        self.certs.hits.load(Ordering::SeqCst)
    }

    /// Serve `set` from now on.
    pub fn set_keys(&self, set: Value) {
        *self.certs.set.lock() = set;
    }

    /// Answer every request with 503 while `down`.
    pub fn set_down(&self, down: bool) {
        self.certs.down.store(down, Ordering::SeqCst);
    }
}
