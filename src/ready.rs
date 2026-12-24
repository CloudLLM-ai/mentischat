//! Serving that waits for readiness.
//!
//! The daemon binds its listeners first (so a port that cannot be had refuses
//! the start while nothing has changed) and serves only after the start's
//! transaction has committed. This is the piece that does the waiting, kept
//! in the library so a test drives the very code the daemon runs, with no
//! switch in the shipped binary.

use std::net::SocketAddr;

/// Accept connections on `listener` and serve `app` on them, but only once
/// `ready` becomes `true`. Until then connections wait in the kernel's accept
/// queue and nothing reads them. Returns when `ready`'s sender is dropped
/// before it ever signals, or when the server stops.
///
/// # Errors
///
/// The error that stops the server.
///
/// # Examples
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
/// let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
/// let (go, ready) = tokio::sync::watch::channel(false);
/// let server = tokio::spawn(mentischat::ready::serve_tcp_when_ready(
///     listener,
///     axum::Router::new(),
///     ready,
/// ));
/// drop(go); // never ready: the server returns without serving
/// assert!(server.await.unwrap().is_ok());
/// # });
/// ```
pub async fn serve_tcp_when_ready(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    mut ready: tokio::sync::watch::Receiver<bool>,
) -> std::io::Result<()> {
    if ready.wait_for(|r| *r).await.is_err() {
        return Ok(());
    }
    axum::serve(
        crate::low_latency_listener(listener),
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
}
