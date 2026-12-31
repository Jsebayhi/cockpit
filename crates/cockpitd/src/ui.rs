//! Embedded responsive Phone-First & Desktop UI served directly by `cockpitd`.

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};

use crate::state::AppState;

const MAX_EXTERNAL_STATIC_BYTES: u64 = 5 * 1024 * 1024;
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

fn load_static_text(
    static_dir: Option<&Path>,
    rel_path: &str,
    embedded: &'static str,
) -> Cow<'static, str> {
    let Some(dir) = static_dir else {
        return Cow::Borrowed(embedded);
    };
    let Ok(canonical_dir) = std::fs::canonicalize(dir) else {
        return Cow::Borrowed(embedded);
    };
    let Ok(canonical_file) = std::fs::canonicalize(canonical_dir.join(rel_path)) else {
        return Cow::Borrowed(embedded);
    };
    if !canonical_file.starts_with(&canonical_dir) {
        return Cow::Borrowed(embedded);
    }
    let Ok(file) = std::fs::File::open(&canonical_file) else {
        return Cow::Borrowed(embedded);
    };
    let Ok(meta) = file.metadata() else {
        return Cow::Borrowed(embedded);
    };
    if !meta.is_file() || meta.len() > MAX_EXTERNAL_STATIC_BYTES {
        return Cow::Borrowed(embedded);
    }
    let mut bytes = Vec::new();
    let limit = MAX_EXTERNAL_STATIC_BYTES.saturating_add(1);
    if std::io::Read::read_to_end(&mut std::io::Read::take(file, limit), &mut bytes).is_err() {
        return Cow::Borrowed(embedded);
    }
    if bytes.len() as u64 > MAX_EXTERNAL_STATIC_BYTES {
        return Cow::Borrowed(embedded);
    }
    match String::from_utf8(bytes) {
        Ok(content) => Cow::Owned(content),
        Err(_) => Cow::Borrowed(embedded),
    }
}

fn lookup_embedded_asset(rel_path: &str) -> Option<(&'static str, &'static str)> {
    let entry = match rel_path {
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
        "js/acp-keybar.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/acp-keybar.js"),
        ),
        "js/acp.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../static/js/acp.js"),
        ),
        _ => return None,
    };
    Some(entry)
}

pub async fn index(State(app): State<Arc<AppState>>) -> impl IntoResponse {
    let body = load_static_text(app.static_dir.as_deref(), "index.html", INDEX_HTML);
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
        Html(body),
    )
}

pub async fn static_asset(
    State(app): State<Arc<AppState>>,
    AxumPath(path): AxumPath<String>,
) -> Response {
    let Some((content_type, embedded)) = lookup_embedded_asset(path.as_str()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = load_static_text(app.static_dir.as_deref(), path.as_str(), embedded);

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

pub async fn manifest(State(app): State<Arc<AppState>>) -> impl IntoResponse {
    let body = load_static_text(
        app.static_dir.as_deref(),
        "manifest.webmanifest",
        MANIFEST_JSON,
    );
    (
        [
            (header::CONTENT_TYPE, "application/manifest+json"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
}

pub async fn icon_svg(State(app): State<Arc<AppState>>) -> impl IntoResponse {
    let body = load_static_text(app.static_dir.as_deref(), "icon.svg", ICON_SVG);
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
}

pub async fn service_worker(State(app): State<Arc<AppState>>) -> impl IntoResponse {
    let body = load_static_text(app.static_dir.as_deref(), "sw.js", SW_JS);
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_static_assets_on_disk_are_served_and_csp_covers_cdn_scripts(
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
                    assert!(
                        lookup_embedded_asset(&rel).is_some(),
                        "static/{rel} exists on disk but is missing from ui::lookup_embedded_asset"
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

    #[test]
    fn load_static_text_overrides_falls_back_and_rejects_escape(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("cockpit-ui-test-{}", uuid::Uuid::new_v4()));
        let static_dir = root.join("static");
        let outside_dir = root.join("outside");
        std::fs::create_dir_all(static_dir.join("js"))?;
        std::fs::create_dir_all(&outside_dir)?;

        std::fs::write(static_dir.join("index.html"), "<html>override</html>")?;
        std::fs::write(static_dir.join("js/app.js"), "console.log('override');")?;
        assert_eq!(
            load_static_text(Some(&static_dir), "index.html", INDEX_HTML),
            "<html>override</html>"
        );
        assert_eq!(
            load_static_text(Some(&static_dir), "js/app.js", "embedded"),
            "console.log('override');"
        );
        assert_eq!(
            load_static_text(Some(&static_dir), "js/missing.js", "embedded"),
            "embedded"
        );

        let secret_file = outside_dir.join("secret.js");
        std::fs::write(&secret_file, "secret")?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret_file, static_dir.join("js/escape.js"))?;
            assert_eq!(
                load_static_text(Some(&static_dir), "js/escape.js", "embedded"),
                "embedded"
            );
        }
        assert_eq!(
            load_static_text(Some(&static_dir), "../outside/secret.js", "embedded"),
            "embedded"
        );
        assert!(lookup_embedded_asset("../etc/passwd").is_none());
        assert!(lookup_embedded_asset("js/unknown.js").is_none());

        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
