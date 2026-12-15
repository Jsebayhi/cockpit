//! Embedded responsive Phone-First & Desktop UI served directly by `cockpitd`.

use axum::http::header;
use axum::response::{Html, IntoResponse};

const INDEX_HTML: &str = include_str!("../static/index.html");

const CSP_HEADER: &str = "default-src 'self' https://cdn.jsdelivr.net blob: data:; \
    script-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net blob:; \
    style-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net; \
    connect-src 'self' ws: wss: https://cdn.jsdelivr.net; \
    worker-src 'self' blob: https://cdn.jsdelivr.net; \
    object-src 'none'; \
    base-uri 'none'; \
    frame-ancestors 'none'";

const MANIFEST_JSON: &str = r##"{
  "name": "Cockpit",
  "short_name": "Cockpit",
  "start_url": "/",
  "display": "standalone",
  "background_color": "#0d1117",
  "theme_color": "#0d1117",
  "icons": [
    {
      "src": "/icon.svg",
      "sizes": "any",
      "type": "image/svg+xml",
      "purpose": "any maskable"
    }
  ]
}"##;

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 192 192">
  <rect width="192" height="192" rx="40" fill="#0d1117"/>
  <rect x="20" y="24" width="152" height="144" rx="18" fill="#161b22" stroke="#30363d" stroke-width="6"/>
  <path d="M52 72 L86 96 L52 120" fill="none" stroke="#388bfd" stroke-width="12" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="98" y1="120" x2="140" y2="120" stroke="#3fb950" stroke-width="12" stroke-linecap="round"/>
</svg>"##;

pub async fn index() -> impl IntoResponse {
    (
        [
            (header::CONTENT_SECURITY_POLICY, CSP_HEADER),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::X_FRAME_OPTIONS, "DENY"),
        ],
        Html(INDEX_HTML),
    )
}

pub async fn manifest() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "application/manifest+json"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        MANIFEST_JSON,
    )
}

pub async fn icon_svg() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        ICON_SVG,
    )
}
