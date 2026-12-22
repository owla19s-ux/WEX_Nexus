mod identity;
mod progress;
mod sp;
mod web;
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode, Uri},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sp::Action;
use std::{env, path::PathBuf};
use tokio::net::TcpListener;

#[derive(Clone)]
struct Server {
    registry: std::sync::Arc<identity::Registry>,
    root: PathBuf,
    binary: Option<PathBuf>,
    access: Option<PathBuf>,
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
    generation: String,
    provider: &'static str,
    run: &'static str,
    status: Value,
}

type Error = (StatusCode, &'static str);

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Grant {
    #[serde(default, deserialize_with = "explicit_id")]
    directory_id: Option<String>,
    generation: u64,
    directory: Option<PathBuf>,
    owner: bool,
    viewer: bool,
}

// Omitting the pin keeps legacy configurations valid. Explicit null must fail closed.
fn explicit_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

async fn grant(server: &Server, run: &str, owner: bool) -> Result<Option<Grant>, Error> {
    let Some(path) = &server.access else {
        return Ok(None);
    };
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "access_unavailable");
    let bytes = tokio::fs::read(path).await.map_err(|_| unavailable)?;
    let mut grants: std::collections::HashMap<String, Grant> =
        serde_json::from_slice(&bytes).map_err(|_| unavailable)?;
    let allowed = grants
        .remove(run)
        .filter(|g| if owner { g.owner } else { g.viewer })
        .ok_or((StatusCode::FORBIDDEN, "denied"))?;
    Ok(Some(allowed))
}

async fn read_fixture(dir: &std::path::Path, source: &str) -> Result<Value, Error> {
    let bytes = tokio::fs::read(dir.join("layout.json"))
        .await
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "source_unavailable"))?;
    let invalid = (StatusCode::BAD_GATEWAY, "invalid_status");
    let p: Plan = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    p.validate(source)?;
    serde_json::to_value(p).map_err(|_| invalid)
}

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
    let parts: Vec<_> = uri.path().split('/').collect();
    let unknown = (StatusCode::NOT_FOUND, "unknown_run");
    let (action, reference) = match parts.as_slice() {
        ["", "progress", r] => (Action::Status, *r),
        ["", "research-status", r] => (Action::Status, *r),
        ["", "research-queue-status", r] => (Action::Queue, *r),
        ["", "research-window", r, i] if i.bytes().all(|b| b.is_ascii_digit()) => {
            (Action::Window(i.parse().map_err(|_| unknown)?), *r)
        }
        _ => return Err(unknown),
    };
    let (run, directory, source) = match reference {
        "run-01" => ("run-01", "a", "alpha"),
        "run-02" if token == server.owner => ("run-02", "b", "beta"),
        "run-02" => return Err((StatusCode::FORBIDDEN, "denied")),
        _ => return Err(unknown),
    };
    let owner = token == server.owner;
    let initial = grant(&server, run, owner).await?;
    // Keep u64 generations opaque to clients with floating-point JSON numbers.
    let generation = initial
        .as_ref()
        .map_or_else(|| "static".to_owned(), |g| g.generation.to_string());
    let mut expected = headers.get_all("x-nexus-generation").iter();
    if let Some(value) = expected.next() {
        if expected.next().is_some() || value.as_bytes() != generation.as_bytes() {
            return Err((StatusCode::CONFLICT, "stale_response"));
        }
    }
    let dir = match initial.as_ref().and_then(|g| g.directory.as_ref()) {
        Some(path) if path.is_absolute() => path.clone(),
        Some(_) => return Err((StatusCode::SERVICE_UNAVAILABLE, "access_unavailable")),
        None => server.root.join(directory),
    };
    let binding =
        identity::Directory::open(dir.clone(), initial.as_ref().map_or(0, |g| g.generation))
            .await?;
    if let Some(expected) = initial.as_ref().and_then(|g| g.directory_id.as_deref()) {
        binding.check_id(expected)?;
    }
    server.registry.check(run, &binding)?;
    let result = if let Some(binary) = &server.binary {
        sp::query(binary, &dir, source, action).await
    } else {
        if !matches!(action, Action::Status) {
            return Err(unknown);
        }
        read_fixture(&dir, source).await
    };
    let identity_result = binding.verify().await;
    // An upstream failure must not mask a revocation during the query.
    if initial != grant(&server, run, owner).await? {
        return Err((StatusCode::CONFLICT, "stale_response"));
    }
    identity_result?;
    let mut plan = result?;
    server.registry.bind(run, binding)?;
    if parts[1] == "progress" {
        let p: Plan = serde_json::from_value(plan)
            .map_err(|_| (StatusCode::BAD_GATEWAY, "invalid_status"))?;
        let counts = progress::Counts {
            total: p.total,
            completed: p.completed,
            failed: p.failed,
            interrupted: p.interrupted,
        };
        let summary = counts
            .summarize()
            .ok_or((StatusCode::BAD_GATEWAY, "invalid_counts"))?;
        let read_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "clock_error"))?
            .as_millis();
        plan = serde_json::json!({"source":p.source,"read_at_ms":read_at,"finished":p.finished,"summary":summary});
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Observation {
            generation,
            run,
            status: plan,
            provider: if server.binary.is_some() {
                "wex-sp"
            } else {
                "fixture"
            },
        }),
    ))
}

impl Plan {
    fn validate(&self, source: &str) -> Result<(), Error> {
        if self.source != source || self.id != "layout" {
            return Err((StatusCode::CONFLICT, "verify_identity"));
        }
        let terminal =
            u128::from(self.completed) + u128::from(self.failed) + u128::from(self.interrupted);
        if terminal > u128::from(self.submitted) || self.submitted > self.total {
            return Err((StatusCode::BAD_GATEWAY, "invalid_status"));
        }
        Ok(())
    }
}

fn session(name: &str) -> String {
    env::var(name)
        .ok()
        .filter(|s| s.len() >= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or_else(|| panic!("set {name} to a random alphanumeric token (32+ characters)"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let mut args = env::args_os().skip(1);
    if let Some(option) = args.next() {
        let usage = || std::io::Error::other("usage: wex-nexus [--directory-id DIRECTORY]");
        let path = args.next().ok_or_else(usage)?;
        if option != "--directory-id" || args.next().is_some() {
            return Err(usage());
        }
        let dir = identity::Directory::open(path.into(), 0)
            .await
            .map_err(|_| std::io::Error::other("cannot open directory"))?;
        println!(
            "{}",
            dir.local_id()
                .map_err(|_| std::io::Error::other("directory identity unavailable"))?
        );
        return Ok(());
    }
    let binary = env::var_os("NEXUS_SP_BIN").map(PathBuf::from);
    if let Some(path) = &binary {
        assert!(
            path.is_absolute() && env::var_os("NEXUS_FIXTURES").is_some(),
            "set absolute runtime and explicit data root"
        );
    }
    let server = Server {
        registry: Default::default(),
        binary,
        access: env::var_os("NEXUS_ACCESS").map(PathBuf::from),
        root: env::var_os("NEXUS_FIXTURES")
            .map(PathBuf::from)
            .unwrap_or_else(|| "fixtures".into()),
        owner: session("NEXUS_OWNER"),
        viewer: session("NEXUS_VIEWER"),
    };
    assert!(server.owner != server.viewer, "sessions must differ");
    let app = Router::new()
        .route("/progress/{run}", get(status))
        .route("/research-status/{run}", get(status))
        .route("/research-queue-status/{run}", get(status))
        .route("/research-window/{run}/{index}", get(status))
        .with_state(server)
        .merge(web::routes());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    println!("http://{}", listener.local_addr()?);
    axum::serve(listener, app).await
}
