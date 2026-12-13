//! The HTTP gateway: MCP over Streamable HTTP for sessions that reach this
//! machine through a Cloudflare tunnel.
//!
//! - [`access`]: the Cloudflare Access token check every request passes.

pub mod access;
