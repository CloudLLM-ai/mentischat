//! Cloudflare Access token checks for the HTTP gateway.
//!
//! Access forwards every request it lets through with a signed
//! `Cf-Access-Jwt-Assertion` header. The gateway checks that token itself, so
//! a misrouted tunnel or a process of another user on the machine cannot use
//! its keys. A process of the same user does not need the gateway: it can read
//! the key files the gateway signs with. A token passes only with:
//!
//! - an RS256 signature by a key the team publishes at
//!   `https://<team>.cloudflareaccess.com/cdn-cgi/access/certs`;
//! - `iss` equal to `https://<team>.cloudflareaccess.com`;
//! - `aud` containing the Access app's AUD tag;
//! - `exp` in the future and `nbf`, when present, in the past, each with 30
//!   seconds of leeway for clock skew.
//!
//! The keys are fetched with a ten-second timeout and cached by key id
//! (`kid`). The first fetch fills the cache. After that, a token naming a key
//! id the cache does not hold triggers a refetch, at most once every 60
//! seconds, so made-up key ids cannot turn the gateway into a request cannon
//! against Cloudflare. A failed fetch waits out the same 60 seconds. A
//! successful refetch replaces the whole set, so a key Cloudflare withdrew
//! stops verifying; a failed one leaves the cached keys serving. With no
//! usable key the check fails closed.
//!
//! All token parsing is `jsonwebtoken`'s: this module only reads the header
//! it decodes and maps its errors.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use parking_lot::Mutex;
use serde::Deserialize;

use super::GatewayConfigError;
use crate::client::ClientError;

/// How long one certificates fetch may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Shortest wait between refetches (after the first fill) and after a failure.
const REFETCH_EVERY: Duration = Duration::from_secs(60);
/// Clock skew tolerated on `exp` and `nbf`, in seconds.
const LEEWAY_SECS: u64 = 30;
/// Longest token accepted; Access tokens are about 1 KiB.
const MAX_TOKEN_BYTES: usize = 16 * 1024;
/// Largest certificates document accepted.
const MAX_CERTS_BYTES: usize = 256 * 1024;

/// Which Access app's tokens are accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessConfig {
    /// The Cloudflare Zero Trust team name: the `<team>` of
    /// `https://<team>.cloudflareaccess.com`, which is also the issuer.
    pub team: String,
    /// The Access app's AUD tag, which every token's `aud` must contain.
    pub audience: String,
    /// Where the signing keys are published. `None` means
    /// `https://<team>.cloudflareaccess.com/cdn-cgi/access/certs`; tests pass
    /// a local server.
    pub certs_url: Option<reqwest::Url>,
}

impl AccessConfig {
    /// Check the settings without building a verifier.
    ///
    /// # Errors
    ///
    /// [`GatewayConfigError`] when `team` is not a team name (1 to 63
    /// lower-case letters, digits and `-`) or `audience` is empty.
    pub fn validate(&self) -> Result<(), GatewayConfigError> {
        let valid_team = !self.team.is_empty()
            && self.team.len() <= 63
            && self
                .team
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid_team {
            return Err(GatewayConfigError(
                "the Access team is a Cloudflare team name: lower-case letters, digits and '-'"
                    .to_string(),
            ));
        }
        if self.audience.trim().is_empty() {
            return Err(GatewayConfigError(
                "the Access audience (AUD tag) is empty".to_string(),
            ));
        }
        Ok(())
    }
}

/// Why a token was refused.
///
/// No variant carries any part of the token. [`label`](Self::label) is a
/// fixed word, safe to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// No token: the header was absent or empty.
    Missing,
    /// Not a JWT, too long, not RS256, without a key id, or missing a
    /// required claim (`exp`, `iss`, `aud`) or one of the wrong type.
    Malformed,
    /// Signed with a key id the team's certificates do not list (or the
    /// refetch that could list it is not due yet).
    UnknownKey,
    /// The signature does not verify under the key its key id names.
    BadSignature,
    /// Past its `exp`, beyond the leeway.
    Expired,
    /// Before its `nbf`, beyond the leeway.
    NotYetValid,
    /// Issued by another team.
    WrongIssuer,
    /// Issued for another Access app.
    WrongAudience,
    /// The certificates could not be fetched and no cached key matches.
    CertsUnavailable,
}

impl Denied {
    /// The reason as one snake_case word, for the log.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::client::gateway::access::Denied;
    ///
    /// assert_eq!(Denied::WrongAudience.label(), "wrong_audience");
    /// ```
    pub fn label(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Malformed => "malformed",
            Self::UnknownKey => "unknown_key",
            Self::BadSignature => "bad_signature",
            Self::Expired => "expired",
            Self::NotYetValid => "not_yet_valid",
            Self::WrongIssuer => "wrong_issuer",
            Self::WrongAudience => "wrong_audience",
            Self::CertsUnavailable => "certs_unavailable",
        }
    }
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl std::error::Error for Denied {}

/// Who a verified token is for.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Caller {
    /// The token's `email` claim: set for a person's token, absent for a
    /// service token.
    pub email: Option<String>,
}

/// A verifier of Access tokens for one app. Cheap to clone: clones share the
/// key cache.
#[derive(Clone)]
pub struct Access {
    inner: Arc<Inner>,
}

struct Inner {
    team: String,
    certs_url: reqwest::Url,
    validation: Validation,
    http: reqwest::Client,
    /// Lock order: `fetching` before `cache`. `cache` is never held across an
    /// `.await`.
    cache: Mutex<Cache>,
    /// Held across a fetch on purpose, so concurrent misses share one request.
    fetching: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct Cache {
    keys: HashMap<String, Arc<DecodingKey>>,
    /// Whether a fetch has ever succeeded; the first one is not throttled.
    filled: bool,
    /// No fetch before this instant.
    next_fetch: Option<Instant>,
}

/// A JSON Web Key Set, as Access publishes it.
#[derive(Deserialize)]
struct KeySet {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    alg: Option<String>,
    n: Option<String>,
    e: Option<String>,
}

impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Access")
            .field("team", &self.inner.team)
            .field("certs_url", &self.inner.certs_url.as_str())
            .finish_non_exhaustive()
    }
}

impl Access {
    /// A verifier for `config`. Nothing is fetched until the first token.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when `team` is not a team name (1 to 63
    /// lower-case letters, digits and `-`) or `audience` is empty, and
    /// [`ClientError::Transport`] when the HTTP client cannot be built.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::client::gateway::access::{Access, AccessConfig};
    ///
    /// let config = |team: &str| AccessConfig {
    ///     team: team.to_string(),
    ///     audience: "aud-tag".to_string(),
    ///     certs_url: None,
    /// };
    /// assert!(Access::new(config("aseryx")).is_ok());
    /// assert!(Access::new(config("evil.example/")).is_err());
    /// ```
    pub fn new(config: AccessConfig) -> Result<Self, ClientError> {
        config
            .validate()
            .map_err(|e| ClientError::Usage(e.to_string()))?;
        let AccessConfig {
            team,
            audience,
            certs_url,
        } = config;
        let issuer = format!("https://{team}.cloudflareaccess.com");
        let certs_url = match certs_url {
            Some(url) => url,
            None => reqwest::Url::parse(&format!("{issuer}/cdn-cgi/access/certs"))
                .map_err(|e| ClientError::Usage(format!("Access certificates URL: {e}")))?,
        };
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[&issuer]);
        validation.set_audience(&[&audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.leeway = LEEWAY_SECS;
        validation.validate_nbf = true;
        let http = reqwest::Client::builder()
            .timeout(FETCH_TIMEOUT)
            // The keys come from the one URL Access publishes them at; a
            // redirect is never a legitimate answer, and following one would
            // let a hijacked response point the fetch at keys or hosts of
            // its choosing.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ClientError::Transport(format!("Access certificates client: {e}")))?;
        Ok(Self {
            inner: Arc::new(Inner {
                team,
                certs_url,
                validation,
                http,
                cache: Mutex::new(Cache::default()),
                fetching: tokio::sync::Mutex::new(()),
            }),
        })
    }

    /// Check one `Cf-Access-Jwt-Assertion` value; pass `""` when the header
    /// is absent.
    ///
    /// # Errors
    ///
    /// The [`Denied`] reason the token is refused for.
    pub async fn verify(&self, token: &str) -> Result<Caller, Denied> {
        let token = token.trim();
        if token.is_empty() {
            return Err(Denied::Missing);
        }
        if token.len() > MAX_TOKEN_BYTES {
            return Err(Denied::Malformed);
        }
        let header = jsonwebtoken::decode_header(token).map_err(|_| Denied::Malformed)?;
        if header.alg != Algorithm::RS256 {
            return Err(Denied::Malformed);
        }
        let kid = header.kid.ok_or(Denied::Malformed)?;
        let key = self.key(&kid).await?;
        jsonwebtoken::decode::<Caller>(token, &key, &self.inner.validation)
            .map(|decoded| decoded.claims)
            .map_err(|e| denied(e.kind()))
    }

    /// The key for `kid`: from the cache, or from a fetch when one is due.
    async fn key(&self, kid: &str) -> Result<Arc<DecodingKey>, Denied> {
        if let Some(key) = self.cached(kid) {
            return Ok(key);
        }
        let _fetching = self.inner.fetching.lock().await;
        // Another caller may have fetched while this one waited.
        if let Some(key) = self.cached(kid) {
            return Ok(key);
        }
        let (due, filled) = {
            let cache = self.inner.cache.lock();
            let due = cache.next_fetch.is_none_or(|at| Instant::now() >= at);
            (due, cache.filled)
        };
        if !due {
            return Err(if filled {
                Denied::UnknownKey
            } else {
                Denied::CertsUnavailable
            });
        }
        let fetched = self.fetch().await;
        let mut cache = self.inner.cache.lock();
        let ok = fetched.is_some();
        // The first successful fill leaves the next fetch due at once, so a
        // key rotated in right after start is still picked up.
        if !(ok && !cache.filled) {
            cache.next_fetch = Some(Instant::now() + REFETCH_EVERY);
        }
        if let Some(keys) = fetched {
            cache.keys = keys;
            cache.filled = true;
        }
        match cache.keys.get(kid) {
            Some(key) => Ok(Arc::clone(key)),
            None if ok => Err(Denied::UnknownKey),
            None => Err(Denied::CertsUnavailable),
        }
    }

    fn cached(&self, kid: &str) -> Option<Arc<DecodingKey>> {
        self.inner.cache.lock().keys.get(kid).cloned()
    }

    /// The team's RS256 keys by key id, or `None` when they cannot be fetched
    /// or read. Keys that are not RSA, name another algorithm or lack a key
    /// id are skipped.
    async fn fetch(&self) -> Option<HashMap<String, Arc<DecodingKey>>> {
        let response = self
            .inner
            .http
            .get(self.inner.certs_url.clone())
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_CERTS_BYTES as u64)
        {
            return None;
        }
        let body = response.bytes().await.ok()?;
        if body.len() > MAX_CERTS_BYTES {
            return None;
        }
        let set: KeySet = serde_json::from_slice(&body).ok()?;
        let keys = set
            .keys
            .into_iter()
            .filter(|k| k.kty == "RSA" && k.alg.as_deref().is_none_or(|a| a == "RS256"))
            .filter_map(|k| {
                let key =
                    DecodingKey::from_rsa_components(k.n.as_deref()?, k.e.as_deref()?).ok()?;
                Some((k.kid?, Arc::new(key)))
            })
            .collect();
        Some(keys)
    }
}

/// The refusal for a failed `jsonwebtoken` decode.
fn denied(kind: &ErrorKind) -> Denied {
    match kind {
        ErrorKind::InvalidSignature => Denied::BadSignature,
        ErrorKind::ExpiredSignature => Denied::Expired,
        ErrorKind::ImmatureSignature => Denied::NotYetValid,
        ErrorKind::InvalidIssuer => Denied::WrongIssuer,
        ErrorKind::InvalidAudience => Denied::WrongAudience,
        _ => Denied::Malformed,
    }
}
