use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode, Uri},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{env, path::PathBuf};
use tokio::net::TcpListener;

#[derive(Clone)]
struct Server {
    root: PathBuf,
    owner: String,
    viewer: String,
}

#[derive(Serialize, Deserialize)]
struct Plan {
    source: String,
    id: String,
    total: u64,
    submitted: u64,
    completed: u64,
    failed: u64,
    interrupted: u64,
    finished: bool,
}

#[derive(Serialize)]
struct Observation {
    run: &'static str,
    status: Plan,
}

type Error = (StatusCode, &'static str);

async fn status(
    State(server): State<Server>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<([(header::HeaderName, &'static str); 1], Json<Observation>), Error> {
    let unauthorized = (StatusCode::UNAUTHORIZED, "invalid_session");
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let token = auth
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(unauthorized)?;
    if auth.next().is_some() || (token != server.owner && token != server.viewer) {
        return Err(unauthorized);
    }
    if uri.query().is_some() {
        return Err((StatusCode::BAD_REQUEST, "unexpected_query"));
    }
    // Static registry. No request text is joined onto a filesystem path.
    let (run, directory, source) = match uri.path() {
        "/research-status/run-01" => ("run-01", "a", "alpha"),
        "/research-status/run-02" if token == server.owner => ("run-02", "b", "beta"),
        "/research-status/run-02" => return Err((StatusCode::FORBIDDEN, "denied")),
        _ => return Err((StatusCode::NOT_FOUND, "unknown_run")),
    };
    let path = server.root.join(directory).join("layout.json");
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "source_unavailable"))?;
    let plan: Plan =
        serde_json::from_slice(&bytes).map_err(|_| (StatusCode::BAD_GATEWAY, "invalid_status"))?;
    if plan.source != source || plan.id != "layout" {
        return Err((StatusCode::CONFLICT, "verify_identity"));
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Observation { run, status: plan }),
    ))
}

fn session(name: &str) -> String {
    env::var(name)
        .ok()
        .filter(|s| s.len() >= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or_else(|| panic!("set {name} to a random alphanumeric token (32+ characters)"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let server = Server {
        root: env::var_os("NEXUS_FIXTURES")
            .map(PathBuf::from)
            .unwrap_or_else(|| "fixtures".into()),
        owner: session("NEXUS_OWNER"),
        viewer: session("NEXUS_VIEWER"),
    };
    assert!(server.owner != server.viewer, "sessions must differ");
    let app = Router::new()
        .route("/research-status/{run}", get(status))
        .with_state(server);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    println!("http://{}", listener.local_addr()?);
    axum::serve(listener, app).await
}
