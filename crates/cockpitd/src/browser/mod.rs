//! Host-side Chrome/Chromium CDP manager for `BrowsingContext` Web Tabs.
//!
//! Launches one lazy-spawned `--headless=new` Chrome process per active `BrowsingContextId`
//! with an isolated `0700` `--user-data-dir`, enforces loopback SSRF protection both in Rust
//! and inside Chrome via CDP `Fetch.enable`, and bridges `Page.startScreencast` +
//! `Input.dispatch*` over WebSocket.

mod cdp_http;
mod manager;
mod protocol;
mod ssrf;
mod ws_bridge;

/// Maximum viewport dimension accepted from clients (prevents OOM screencast abuse).
pub const MAX_VIEWPORT_DIM: u32 = 2560;
pub const MIN_VIEWPORT_DIM: u32 = 240;

pub use manager::{ensure_profile_dir, find_host_chromium_binary, BrowserManager};
pub use protocol::WebTabClientMsg;
pub use ssrf::validate_web_tab_target_url;
pub use ws_bridge::handle_web_tab_ws;

#[cfg(test)]
mod tests;
