//! The HTTP gateway: MCP over HTTP for apps that cannot run a client.
//!
//! This module holds the Access token interface the gateway checks every
//! request against.

mod access;

pub use access::{Access, AccessConfig, Denied};
