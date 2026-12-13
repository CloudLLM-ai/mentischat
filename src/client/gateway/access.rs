//! Access token checks for the gateway: the interface the gateway calls.
//!
//! This is a placeholder that refuses every token until the real verifier
//! (Cloudflare Access RS256 tokens against the team's certificates) replaces
//! this file.

use reqwest::Url;

use crate::client::ClientError;

/// Which Cloudflare Access app's tokens the gateway accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessConfig {
    /// The Cloudflare team name: the token's issuer is
    /// `https://<team>.cloudflareaccess.com`.
    pub team: String,
    /// The Access app's AUD tag.
    pub audience: String,
    /// Where to fetch the signing certificates; `None` uses the team's own
    /// `/cdn-cgi/access/certs`.
    pub certs_url: Option<Url>,
}

/// Why a token was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// The token is not acceptable.
    Invalid,
}

impl Denied {
    /// A fixed word for the log.
    pub fn label(self) -> &'static str {
        "invalid"
    }
}

/// The verifier.
pub struct Access {
    _config: AccessConfig,
}

impl Access {
    /// A verifier for `config`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Transport`] when the verifier cannot be built.
    pub fn new(config: AccessConfig) -> Result<Self, ClientError> {
        Ok(Self { _config: config })
    }

    /// Check one `Cf-Access-Jwt-Assertion` value.
    ///
    /// # Errors
    ///
    /// The [`Denied`] reason; the request is refused with it.
    pub async fn verify(&self, _token: &str) -> Result<(), Denied> {
        Err(Denied::Invalid)
    }
}
