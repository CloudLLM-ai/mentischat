//! The files of the dashboard's 3D "World" view, compiled into the binary.
//!
//! The World draws the chat as a 32-bit role-playing game: every room a
//! building on a tiled island, every agent a sprite made from its avatar,
//! traffic as sparks, paper planes and a town crier; a room's hall shows its
//! members around a table with speech bubbles, and the operator can speak
//! there through the dashboard's existing signed send and room actions. Its
//! code lives in `src/dashboard_static/world/`; it reads the live event stream
//! (`GET /dashboard/api/events`) and falls back to the polled dashboard APIs.
//!
//! `GET /dashboard/assets/world/<file>` serves those files **behind the PIN**,
//! like the dashboard page that loads them: they hold no data, but nothing
//! needs them before signing in. The engine is the one of the MentisDB
//! dashboard's 3D memory view (flat-shaded blocks on a tiled floor, low
//! resolution with dithered 15-bit colour while the CRT is on), built on an
//! unmodified three.js r185 release that is stored gzip-compressed and sent
//! with `Content-Encoding: gzip` (see `world/vendor/README.md`; its MIT
//! licence is served with it). Nothing is fetched from another host.
//!
//! # Caching
//!
//! As for the theme (see [`super::ui`]): `Cache-Control: private, no-cache`
//! with a strong `ETag` of the stored bytes, `304 Not Modified` when the
//! browser already has them, so an upgraded daemon's new World is seen on the
//! next load.
//!
//! # Examples
//!
//! ```
//! use mentischat::dashboard::world::{asset, WORLD_ASSETS, WORLD_PATH};
//!
//! assert_eq!(WORLD_PATH, "/dashboard/assets/world/");
//! let entry = asset("world.js").expect("the entry module is embedded");
//! assert_eq!(entry.content_type, "text/javascript; charset=utf-8");
//! assert!(!entry.gzip);
//! assert!(asset("vendor/three.module.min.js").expect("three.js is embedded").gzip);
//! assert!(WORLD_ASSETS.iter().any(|a| a.path == "vendor/LICENSE"));
//! assert!(asset("../index.html").is_none());
//! ```

use axum::extract::Path;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

/// Where the World's files are served, with the trailing slash.
pub const WORLD_PATH: &str = "/dashboard/assets/world/";

/// The `Cache-Control` of every World file: keep it, but revalidate it.
pub const WORLD_CACHE_CONTROL: &str = "private, no-cache";

const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";

/// One embedded file of the World view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorldAsset {
    /// Its path under [`WORLD_PATH`], for example `scene.js`.
    pub path: &'static str,
    /// The `Content-Type` of the file once uncompressed.
    pub content_type: &'static str,
    /// Whether [`body`](Self::body) is stored, and sent, gzip-compressed
    /// (`Content-Encoding: gzip`).
    pub gzip: bool,
    /// The stored bytes.
    pub body: &'static [u8],
}

macro_rules! world_asset {
    ($path:literal, $file:literal, $content_type:expr, $gzip:literal) => {
        WorldAsset {
            path: $path,
            content_type: $content_type,
            gzip: $gzip,
            body: include_bytes!(concat!("../dashboard_static/world/", $file)),
        }
    };
}

/// Every file of the World; any other path under [`WORLD_PATH`] is `404`.
#[rustfmt::skip]
pub const WORLD_ASSETS: [WorldAsset; 41] = [
    world_asset!("world.js", "world.js", JS, false),
    world_asset!("view.js", "view.js", JS, false),
    world_asset!("scene.js", "scene.js", JS, false),
    world_asset!("shaders.js", "shaders.js", JS, false),
    world_asset!("camera.js", "camera.js", JS, false),
    world_asset!("controls.js", "controls.js", JS, false),
    world_asset!("roompanel.js", "roompanel.js", JS, false),
    world_asset!("hud.js", "hud.js", JS, false),
    world_asset!("music.js", "music.js", JS, false),
    world_asset!("footsteps.js", "footsteps.js", JS, false),
    world_asset!("layout.js", "layout.js", JS, false),
    world_asset!("stroll.js", "stroll.js", JS, false),
    world_asset!("paths.js", "paths.js", JS, false),
    world_asset!("stadium.js", "stadium.js", JS, false),
    world_asset!("mansion.js", "mansion.js", JS, false),
    world_asset!("buildings.js", "buildings.js", JS, false),
    world_asset!("robots.js", "robots.js", JS, false),
    world_asset!("operator.js", "operator.js", JS, false),
    world_asset!("leaders.js", "leaders.js", JS, false),
    world_asset!("typing.js", "typing.js", JS, false),
    world_asset!("clock.js", "clock.js", JS, false),
    world_asset!("halls.js", "halls.js", JS, false),
    world_asset!("topics.js", "topics.js", JS, false),
    world_asset!("geo.js", "geo.js", JS, false),
    world_asset!("island.js", "island.js", JS, false),
    world_asset!("looks.js", "looks.js", JS, false),
    world_asset!("state.js", "state.js", JS, false),
    world_asset!("bubbles.js", "bubbles.js", JS, false),
    world_asset!("commands.js", "commands.js", JS, false),
    world_asset!("palette.js", "palette.js", JS, false),
    world_asset!("tips.js", "tips.js", JS, false),
    world_asset!("agentmenu.js", "agentmenu.js", JS, false),
    world_asset!("roleaction.js", "roleaction.js", JS, false),
    world_asset!("feed.js", "feed.js", JS, false),
    world_asset!("replies.js", "replies.js", JS, false),
    world_asset!("avatar.js", "avatar.js", JS, false),
    world_asset!("providers.js", "providers.js", JS, false),
    world_asset!("world.css", "world.css", CSS, false),
    world_asset!("vendor/three.module.min.js", "vendor/three.module.min.js.gz", JS, true),
    world_asset!("vendor/three.core.min.js", "vendor/three.core.min.js.gz", JS, true),
    world_asset!("vendor/LICENSE", "vendor/LICENSE", TEXT, false),
];

/// The embedded file at `path` (relative to [`WORLD_PATH`], exactly as listed
/// in [`WORLD_ASSETS`]: no `..`, no leading slash), if there is one.
pub fn asset(path: &str) -> Option<&'static WorldAsset> {
    WORLD_ASSETS.iter().find(|asset| asset.path == path)
}

/// The strong `ETag` of `body`: the first 16 bytes of its SHA-256, quoted.
fn etag(body: &[u8]) -> String {
    let digest = Sha256::digest(body);
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// `GET /dashboard/assets/world/{*path}`, nested under `/dashboard` behind the
/// PIN: the file, `304` when `If-None-Match` names its tag, else `404` with no
/// body.
pub(crate) async fn serve(Path(path): Path<String>, headers: HeaderMap) -> Response {
    let Some(asset) = asset(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let tag = etag(asset.body);
    let caching = [
        (header::CACHE_CONTROL, WORLD_CACHE_CONTROL.to_string()),
        (header::ETAG, tag.clone()),
    ];
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|known| known.split(',').any(|known| known.trim() == tag));
    if unchanged {
        return (StatusCode::NOT_MODIFIED, caching).into_response();
    }
    let mut response = (
        caching,
        [(header::CONTENT_TYPE, asset.content_type)],
        asset.body,
    )
        .into_response();
    if asset.gzip {
        response
            .headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    response
}
