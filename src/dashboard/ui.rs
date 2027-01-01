//! The dashboard's look: its style sheet, its display script and its fonts,
//! compiled into the binary.
//!
//! `GET /dashboard/assets/ui/<file>` answers **without the PIN**, because the
//! sign-in and first-time setup pages need them before anyone has one. They
//! are the same bytes in every installation and hold no data. Everything else
//! about the dashboard still applies: the daemon's loopback, `Host`, `Origin`
//! and `Sec-Fetch-Site` checks, and the dashboard's security headers
//! (Content-Security-Policy, `X-Frame-Options`, `nosniff`).
//!
//! The theme is the one of the MentisDB dashboard and mentisdb.com (32-bit
//! role-playing-game menus), so both products look like one family. Nothing
//! is fetched from another host: the fonts travel with their SIL Open Font
//! License texts (see `src/dashboard_static/ui/fonts/README.md`).
//!
//! # Caching
//!
//! The file names carry no version, so the browser keeps a copy but asks
//! again each time (`Cache-Control: private, no-cache`) with the `ETag` it
//! was given; an unchanged file answers `304 Not Modified` with no body, and
//! an upgraded daemon's new theme is seen on the next load.
//!
//! # Examples
//!
//! ```
//! use mentischat::dashboard::ui::{asset, UI_ASSETS, UI_PATH};
//!
//! assert_eq!(UI_PATH, "/dashboard/assets/ui/");
//! let theme = asset("theme.css").expect("the theme is embedded");
//! assert_eq!(theme.content_type, "text/css; charset=utf-8");
//! assert!(UI_ASSETS.iter().any(|a| a.path == "fonts/OFL-silkscreen.txt"));
//! assert!(asset("../index.html").is_none());
//! ```

use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

/// Where the theme's files are served, with the trailing slash.
pub const UI_PATH: &str = "/dashboard/assets/ui/";

/// The `Cache-Control` of every theme file: keep it, but revalidate it.
pub const UI_CACHE_CONTROL: &str = "private, no-cache";

const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const FONT: &str = "font/woff2";
const TEXT: &str = "text/plain; charset=utf-8";

/// One embedded file of the theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiAsset {
    /// Its path under [`UI_PATH`], for example `fonts/Silkscreen-Bold.woff2`.
    pub path: &'static str,
    /// The `Content-Type` it is served with.
    pub content_type: &'static str,
    /// Its bytes.
    pub body: &'static [u8],
}

macro_rules! ui_asset {
    ($path:literal, $content_type:expr) => {
        UiAsset {
            path: $path,
            content_type: $content_type,
            body: include_bytes!(concat!("../dashboard_static/ui/", $path)),
        }
    };
}

/// Every file of the theme; any other path under [`UI_PATH`] is `404`. The
/// fonts are under the SIL Open Font License, whose text has to travel with
/// them, so the licences are served too.
pub const UI_ASSETS: [UiAsset; 12] = [
    ui_asset!("theme.css", CSS),
    ui_asset!("retro.js", JS),
    ui_asset!("agents.js", JS),
    ui_asset!("update.js", JS),
    ui_asset!("fonts/PressStart2P-Regular.woff2", FONT),
    ui_asset!("fonts/Silkscreen-Regular.woff2", FONT),
    ui_asset!("fonts/Silkscreen-Bold.woff2", FONT),
    ui_asset!("fonts/AtkinsonHyperlegible-Regular.woff2", FONT),
    ui_asset!("fonts/AtkinsonHyperlegible-Bold.woff2", FONT),
    ui_asset!("fonts/OFL-pressstart2p.txt", TEXT),
    ui_asset!("fonts/OFL-silkscreen.txt", TEXT),
    ui_asset!("fonts/OFL-atkinsonhyperlegible.txt", TEXT),
];

/// The embedded file at `path` (relative to [`UI_PATH`], exactly as listed in
/// [`UI_ASSETS`]: no decoding, no `..`, no leading slash), if there is one.
pub fn asset(path: &str) -> Option<&'static UiAsset> {
    UI_ASSETS.iter().find(|asset| asset.path == path)
}

/// The strong `ETag` of `body`: the first 16 bytes of its SHA-256, quoted.
fn etag(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// `GET /dashboard/assets/ui/{*path}`, nested under `/dashboard`: the file
/// named by the raw (undecoded) path, `304` when `If-None-Match` names its
/// tag, else `404` with no body. Reading the raw path means a percent-encoded
/// name is simply not found, and nothing here can reject a request with
/// text of its own.
pub(crate) async fn serve(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri
        .path()
        .strip_prefix(UI_PATH)
        .or_else(|| uri.path().strip_prefix("/assets/ui/"))
        .unwrap_or_default();
    let Some(asset) = asset(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let tag = etag(asset.body);
    let caching = [
        (header::CACHE_CONTROL, UI_CACHE_CONTROL.to_string()),
        (header::ETAG, tag.clone()),
    ];
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|known| known.split(',').any(|known| known.trim() == tag));
    if unchanged {
        return (StatusCode::NOT_MODIFIED, caching).into_response();
    }
    (
        caching,
        [(header::CONTENT_TYPE, asset.content_type)],
        asset.body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_file_is_found_and_nothing_else() {
        for embedded in &UI_ASSETS {
            assert_eq!(asset(embedded.path), Some(embedded));
            assert!(!embedded.body.is_empty(), "{}", embedded.path);
        }
        for path in ["", "/theme.css", "fonts/", "fonts/README.md", "THEME.CSS"] {
            assert!(asset(path).is_none(), "{path}");
        }
    }

    #[test]
    fn tags_differ_by_content_and_are_quoted() {
        let a = etag(b"a");
        assert!(a.starts_with('"') && a.ends_with('"') && a.len() == 34);
        assert_ne!(a, etag(b"b"));
        assert_eq!(a, etag(b"a"));
    }
}
