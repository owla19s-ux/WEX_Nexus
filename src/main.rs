mod source;
use source::Run;
mod composition;
mod contracts;
mod identity;
mod preflight;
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
use std::{env, path::PathBuf};
use tokio::net::TcpListener;

#[derive(Clone)]
struct Server {
    plans: Option<std::sync::Arc<preflight::Plans>>,
    reload: Option<reload::Monitor>,
    primary_reload: Option<reload::Monitor>,
    provider_reload: Option<reload::Monitor>,
    runtime: std::sync::Arc<workspace::Runtime>,
    registry: std::sync::Arc<identity::Registry>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<preflight::Call>,
    #[serde(skip_serializing_if = "Option::is_none")]
    composition: Option<composition::Receipt>,
    actions: Vec<Operation>,
    generation: String,
    provider: &'static str,
    run: String,
    status: Value,
}

fn revision() -> std::io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| std::io::Error::other("cannot allocate instance revision"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

type Error = (StatusCode, &'static str);

#[derive(Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Grant {
    #[serde(default, deserialize_with = "explicit_id")]
    directory_id: Option<String>,
    generation: u64,
    #[serde(default, deserialize_with = "explicit_directory")]
    directory: Option<PathBuf>,
    owner: Permissions,
    viewer: Permissions,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
enum Operation {
    Progress,
    ResearchStatus,
    ResearchWindow,
    ResearchQueueStatus,
    ReadCounts,
}

#[derive(Clone, Deserialize, PartialEq)]
#[serde(untagged)]
enum Permissions {
    All(bool),
    Only(Vec<Operation>),
}

impl Operation {
    // Each alternative supplies the additional operation required by this action.
    fn prerequisites(self) -> &'static [Operation] {
        use Operation::*;
        match self {
            Progress => &[ReadCounts, ResearchStatus],
            ResearchQueueStatus => &[ResearchStatus],
            ResearchStatus | ReadCounts | ResearchWindow => &[],
        }
    }

    fn satisfied(self, available: impl Fn(Operation) -> bool) -> bool {
        let choices = self.prerequisites();
        available(self) && (choices.is_empty() || choices.iter().copied().any(available))
    }
}

type Rights = std::collections::BTreeSet<Operation>;

// Only include alternatives actually granted on this run. An explicit source
// step in a recipe already satisfies the summary's prerequisite.
fn permission_sets(required: &Rights, actions: &[Operation]) -> Vec<Rights> {
    if !required
        .iter()
        .all(|op| op.satisfied(|a| actions.contains(&a)))
    {
        return vec![];
    }
    let mut sets = vec![required.clone()];
    for op in required {
        let mut next = Vec::new();
        for set in sets {
            if op.satisfied(|a| set.contains(&a)) {
                next.push(set);
            } else {
                for choice in op.prerequisites().iter().filter(|a| actions.contains(a)) {
                    let mut expanded = set.clone();
                    expanded.insert(*choice);
                    next.push(expanded);
                }
            }
        }
        sets = next;
    }
    sets
}

impl Permissions {
    fn actions(&self, run: &Run) -> Vec<Operation> {
        // A grant cannot supply a prerequisite the provider does not implement.
        let available = |op| {
            run.supports(op)
                && match self {
                    Self::All(enabled) => *enabled,
                    Self::Only(list) => list.contains(&op),
                }
        };
        run.supported()
            .filter(|op| op.satisfied(available))
            .collect()
    }
}

// Omitting the pin keeps legacy configurations valid. Explicit null must fail closed.
fn explicit_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

// Only an omitted override selects the registered path. Validate syntax
// during policy loading so preflight never has to probe the filesystem.
fn explicit_directory<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<PathBuf>, D::Error> {
    let path = String::deserialize(d)?;
    if path.contains('\0') || !std::path::Path::new(&path).is_absolute() {
        return Err(serde::de::Error::custom("expected absolute directory"));
    }
    Ok(Some(PathBuf::from(path)))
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

const ACCESS_UNAVAILABLE: Error = (StatusCode::SERVICE_UNAVAILABLE, "access_unavailable");
const MAX_POLICY_BYTES: u64 = 1024 * 1024;
static POLICY_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

fn read_policy(path: &std::path::Path) -> Result<Grants, Error> {
    use std::io::Read;

    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_POLICY_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| ACCESS_UNAVAILABLE)?;
    if bytes.len() as u64 > MAX_POLICY_BYTES {
        return Err(ACCESS_UNAVAILABLE);
    }
    let mut reader = serde_json::Deserializer::from_slice(&bytes);
    let rules = serde::Deserializer::deserialize_map(&mut reader, UniqueGrants)
        .map_err(|_| ACCESS_UNAVAILABLE)?;
    reader.end().map_err(|_| ACCESS_UNAVAILABLE)?;
    Ok(rules)
}

async fn grants(server: &Server) -> Result<Option<Grants>, Error> {
    let Some(path) = server.access.clone() else {
        return Ok(None);
    };
    bounded_read(&POLICY_READS, ACCESS_UNAVAILABLE, move || {
        read_policy(&path)
    })
    .await
    .map(Some)
}

async fn before_deadline<T>(
    deadline: tokio::time::Instant,
    expired: Error,
    work: impl std::future::Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    use tokio::time::Instant;
    // Tokio polls the work before its timer and rounds timers to ticks.
    // Check the exact deadline on every wake before resuming work.
    let mut work = std::pin::pin!(work);
    let guarded = std::future::poll_fn(|cx| {
        if Instant::now() >= deadline {
            return std::task::Poll::Ready(Err(expired));
        }
        work.as_mut().poll(cx)
    });
    let result = tokio::time::timeout_at(deadline, guarded)
        .await
        .map_err(|_| expired)?;
    // A final poll may have crossed the deadline without yielding.
    if Instant::now() >= deadline {
        return Err(expired);
    }
    result
}

async fn bounded_read<T: Send + 'static>(
    slots: &'static tokio::sync::Semaphore,
    unavailable: Error,
    read: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    // A timeout cannot interrupt an OS read. Keep the permit inside the
    // blocking task, including after a caller disconnects or times out.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    let permit = slots.try_acquire().map_err(|_| unavailable)?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read()
    });
    // Dropping a JoinHandle alone detaches even jobs still in the queue.
    struct CancelQueued(tokio::task::AbortHandle);
    impl Drop for CancelQueued {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _cancel = CancelQueued(task.abort_handle());
    before_deadline(deadline, unavailable, async {
        task.await.map_err(|_| unavailable)?
    })
    .await
}

fn permitted(run: &Run, owner: bool, policy: Option<&Grants>) -> Vec<Operation> {
    if run.owner_only && !owner {
        return vec![];
    }
    let Some(rules) = policy else {
        return Permissions::All(true).actions(run);
    };
    let Some(rule) = rules.get(&run.id) else {
        return vec![];
    };
    let permissions = if owner { &rule.owner } else { &rule.viewer };
    permissions.actions(run)
}

async fn grant(
    server: &Server,
    run: &Run,
    owner: bool,
    operation: Operation,
    dispatch: Option<&preflight::Checked>,
) -> Result<(Option<Grant>, Vec<Operation>), Error> {
    let policy = grants(server).await?;
    let actions = permitted(run, owner, policy.as_ref());
    if !actions.contains(&operation) {
        return Err((StatusCode::FORBIDDEN, "denied"));
    }
    // Recheck all approved runs against this same policy snapshot. Another
    // run can be revoked after the previous whole-plan check.
    if let Some(pin) = dispatch {
        pin.validate_dependencies(server, policy.as_ref())?;
    }
    Ok((policy.and_then(|mut rules| rules.remove(&run.id)), actions))
}

fn authenticate(server: &Server, headers: &HeaderMap, uri: &Uri) -> Result<bool, Error> {
    let token = bearer(headers, uri)?;
    if token != server.owner && token != server.viewer {
        return Err((StatusCode::UNAUTHORIZED, "invalid_session"));
    }
    Ok(token == server.owner)
}

fn bearer<'a>(headers: &'a HeaderMap, uri: &Uri) -> Result<&'a str, Error> {
    let unauthorized = (StatusCode::UNAUTHORIZED, "invalid_session");
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let token = auth
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(unauthorized)?;
    if auth.next().is_some() {
        return Err(unauthorized);
    }
    if uri.query().is_some() {
        return Err((StatusCode::BAD_REQUEST, "unexpected_query"));
    }
    Ok(token)
}

type Reply<T> = Result<([(header::HeaderName, &'static str); 1], Json<T>), Error>;

async fn diagnostics(State(server): State<Server>, headers: HeaderMap, uri: Uri) -> Reply<Value> {
    if !authenticate(&server, &headers, &uri)? {
        return Err((StatusCode::FORBIDDEN, "denied"));
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "services": server.runtime.diagnostics()?,
            "composition_reload": reload::status(&server.reload),
            "provider_reload": reload::status(&server.provider_reload),
            "primary_reload":reload::status(&server.primary_reload),
            "primary_enabled":server.runtime.contracts()?.primary
        })),
    ))
}

// Keep u64 generations opaque to clients with floating-point JSON numbers.
fn generation_token(grant: Option<&Grant>) -> String {
    grant.map_or_else(|| "static".to_owned(), |g| g.generation.to_string())
}

async fn capabilities(State(server): State<Server>, headers: HeaderMap, uri: Uri) -> Reply<Value> {
    let caller = preflight::caller(&server, &headers, &uri)?;
    let owner = caller.owner();
    let policy = grants(&server).await?;
    let (workspace, current) = server.runtime.discovery()?;
    let contracts = server.runtime.contracts()?;
    let mut contracts_by_run = std::collections::BTreeMap::new();
    let mut generations = std::collections::BTreeMap::new();
    let mut by_run = std::collections::BTreeMap::new();
    let mut recipes = std::collections::BTreeMap::new();
    let mut providers = std::collections::BTreeMap::new();
    let mut steps_by_run = std::collections::BTreeMap::new();
    let mut recipes_by_run = std::collections::BTreeMap::new();
    for run in workspace.runs.iter() {
        let Some(bound) = workspace::BoundRun::acquire(&current, run) else {
            continue;
        };
        let actions = permitted(&bound.run, owner, policy.as_ref());
        if actions.is_empty() {
            continue;
        }
        let rule = policy.as_ref().and_then(|rules| rules.get(&run.id));
        if !server.registry.accepts_binding(run, rule)? {
            continue;
        }
        let generation = generation_token(rule);
        let advanced = uri.path() != "/capabilities";
        let planner = caller == preflight::Caller::Planner;
        let mut published = contracts.discover(&bound, &generation, &actions, advanced);
        let mut names = vec![];
        for (name, recipe) in workspace.recipes.as_deref().into_iter().flatten() {
            if recipe.allowed(&actions) {
                if uri.path() == "/capabilities/all" {
                    published.push(recipe.contract(&bound, &contracts, &generation));
                }
                names.push(name);
                recipes.entry(name).or_insert_with(|| recipe.describe());
            }
        }
        // A legacy provider action alone cannot be proposed. Keep runs with
        // advanced contracts discoverable even in the standard view.
        if planner
            && names.is_empty()
            && published.is_empty()
            && (advanced
                || contracts
                    .discover(&bound, &generation, &actions, true)
                    .is_empty())
        {
            continue;
        }
        if !published.is_empty() {
            contracts_by_run.insert(&run.id, published);
        }
        generations.insert(&run.id, generation);
        steps_by_run.insert(&run.id, composition::available_steps(&actions));
        providers.insert(&run.id, run.provider.name);
        recipes_by_run.insert(&run.id, names);
        by_run.insert(&run.id, actions);
    }
    let runs: Vec<_> = by_run.keys().collect();
    // Enum order preserves the existing wire order across mixed providers.
    let actions: std::collections::BTreeSet<_> = by_run.values().flatten().copied().collect();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "invocation":caller.invocation(&server),
            "contracts_by_run": contracts_by_run,
            "generation_by_run": generations,
            "runs": runs, "actions": actions, "actions_by_run": by_run,
            "compositions": recipes, "providers": providers,
            "compositions_by_run": recipes_by_run, "steps_by_run": steps_by_run
        })),
    ))
}

fn check_version(
    headers: &HeaderMap,
    key: &'static str,
    current: Option<&str>,
) -> Result<(), Error> {
    let mut expected = headers.get_all(key).iter();
    if let Some(value) = expected.next() {
        if expected.next().is_some() || Some(value.as_bytes()) != current.map(str::as_bytes) {
            return Err((StatusCode::CONFLICT, "stale_response"));
        }
    }
    Ok(())
}

async fn status(State(server): State<Server>, headers: HeaderMap, uri: Uri) -> Reply<Observation> {
    let owner = authenticate(&server, &headers, &uri)?;
    invoke(server, owner, headers, uri, None).await
}

async fn invoke(
    server: Server,
    owner: bool,
    headers: HeaderMap,
    uri: Uri,
    approved: Option<&preflight::Checked>,
) -> Reply<Observation> {
    // Static registry. No request text is joined onto a filesystem path.
    let parts: Vec<_> = uri.path().split('/').collect();
    let unknown = (StatusCode::NOT_FOUND, "unknown_run");
    let (operation, index, reference) = match parts.as_slice() {
        ["", "invoke", name, "1", r] if name.starts_with("composition.") => {
            (Operation::Progress, None, *r)
        }
        ["", "invoke", name, version, r] => (
            contracts::operation(name, version).ok_or(unknown)?,
            None,
            *r,
        ),
        ["", "compositions", _, r] => (Operation::Progress, None, *r),
        ["", "read-counts", r] => (Operation::ReadCounts, None, *r),
        ["", "progress", r] => (Operation::Progress, None, *r),
        ["", "research-status", r] => (Operation::ResearchStatus, None, *r),
        ["", "research-queue-status", r] => (Operation::ResearchQueueStatus, None, *r),
        ["", "research-window", r, i] if i.bytes().all(|b| b.is_ascii_digit()) => (
            Operation::ResearchWindow,
            Some(i.parse().map_err(|_| unknown)?),
            *r,
        ),
        _ => return Err(unknown),
    };
    let name = match parts.as_slice() {
        ["", "compositions", name, _] => Some(*name),
        ["", "invoke", name, "1", _] => name.strip_prefix("composition."),
        _ => None,
    };
    let contracts = server.runtime.contracts()?;
    let check_compute = || {
        if matches!(operation, Operation::Progress | Operation::ReadCounts) {
            server.runtime.validate_contracts(&contracts)
        } else {
            Ok(())
        }
    };
    let query = server.runtime.query(name)?;
    let entry = query
        .runs()
        .iter()
        .find(|r| r.id == reference)
        .ok_or(unknown)?;
    // Use the registered definition for authorization if its service is offline.
    let bound = server.runtime.bind(entry);
    let entry = bound.as_ref().map_or(entry, |active| &active.run);
    let run = entry.id.as_str();
    if !entry.supports(operation) {
        return Err(unknown);
    }
    let (initial, actions) = grant(&server, entry, owner, operation, approved).await?;
    let recipe = query.recipe()?;
    if let Some(definition) = recipe {
        if !definition.allowed(&actions) {
            return Err((StatusCode::FORBIDDEN, "denied"));
        }
    }
    let active = bound.as_ref().map_err(|e| *e)?;
    let generation = generation_token(initial.as_ref());
    check_version(&headers, "x-nexus-generation", Some(&generation))?;
    check_version(
        &headers,
        "x-nexus-binding",
        Some(&active.binding(&contracts)),
    )?;
    check_version(
        &headers,
        "x-nexus-composition-revision",
        recipe.map(|r| r.revision.as_str()),
    )?;
    if let Some(pin) = approved {
        let current = server.runtime.validate_query(&query)?;
        pin.validate_dispatch(&current, &contracts, run, &initial)?;
    }
    let dir = initial
        .as_ref()
        .and_then(|g| g.directory.as_ref())
        .unwrap_or(&entry.directory);
    let binding =
        identity::Directory::open(dir.clone(), initial.as_ref().map_or(0, |g| g.generation))
            .await?;
    if let Some(expected) = initial.as_ref().and_then(|g| g.directory_id.as_deref()) {
        binding.check_id(expected)?;
    }
    server.registry.check(run, &binding)?;
    // Directory selection and source marker checks can yield. Re-read
    // policy after them and validate leases immediately before dispatch.
    let before_read = async {
        if initial != grant(&server, entry, owner, operation, approved).await?.0 {
            return Err((StatusCode::CONFLICT, "stale_response"));
        }
        server.registry.check(run, &binding)?;
        let current = server.runtime.validate_query(&query)?;
        active.validate(&current)?;
        check_compute()
    };
    let result = entry
        .execute(dir, operation, index, before_read, |reading| {
            contracts.invoke(operation, &actions, reading, recipe)
        })
        .await;
    let identity_result = binding.verify().await;
    // An upstream failure must not mask a revocation during the query.
    if initial != grant(&server, entry, owner, operation, None).await?.0 {
        return Err((StatusCode::CONFLICT, "stale_response"));
    }
    let current = server.runtime.validate_query(&query)?;
    active.validate(&current)?;
    check_compute()?;
    identity_result?;
    let plan = result?;
    server.registry.bind(run, binding)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Observation {
            request: preflight::Call::resolved(active, &contracts, &generation, operation, recipe),
            composition: recipe.map(composition::Recipe::receipt),
            actions,
            generation,
            run: run.to_owned(),
            status: plan,
            provider: entry.provider.name,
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
        println!("{}", dir.local_id);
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
    let runtime = std::sync::Arc::new(workspace::Runtime::new(runs, recipes)?);
    let (provider_reload, provider_task) = env::var_os("NEXUS_ENABLED_PROVIDERS")
        .map(|path| {
            reload::watch_config(
                "provider",
                workspace::Runtime::configure_providers,
                path.into(),
                runtime.clone(),
            )
        })
        .transpose()?
        .unzip();
    let (primary_reload, primary_task) = env::var_os("NEXUS_PRIMARY_ENABLED")
        .map(|path| {
            reload::watch_config(
                "primary",
                workspace::Runtime::configure_primary,
                path.into(),
                runtime.clone(),
            )
        })
        .transpose()?
        .unzip();
    let planner = env::var_os("NEXUS_PLANNER").map(|_| session("NEXUS_PLANNER"));
    assert!(
        planner.is_none() || env::var_os("NEXUS_APPROVER").is_some(),
        "planner requires approver"
    );
    let server = Server {
        plans: env::var_os("NEXUS_APPROVER").map(|_| {
            std::sync::Arc::new(preflight::Plans::new(session("NEXUS_APPROVER"), planner))
        }),
        primary_reload,
        provider_reload,
        reload: watcher.as_ref().map(|_| receive),
        runtime: runtime.clone(),
        registry: Default::default(),
        access: env::var_os("NEXUS_ACCESS").map(PathBuf::from),
        owner: session("NEXUS_OWNER"),
        viewer: session("NEXUS_VIEWER"),
    };
    assert!(server.owner != server.viewer, "sessions must differ");
    if let Some(plans) = &server.plans {
        if let Some(token) = &plans.planner {
            assert!(
                token != &server.owner && token != &server.viewer && token != &plans.token,
                "sessions must differ"
            );
        }
        assert!(
            plans.token != server.owner && plans.token != server.viewer,
            "sessions must differ"
        );
    }
    let expiry = server
        .plans
        .clone()
        .map(|plans| tokio::spawn(plans.expire()));
    let app = Router::new()
        .merge(preflight::routes())
        .route("/runtime/services", get(diagnostics))
        .route("/capabilities", get(capabilities))
        .route("/capabilities/advanced", get(capabilities))
        .route("/capabilities/all", get(capabilities))
        .route("/invoke/{contract}/{version}/{run}", get(status))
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
    for task in task
        .into_iter()
        .chain(provider_task)
        .chain(primary_task)
        .chain(expiry)
    {
        task.abort();
    }
    result
}

#[test]
fn abandoned_reads_do_not_start_when_workers_free_up() {
    use std::time::Duration;
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let (release, blocked) = std::sync::mpsc::channel();
        let (ready, started) = tokio::sync::oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            ready.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(5));
        });
        started.await.unwrap();
        let (seen, reads) = std::sync::mpsc::channel();
        let queue = |name| {
            let seen = seen.clone();
            bounded_read(&SLOTS, ACCESS_UNAVAILABLE, move || {
                seen.send(name).unwrap();
                Ok(())
            })
        };
        let disconnected = tokio::spawn(queue("disconnected"));
        tokio::task::yield_now().await;
        assert_eq!(SLOTS.available_permits(), 1);
        disconnected.abort();
        assert!(disconnected.await.unwrap_err().is_cancelled());
        assert_eq!(queue("expired").await, Err(ACCESS_UNAVAILABLE));
        release.send(()).unwrap();
        worker.await.unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        assert_eq!(reads.try_iter().collect::<Vec<_>>(), Vec::<&str>::new());
        assert_eq!(SLOTS.available_permits(), 2);
    });
}

#[test]
fn completed_read_cannot_authorize_after_deadline() {
    use std::{future::Future, task::Poll, time::Duration};
    static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let (release, blocked) = std::sync::mpsc::channel();
        let mut read = std::pin::pin!(bounded_read(&SLOT, ACCESS_UNAVAILABLE, move || {
            blocked.recv_timeout(Duration::from_secs(3)).unwrap();
            Ok("old grant")
        }));
        std::future::poll_fn(|cx| {
            assert!(read.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        // Finish the worker, but delay polling its result until the deadline.
        release.send(()).unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(read.await, Err(ACCESS_UNAVAILABLE));
        assert_eq!(
            bounded_read(&SLOT, ACCESS_UNAVAILABLE, || Ok("fresh grant")).await,
            Ok("fresh grant")
        );
    });
}
