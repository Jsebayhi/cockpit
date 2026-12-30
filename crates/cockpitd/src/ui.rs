//! Embedded responsive Phone-First & Desktop UI served directly by `cockpitd`.

use axum::extract::Path as AxumPath;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};

const INDEX_HTML: &str = include_str!("../static/index.html");
const SW_JS: &str = include_str!("../static/sw.js");

const CSP_HEADER: &str = "default-src 'self' https://cdn.jsdelivr.net blob: data:; \
    script-src 'self' https://cdn.jsdelivr.net/npm/@xterm/xterm@5.5.0/lib/xterm.min.js https://cdn.jsdelivr.net/npm/@xterm/addon-fit@0.10.0/lib/addon-fit.min.js https://cdn.jsdelivr.net/npm/@xterm/addon-webgl@0.18.0/lib/addon-webgl.min.js https://cdn.jsdelivr.net/npm/@xterm/addon-web-links@0.11.0/lib/addon-web-links.min.js https://cdn.jsdelivr.net/npm/marked@12.0.2/marked.min.js https://cdn.jsdelivr.net/npm/monaco-editor@0.45.0/min/vs/; \
    style-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net; \
    connect-src 'self' https://cdn.jsdelivr.net; \
    worker-src 'self' blob: https://cdn.jsdelivr.net; \
    form-action 'none'; \
    frame-src 'self'; \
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
            (header::CACHE_CONTROL, "no-cache"),
            (
                header::HeaderName::from_static("cross-origin-opener-policy"),
                "same-origin",
            ),
        ],
        Html(INDEX_HTML),
    )
}

pub async fn static_asset(AxumPath(path): AxumPath<String>) -> Response {
    let (content_type, body): (&'static str, &'static str) = match path.as_str() {
        "css/tokens.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/tokens.css"),
        ),
        "css/layout.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/layout.css"),
        ),
        "css/editor.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/editor.css"),
        ),
        "css/sketchpad.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/sketchpad.css"),
        ),
        "css/whiteboard.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/whiteboard.css"),
        ),
        "css/terminal.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/terminal.css"),
        ),
        "css/modals.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/modals.css"),
        ),
        "css/mobile.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/mobile.css"),
        ),
        "css/acp.css" => (
            "text/css; charset=utf-8",
            include_str!("../static/css/acp.css"),
        ),
        "js/state.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/state.js"),
        ),
        "js/api.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/api.js"),
        ),
        "js/menus.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/menus.js"),
        ),
        "js/terminal.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/terminal.js"),
        ),
        "js/files.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/files.js"),
        ),
        "js/editor.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/editor.js"),
        ),
        "js/split-markdown.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/split-markdown.js"),
        ),
        "js/media-viewer.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/media-viewer.js"),
        ),
        "js/sketchpad.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/sketchpad.js"),
        ),
        "js/whiteboard.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/whiteboard.js"),
        ),
        "js/web-tabs.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/web-tabs.js"),
        ),
        "js/shortcuts.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/shortcuts.js"),
        ),
        "js/mobile.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/mobile.js"),
        ),
        "js/modals.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/modals.js"),
        ),
        "js/utils.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/utils.js"),
        ),
        "js/app.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/app.js"),
        ),
        "js/acp-render.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/acp-render.js"),
        ),
        "js/acp-queue.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/acp-queue.js"),
        ),
        "js/acp-commands.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/acp-commands.js"),
        ),
        "js/acp.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/acp.js"),
        ),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };

    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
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

pub async fn service_worker() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        SW_JS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn all_static_assets_on_disk_are_served_and_csp_covers_cdn_scripts(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let static_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("static");
        for sub in ["css", "js"] {
            let dir = static_dir.join(sub);
            for entry in std::fs::read_dir(&dir)? {
                let path = entry?.path();
                if path.is_file() {
                    let fname = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or("non-utf8 static filename")?;
                    let rel = format!("{sub}/{fname}");
                    let resp = static_asset(AxumPath(rel.clone())).await;
                    assert_eq!(
                        resp.status(),
                        StatusCode::OK,
                        "static/{rel} exists on disk but is missing from ui::static_asset"
                    );
                }
            }
        }

        for line in INDEX_HTML.lines() {
            if let Some(after_src) = line.split("<script src=\"https://").nth(1) {
                if let Some(url_tail) = after_src.split('"').next() {
                    let full_url = format!("https://{url_tail}");
                    let covered = CSP_HEADER.split([' ', ';']).any(|tok| {
                        tok.starts_with("https://")
                            && (full_url == tok
                                || (tok.ends_with('/') && full_url.starts_with(tok)))
                    });
                    assert!(
                        covered,
                        "CDN script URL {full_url} in index.html is not allowlisted in CSP_HEADER"
                    );
                }
            }
        }
        Ok(())
    }
}
