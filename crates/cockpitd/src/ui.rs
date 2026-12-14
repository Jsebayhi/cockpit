//! Embedded responsive Phone-First & Desktop UI served directly by `cockpitd`.

use axum::response::Html;

const INDEX_HTML: &str = include_str!("../static/index.html");

pub async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}
