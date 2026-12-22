mod source;
use source::{Provider, Run};
mod composition;
mod identity;
mod progress;
mod reload;
mod sp;
mod web;
mod workspace;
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
    reload: Option<tokio::sync::watch::Receiver<reload::Health>>,
    runtime: std::sync::Arc<workspace::Runtime>,
    registry: std::sync::Arc<identity::Registry>,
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
    actions: Vec<Operation>,
    generation: String,
    provider: Provider,
    run: String,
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
    owner: Permissions,
    viewer: Permissions,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Operation {
    Progress,
    ResearchStatus,
    ResearchWindow,
    ResearchQueueStatus,
    ReadCounts,
}

#[derive(Deserialize, PartialEq)]
#[serde(untagged)]
enum Permissions {
    All(bool),
    Only(Vec<Operation>),
}

impl Permissions {
    fn permits(&self, operation: Operation, provider: Provider) -> bool {
        use Operation::*;
        match self {
            Self::All(enabled) => *enabled,
            Self::Only(list) => {
                let read = list.contains(&ReadCounts)
                    || (provider != Provider::Counts && list.contains(&ResearchStatus));
                match operation {
                    Progress => list.contains(&Progress) && read,
                    ResearchQueueStatus => {
                        list.contains(&operation) && list.contains(&ResearchStatus)
                    }
                    _ => list.contains(&operation),
                }
            }
        }
    }
}

// Omitting the pin keeps legacy configurations valid. Explicit null must fail closed.
fn explicit_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

type Grants = std::collections::HashMap<String, Grant>;

// A normal HashMap deserializer silently lets the last duplicate replace a denial.
struct UniqueGrants;

impl<'de> serde::de::Visitor<'de> for UniqueGrants {
    type Value = Grants;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("one access entry per run")
    }

    fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Grants, M::Error> {
        let mut rules = Grants::new();
        while let Some((run, grant)) = map.next_entry()? {
            if rules.insert(run, grant).is_some() {
                return Err(serde::de::Error::custom("duplicate run"));
            }
        }
        Ok(rules)
    }
}

async fn grants(server: &Server) -> Result<Option<Grants>, Error> {
    let Some(path) = &server.access else {
        return Ok(None);
    };
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "access_unavailable");
    let bytes = tokio::fs::read(path).await.map_err(|_| unavailable)?;
    let mut reader = serde_json::Deserializer::from_slice(&bytes);
    let rules =
        serde::Deserializer::deserialize_map(&mut reader, UniqueGrants).map_err(|_| unavailable)?;
    reader.end().map_err(|_| unavailable)?;
    Ok(Some(rules))
}

fn permitted(run: &Run, owner: bool, policy: Option<&Grants>) -> Vec<Operation> {
    if run.owner_only && !owner {
        return vec![];
    }
    let Some(rules) = policy else {
        return run.supported().to_vec();
    };
    let Some(rule) = rules.get(&run.id) else {
        return vec![];
    };
    let permissions = if owner { &rule.owner } else { &rule.viewer };
    run.supported()
        .iter()
        .copied()
        .filter(|op| permissions.permits(*op, run.provider))
        .collect()
}

async fn grant(
    server: &Server,
    run: &Run,
    owner: bool,
    operation: Operation,
) -> Result<(Option<Grant>, Vec<Operation>), Error> {
    let policy = grants(server).await?;
    let actions = permitted(run, owner, policy.as_ref());
    if !actions.contains(&operation) {
        return Err((StatusCode::FORBIDDEN, "denied"));
    }
    Ok((policy.and_then(|mut rules| rules.remove(&run.id)), actions))
}

fn authenticate(server: &Server, headers: &HeaderMap, uri: &Uri) -> Result<bool, Error> {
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
    Ok(token == server.owner)
}

type Reply<T> = Result<([(header::HeaderName, &'static str); 1], Json<T>), Error>;

async fn diagnostics(State(server): State<Server>, headers: HeaderMap, uri: Uri) -> Reply<Value> {
    if !authenticate(&server, &headers, &uri)? {
        return Err((StatusCode::FORBIDDEN, "denied"));
    }
    let reload = match &server.reload {
        None => reload::Health::Disabled,
        Some(rx) if rx.has_changed().is_err() => reload::Health::Stopped,
        Some(rx) => *rx.borrow(),
    };
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "services": server.runtime.diagnostics()?,
            "composition_reload": reload
        })),
    ))
}

async fn capabilities(State(server): State<Server>, headers: HeaderMap, uri: Uri) -> Reply<Value> {
    let owner = authenticate(&server, &headers, &uri)?;
    let lease = server.runtime.acquire()?;
    let workspace = lease
        .get::<workspace::Workspace>()
        .expect("registered workspace type");
    let policy = grants(&server).await?;
    let _current = server.runtime.validate(&lease)?;
    let mut by_run = std::collections::BTreeMap::new();
    let mut recipes = std::collections::BTreeMap::new();
    let mut providers = std::collections::BTreeMap::new();
    let mut steps_by_run = std::collections::BTreeMap::new();
    let mut recipes_by_run = std::collections::BTreeMap::new();
    for run in workspace.runs.iter() {
        let actions = permitted(run, owner, policy.as_ref());
        if actions.is_empty() {
            continue;
        }
        let mut names = vec![];
        for (name, recipe) in workspace.recipes.iter() {
            if recipe.allowed(&actions) {
                names.push(name);
                recipes.entry(name).or_insert_with(|| recipe.describe());
            }
        }
        steps_by_run.insert(&run.id, composition::available_steps(&actions));
        providers.insert(&run.id, run.provider);
        recipes_by_run.insert(&run.id, names);
        by_run.insert(&run.id, actions);
    }
    let runs: Vec<_> = by_run.keys().collect();
    use Operation::*;
    let actions: Vec<_> = [
        Progress,
        ResearchStatus,
        ResearchWindow,
        ResearchQueueStatus,
        ReadCounts,
    ]
    .into_iter()
    .filter(|op| by_run.values().any(|list| list.contains(op)))
    .collect();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "runs": runs, "actions": actions, "actions_by_run": by_run,
            "compositions": recipes, "providers": providers,
            "compositions_by_run": recipes_by_run, "steps_by_run": steps_by_run
        })),
    ))
}

async fn status(State(server): State<Server>, headers: HeaderMap, uri: Uri) -> Reply<Observation> {
    let owner = authenticate(&server, &headers, &uri)?;
    let lease = server.runtime.acquire()?;
    let workspace = lease
        .get::<workspace::Workspace>()
        .expect("registered workspace type");
    // Static registry. No request text is joined onto a filesystem path.
    let parts: Vec<_> = uri.path().split('/').collect();
    let unknown = (StatusCode::NOT_FOUND, "unknown_run");
    let (operation, action, reference) = match parts.as_slice() {
        ["", "compositions", _, r] => (Operation::Progress, Action::Status, *r),
        ["", "read-counts", r] => (Operation::ReadCounts, Action::Status, *r),
        ["", "progress", r] => (Operation::Progress, Action::Status, *r),
        ["", "research-status", r] => (Operation::ResearchStatus, Action::Status, *r),
        ["", "research-queue-status", r] => (Operation::ResearchQueueStatus, Action::Queue, *r),
        ["", "research-window", r, i] if i.bytes().all(|b| b.is_ascii_digit()) => (
            Operation::ResearchWindow,
            Action::Window(i.parse().map_err(|_| unknown)?),
            *r,
        ),
        _ => return Err(unknown),
    };
    let entry = workspace
        .runs
        .iter()
        .find(|r| r.id == reference)
        .ok_or(unknown)?;
    let run = entry.id.as_str();
    if !entry.supported().contains(&operation) {
        return Err(unknown);
    }
    let (initial, actions) = grant(&server, entry, owner, operation).await?;
    let recipe = match parts.as_slice() {
        ["", "compositions", name, _] => {
            let recipe = workspace
                .recipes
                .get(*name)
                .ok_or((StatusCode::NOT_FOUND, "unknown_composition"))?;
            if !recipe.allowed(&actions) {
                return Err((StatusCode::FORBIDDEN, "denied"));
            }
            Some(recipe)
        }
        _ => None,
    };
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
        None => entry.directory.clone(),
    };
    let binding =
        identity::Directory::open(dir.clone(), initial.as_ref().map_or(0, |g| g.generation))
            .await?;
    if let Some(expected) = initial.as_ref().and_then(|g| g.directory_id.as_deref()) {
        binding.check_id(expected)?;
    }
    server.registry.check(run, &binding)?;
    let binary = server.binary.as_deref();
    let result = match operation {
        Operation::Progress | Operation::ReadCounts => {
            entry.read_counts(binary, &dir).await.and_then(|reading| {
                composition::apply(recipe, reading, operation == Operation::ReadCounts)
            })
        }
        _ => entry.query(binary, &dir, action).await,
    };
    let identity_result = binding.verify().await;
    // An upstream failure must not mask a revocation during the query.
    if initial != grant(&server, entry, owner, operation).await?.0 {
        return Err((StatusCode::CONFLICT, "stale_response"));
    }
    let _current = if recipe.is_some() {
        server.runtime.validate(&lease)?
    } else {
        server.runtime.validate_runs(workspace)?
    };
    identity_result?;
    let plan = result?;
    server.registry.bind(run, binding)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Observation {
            actions,
            generation,
            run: run.to_owned(),
            status: plan,
            provider: entry.provider,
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
    let (recipes, watcher) = reload::load(
        env::var_os("NEXUS_COMPOSITIONS").map(PathBuf::from),
        env::var_os("NEXUS_RELOAD_COMPOSITIONS"),
    )?;
    let runs = source::load(
        env::var_os("NEXUS_FIXTURES")
            .map(PathBuf::from)
            .unwrap_or_else(|| "fixtures".into()),
        binary.as_deref(),
        env::var_os("NEXUS_RUNS").map(PathBuf::from),
    )?;
    let (health, receive) = tokio::sync::watch::channel(reload::Health::Healthy);
    let server = Server {
        reload: watcher.as_ref().map(|_| receive),
        runtime: workspace::Runtime::new(runs, recipes)?.into(),
        registry: Default::default(),
        binary,
        access: env::var_os("NEXUS_ACCESS").map(PathBuf::from),
        owner: session("NEXUS_OWNER"),
        viewer: session("NEXUS_VIEWER"),
    };
    assert!(server.owner != server.viewer, "sessions must differ");
    let runtime = server.runtime.clone();
    let app = Router::new()
        .route("/runtime/services", get(diagnostics))
        .route("/capabilities", get(capabilities))
        .route("/compositions/{name}/{run}", get(status))
        .route("/read-counts/{run}", get(status))
        .route("/progress/{run}", get(status))
        .route("/research-status/{run}", get(status))
        .route("/research-queue-status/{run}", get(status))
        .route("/research-window/{run}/{index}", get(status))
        .with_state(server)
        .merge(web::routes());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let task = watcher.map(|watcher| tokio::spawn(watcher.run(runtime, health)));
    println!("http://{}", listener.local_addr()?);
    let result = axum::serve(listener, app).await;
    if let Some(task) = task {
        task.abort();
    }
    result
}
