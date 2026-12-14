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
