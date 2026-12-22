use axum::{http::header, response::IntoResponse, routing::get, Router};

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    ([
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
    ], body)
}

pub fn routes() -> Router {
    Router::new()
        .route(
            "/",
            get(async || {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("../web/index.html"),
                )
            }),
        )
        .route(
            "/workspace.js",
            get(async || {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/workspace.js"),
                )
            }),
        )
        .route(
            "/workspace.css",
            get(async || {
                asset(
                    "text/css; charset=utf-8",
                    include_str!("../web/workspace.css"),
                )
            }),
        )
}
