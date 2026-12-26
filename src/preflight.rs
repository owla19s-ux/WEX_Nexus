//! Catalog validation and optional one-shot approval for read-only plans.
use crate::{authenticate, generation_token, grants, permitted, workspace, Error, Reply, Server};
use axum::{
    body::to_bytes,
    extract::{Path, Request, State},
    http::{header, HeaderMap, StatusCode, Uri},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    sync::{Notify, Semaphore},
    time::Instant,
};

const MAX_CALLS: usize = 32;
const MAX_BYTES: usize = 32768;
const BODY_TIMEOUT: Duration = Duration::from_secs(2);
const TTL: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PENDING: usize = 16;

#[derive(Clone, Copy, Serialize)]
enum Method {
    #[serde(rename = "GET")]
    Get,
    #[serde(rename = "POST")]
    Post,
}

#[derive(Clone, Copy, Serialize)]
struct Endpoint {
    method: Method,
    path: &'static str,
}

impl Endpoint {
    const fn post(path: &'static str) -> Self {
        Self {
            method: Method::Post,
            path,
        }
    }
    fn mount<T: 'static>(
        self,
        router: axum::Router<Server>,
        handler: impl axum::handler::Handler<T, Server>,
    ) -> axum::Router<Server> {
        let route = match self.method {
            Method::Get => axum::routing::get(handler),
            Method::Post => axum::routing::post(handler),
        };
        router.route(self.path, route)
    }
}

const VALIDATE: Endpoint = Endpoint::post("/plans/validate");
const PREPARE: Endpoint = Endpoint::post("/plans/prepare");
const STATUS: Endpoint = Endpoint {
    method: Method::Get,
    path: "/plans/{id}/status",
};
const CANCEL: Endpoint = Endpoint::post("/plans/{id}/cancel");
const EXECUTE: Endpoint = Endpoint::post("/plans/{id}/execute");

pub fn routes() -> axum::Router<Server> {
    let router = VALIDATE.mount(axum::Router::new(), validate);
    let router = PREPARE.mount(router, prepare);
    let router = STATUS.mount(router, status);
    let router = CANCEL.mount(router, cancel);
    EXECUTE
        .mount(router, execute)
        .route("/plans/pending", axum::routing::get(inbox))
        .route("/plans/{id}/review", axum::routing::get(inspect))
        .route("/plans/{id}/approve", axum::routing::post(approve))
        .route("/plans/{id}/reject", axum::routing::post(reject))
        .layer(axum::middleware::from_fn(close_rejected_upload))
}

// Authentication and header checks can reject a request before its body
// arrives. Hyper may then drop the socket after writing the response. Do
// not advertise reuse or drain an untrusted upload just to keep it alive.
async fn close_rejected_upload(
    req: Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::body::HttpBody;
    let upload = req.version() == axum::http::Version::HTTP_11 && !req.body().is_end_stream();
    let mut response = next.run(req).await;
    if upload && response.status().is_client_error() {
        response.headers_mut().insert(
            header::CONNECTION,
            header::HeaderValue::from_static("close"),
        );
    }
    response
}

impl Caller {
    pub fn invocation(self, server: &Server) -> Value {
        let batch = server.plans.as_ref().map(|_| {
            json!({
                "approval_required":true,"prepare":PREPARE,"status":STATUS,
                "execute":EXECUTE,"cancel":CANCEL,"ttl_seconds":TTL.as_secs(),
                "timeout_seconds":TIMEOUT.as_secs(),"max_pending":MAX_PENDING
            })
        });
        json!({"direct":self!=Self::Planner,"validate":VALIDATE,
               "max_calls":MAX_CALLS,"max_bytes":MAX_BYTES,"batch":batch})
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    calls: Vec<Call>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Call {
    method: String,
    path: String,
    headers: Pins,
}

impl Call {
    // Reconstruct from the resolved contract, never copy caller-supplied headers.
    pub fn resolved(
        bound: &workspace::BoundRun,
        api: &crate::contracts::Api,
        generation: &str,
        op: crate::Operation,
        recipe: Option<&crate::composition::Recipe>,
    ) -> Option<Self> {
        let run = &bound.run.id;
        let path = if let Some(r) = recipe {
            format!("/invoke/composition.{}/1/{run}", r.id)
        } else {
            let contract = crate::contracts::contract(op)?;
            format!("/invoke/{}/{}/{run}", contract.name, contract.version)
        };
        Some(Self {
            method: "GET".into(),
            path,
            headers: Pins {
                binding: bound.binding(api),
                generation: generation.into(),
                revision: recipe.map(|r| r.revision.clone()),
            },
        })
    }
}

#[derive(Serialize)]
struct BatchResult {
    index: usize,
    #[serde(flatten)]
    observation: crate::Observation,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Pins {
    #[serde(rename = "X-Nexus-Binding")]
    binding: String,
    #[serde(rename = "X-Nexus-Generation")]
    generation: String,
    #[serde(
        rename = "X-Nexus-Composition-Revision",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::explicit_id"
    )]
    revision: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Caller {
    Owner,
    Viewer,
    Planner,
}

impl Caller {
    pub fn owner(self) -> bool {
        self == Self::Owner
    }
}

pub fn caller(server: &Server, headers: &HeaderMap, uri: &Uri) -> Result<Caller, Error> {
    let token = crate::bearer(headers, uri)?;
    if server.plans.as_ref().and_then(|p| p.planner.as_deref()) == Some(token) {
        return Ok(Caller::Planner);
    }
    Ok(if authenticate(server, headers, uri)? {
        Caller::Owner
    } else {
        Caller::Viewer
    })
}

pub async fn validate(State(server): State<Server>, req: Request) -> Reply<serde_json::Value> {
    let caller = caller(&server, req.headers(), req.uri())?;
    let plan = check(&server, caller, req).await?;
    Ok(response(
        json!({"calls":plan.ordered_calls(),"executed":false,"authorization_granted":false}),
    ))
}

async fn check(server: &Server, caller: Caller, req: Request) -> Result<Checked, Error> {
    let invalid = (StatusCode::BAD_REQUEST, "invalid_plan");
    let mut types = req.headers().get_all(header::CONTENT_TYPE).iter();
    let expected_json = (StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected_json");
    let media = types
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .ok_or(expected_json)?;
    if types.next().is_some() || media.essence_str() != "application/json" {
        return Err(expected_json);
    }
    let bytes = plan_body(
        req,
        MAX_BYTES,
        (StatusCode::PAYLOAD_TOO_LARGE, "plan_too_large"),
    )
    .await?;
    let proposal: Proposal = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    if !(1..=MAX_CALLS).contains(&proposal.calls.len()) {
        return Err(invalid);
    }
    // Many positions may share one immutable contract and lease. Compare
    // the entire request (including every pin) before sharing anything.
    // The wire limit above counts positions, not distinct requests.
    let mut distinct = Vec::new();
    let mut order = Vec::with_capacity(proposal.calls.len());
    for call in proposal.calls {
        let index = distinct
            .iter()
            .position(|known| known == &call)
            .unwrap_or_else(|| {
                distinct.push(call);
                distinct.len() - 1
            });
        order.push(index);
    }
    let proposal = Proposal { calls: distinct };
    let workspace = server
        .runtime
        .plan_snapshot(proposal.calls.iter().filter_map(|call| {
            call.path
                .strip_prefix("/invoke/composition.")?
                .split_once('/')
                .map(|(id, _)| id)
        }))?;
    let contracts = server.runtime.contracts()?;
    let (review, leases) = resolve(
        server,
        caller.owner(),
        &proposal,
        &workspace,
        None,
        &contracts,
    )
    .await?;

    Ok(Checked {
        caller,
        contracts,
        proposal,
        order,
        calls: review,
        workspace,
        leases,
    })
}

// Kept server-side only. Public request pins cannot identify an unversioned
// policy edit or distinguish two instances registered under the same name.
type Leases = std::collections::BTreeMap<String, ApprovedRun>;

struct ApprovedRun {
    required: crate::Rights,
    actions: Vec<crate::Operation>,
    bound: workspace::BoundRun,
    grant: Option<crate::Grant>,
}

impl Checked {
    pub fn validate_dispatch(
        &self,
        scope: &wex_nexus::runtime::Scope,
        contracts: &std::sync::Arc<crate::contracts::Api>,
        run: &str,
        grant: &Option<crate::Grant>,
    ) -> Result<(), Error> {
        let approved = self.leases.get(run).ok_or(STALE)?;
        if &approved.grant != grant || !Arc::ptr_eq(&self.contracts, contracts) {
            return Err(STALE);
        }
        approved.bound.validate(scope)
    }
}

async fn resolve(
    server: &Server,
    owner: bool,
    proposal: &Proposal,
    workspace: &workspace::PlanSnapshot,
    previous: Option<&Leases>,
    contracts: &std::sync::Arc<crate::contracts::Api>,
) -> Result<(Vec<Value>, Leases), Error> {
    let mut leases = Leases::new();
    let policy = grants(server).await?;
    let scope = server.runtime.validate_registry(workspace)?;
    server.runtime.validate_contracts(contracts)?;
    for approved in previous.into_iter().flat_map(Leases::values) {
        approved.bound.validate(&scope)?;
    }
    let invalid = (StatusCode::BAD_REQUEST, "invalid_plan");
    let denied = (StatusCode::FORBIDDEN, "unavailable_call");
    let mut review = vec![];
    for call in &proposal.calls {
        let parts: Vec<_> = call.path.split('/').collect();
        let ["", "invoke", name, version, reference] = parts.as_slice() else {
            return Err(invalid);
        };
        if call.method != "GET" {
            return Err(invalid);
        }
        let run = workspace
            .runs
            .iter()
            .find(|r| r.id == *reference)
            .ok_or(denied)?;
        let bound = workspace::BoundRun::acquire(&scope, run).ok_or(denied)?;
        let actions = permitted(&bound.run, owner, policy.as_ref());
        let grant = policy.as_ref().and_then(|p| p.get(&run.id));
        let generation = generation_token(grant);
        let (published, required) = if let Some(id) = name.strip_prefix("composition.") {
            let recipe = workspace
                .recipes
                .get(id)
                .filter(|r| r.allowed(&actions) && *version == "1")
                .ok_or(denied)?;
            workspace::Runtime::validate_recipe(&scope, recipe)?;
            (
                recipe.contract(&bound, contracts, &generation),
                recipe.permissions(),
            )
        } else {
            let op = crate::contracts::operation(name, version).ok_or(denied)?;
            let entry = contracts
                .discover(&bound, &generation, &actions, true)
                .into_iter()
                .find(|v| v["request"]["path"] == call.path)
                .ok_or(denied)?;
            (entry, crate::Rights::from([op]))
        };
        if published["request"] != json!(call) || !server.registry.accepts_binding(run, grant)? {
            return Err(STALE);
        }
        if let Some(previous) = previous {
            if previous.get(&run.id).ok_or(STALE)?.grant.as_ref() != grant {
                return Err(STALE);
            }
        } else {
            // Each item is checked separately above. Only its immutable run
            // binding and grant are common to all operations on that run.
            let lease = leases.entry(run.id.clone()).or_insert_with(|| ApprovedRun {
                required: crate::Rights::new(),
                actions,
                bound,
                grant: grant.cloned(),
            });
            lease.required.extend(required);
        }
        review.push(published);
    }
    Ok((review, leases))
}

const MISSING: Error = (StatusCode::NOT_FOUND, "unknown_plan");
const BUSY: Error = (StatusCode::TOO_MANY_REQUESTS, "plans_busy");
const STALE: Error = (StatusCode::CONFLICT, "stale_response");

fn response(value: Value) -> ([(header::HeaderName, &'static str); 1], Json<Value>) {
    ([(header::CACHE_CONTROL, "no-store")], Json(value))
}

pub struct Checked {
    contracts: std::sync::Arc<crate::contracts::Api>,
    caller: Caller,
    proposal: Proposal,
    order: Vec<usize>,
    calls: Vec<Value>,
    workspace: workspace::PlanSnapshot,
    leases: Leases,
}

impl Checked {
    fn check_receipt(&self, index: usize, result: &crate::Observation) -> Result<(), Error> {
        let call = &self.proposal.calls[index];
        let run = self.leases.get(&result.run).ok_or(STALE)?;
        if result.request.as_ref() != Some(call)
            || call.path.rsplit('/').next() != Some(result.run.as_str())
            || result.provider != run.bound.run.provider.name
            || result.generation != call.headers.generation
            || result.actions != run.actions
            || self.calls[index]["composition"] != json!(result.composition)
        {
            return Err(STALE);
        }
        Ok(())
    }

    fn ordered_calls(&self) -> Vec<&Value> {
        self.order.iter().map(|&index| &self.calls[index]).collect()
    }

    pub fn validate_dependencies(
        &self,
        server: &Server,
        policy: Option<&crate::Grants>,
    ) -> Result<(), Error> {
        let scope = server.runtime.validate_registry(&self.workspace)?;
        server.runtime.validate_contracts(&self.contracts)?;
        for recipe in self.workspace.recipes.values() {
            workspace::Runtime::validate_recipe(&scope, recipe)?;
        }
        for call in self.leases.values() {
            call.bound.validate(&scope)?;
            let run = &call.bound.run;
            let grant = policy.and_then(|rules| rules.get(&run.id));
            if grant != call.grant.as_ref() || !server.registry.accepts_binding(run, grant)? {
                return Err(STALE);
            }
        }
        Ok(())
    }

    async fn current(&self, server: &Server) -> Result<(), Error> {
        let (calls, _) = resolve(
            server,
            self.caller.owner(),
            &self.proposal,
            &self.workspace,
            Some(&self.leases),
            &self.contracts,
        )
        .await?;
        if calls != self.calls {
            return Err(STALE);
        }
        Ok(())
    }
}

struct Pending {
    plan: Arc<Checked>,
    expires: Instant,
    confirmation: String,
    approved: bool,
}
impl Pending {
    fn review(&self, id: &str) -> Value {
        use std::collections::BTreeMap;
        let mut providers = BTreeMap::new();
        let mut generations = BTreeMap::new();
        let mut permissions = BTreeMap::new();
        for (id, run) in &self.plan.leases {
            providers.insert(id, run.bound.run.provider.name);
            generations.insert(id, generation_token(run.grant.as_ref()));
            permissions.insert(id, crate::permission_sets(&run.required, &run.actions));
        }
        json!({
            "id": id, "caller": self.plan.caller, "calls": self.plan.ordered_calls(),
            "providers": providers, "generation_by_run": generations,
            "permission_sets_by_run": permissions,
            "expires_in_seconds": self.expires.saturating_duration_since(Instant::now()).as_secs(),
            "confirmation": self.confirmation, "approved": self.approved
        })
    }
}

pub struct Plans {
    pub token: String,
    pub planner: Option<String>,
    pending: Mutex<HashMap<String, Pending>>,
    running: Semaphore,
    inserted: Notify,
}
impl Plans {
    pub fn new(token: String, planner: Option<String>) -> Self {
        Self {
            token,
            planner,
            pending: Mutex::default(),
            running: Semaphore::new(2),
            inserted: Notify::new(),
        }
    }
    fn live(&self) -> Result<MutexGuard<'_, HashMap<String, Pending>>, Error> {
        let mut entries = self.pending.lock().map_err(|_| BUSY)?;
        let now = Instant::now();
        entries.retain(|_, p| p.expires > now);
        Ok(entries)
    }
    // One timer for the entire queue. Do not keep individual plans alive
    // through a sleep or require another HTTP request to release leases.
    pub async fn expire(self: Arc<Self>) {
        loop {
            let next = match self.live() {
                Ok(entries) => entries.values().map(|p| p.expires).min(),
                Err(_) => return,
            };
            if let Some(deadline) = next {
                tokio::time::sleep_until(deadline).await;
            } else {
                self.inserted.notified().await;
            }
        }
    }

    async fn reclaim_if_full(&self, server: &Server, incoming: &Checked) -> Result<(), Error> {
        let candidates: Vec<_> = {
            let entries = self.live()?;
            entries
                .iter()
                .filter(|(_, p)| p.plan.caller == incoming.caller)
                .map(|(id, p)| (id.clone(), p.plan.clone()))
                .collect()
        };
        if candidates.len() < MAX_PENDING {
            return Ok(());
        }
        // One policy read for the caller's queue. Temporary failures must
        // never evict an otherwise valid approval.
        let policy = grants(server).await?;
        for (id, plan) in candidates {
            if plan.validate_dependencies(server, policy.as_ref()) == Err(STALE) {
                let mut entries = self.live()?;
                if entries
                    .get(&id)
                    .is_some_and(|p| Arc::ptr_eq(&p.plan, &plan))
                {
                    entries.remove(&id);
                }
            }
        }
        // Reading policy yielded after the incoming check. Apply the same
        // snapshot to it before reusing any of the recovered capacity.
        incoming.validate_dependencies(server, policy.as_ref())
    }

    // Authenticate the request before reading policy. Never keep the pending
    // map locked across I/O or revive a plan consumed during the check.
    async fn with_current(
        &self,
        server: &Server,
        id: &str,
        authorize: impl FnOnce(&Pending) -> Result<(), Error>,
        finish: impl FnOnce(&mut Pending) -> Value,
    ) -> Reply<Value> {
        let plan = {
            let entries = self.live()?;
            let pending = entries.get(id).ok_or(MISSING)?;
            authorize(pending)?;
            pending.plan.clone()
        };
        let result = plan.current(server).await;
        let mut entries = self.live()?;
        let pending = entries
            .get_mut(id)
            .filter(|p| Arc::ptr_eq(&plan, &p.plan))
            .ok_or(MISSING)?;
        if let Err(error) = result {
            if matches!(error.0, StatusCode::FORBIDDEN | StatusCode::CONFLICT) {
                entries.remove(id);
            }
            return Err(error);
        }
        Ok(response(finish(pending)))
    }

    fn reviewer(&self, req: &Request) -> Result<(), Error> {
        if crate::bearer(req.headers(), req.uri())? != self.token {
            return Err((StatusCode::UNAUTHORIZED, "invalid_session"));
        }
        Ok(())
    }
}

fn random_id() -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "entropy_unavailable"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

pub async fn prepare(State(server): State<Server>, req: Request) -> Reply<Value> {
    let plans = server.plans.as_ref().ok_or(MISSING)?;
    let caller = caller(&server, req.headers(), req.uri())?;
    let plan = check(&server, caller, req).await?;
    plans.reclaim_if_full(&server, &plan).await?;
    let id = random_id()?;
    let mut entries = plans.live()?;
    if entries.contains_key(&id)
        || entries.values().filter(|p| p.plan.caller == caller).count() >= MAX_PENDING
    {
        return Err(BUSY);
    }
    entries.insert(
        id.clone(),
        Pending {
            plan: Arc::new(plan),
            expires: Instant::now() + TTL,
            confirmation: random_id()?,
            approved: false,
        },
    );
    plans.inserted.notify_one();
    Ok(response(
        json!({"id":id,"expires_in_seconds":TTL.as_secs(),"approved":false}),
    ))
}

// Metadata only. Review remains the authority for the calls and confirmation.
async fn inbox(State(server): State<Server>, req: Request) -> Reply<Value> {
    let plans = server.plans.as_ref().ok_or(MISSING)?;
    plans.reviewer(&req)?;
    // Snapshot before reading policy so a newly inserted plan cannot be
    // evaluated against an older grant. Never consume a plan on a list read.
    let candidates: Vec<_> = plans
        .live()?
        .iter()
        .filter(|(_, p)| !p.approved)
        .map(|(id, p)| (id.clone(), p.plan.clone()))
        .collect();
    let policy = grants(&server).await?;
    let mut current = Vec::new();
    for (id, plan) in candidates {
        match plan.validate_dependencies(&server, policy.as_ref()) {
            Ok(()) => current.push((id, plan)),
            Err(STALE) => continue,
            Err(error) => return Err(error),
        }
    }
    let entries = plans.live()?;
    let now = Instant::now();
    let mut queue: Vec<_> = current
        .iter()
        .filter_map(|(id, plan)| {
            let p = entries.get(id)?;
            (!p.approved && p.expires > now && Arc::ptr_eq(&p.plan, plan)).then_some((id, p))
        })
        .collect();
    queue.sort_unstable_by_key(|(id, p)| (p.expires, *id));
    let pending: Vec<_> = queue
        .into_iter()
        .map(|(id, p)| {
            json!({
                "id": id, "caller": p.plan.caller, "call_count": p.plan.order.len(),
                "expires_in_seconds": (p.expires - now).as_secs()
            })
        })
        .collect();
    Ok(response(json!({"pending":pending})))
}

pub async fn inspect(
    State(server): State<Server>,
    Path(id): Path<String>,
    req: Request,
) -> Reply<Value> {
    let plans = server.plans.as_ref().ok_or(MISSING)?;
    plans.reviewer(&req)?;
    plans
        .with_current(&server, &id, |_| Ok(()), |pending| pending.review(&id))
        .await
}

pub async fn status(
    State(server): State<Server>,
    Path(id): Path<String>,
    req: Request,
) -> Reply<Value> {
    let plans = server.plans.as_ref().ok_or(MISSING)?;
    let caller = caller(&server, req.headers(), req.uri())?;
    plans
        .with_current(
            &server,
            &id,
            |pending| (pending.plan.caller == caller).then_some(()).ok_or(MISSING),
            |pending| json!({"approved":pending.approved}),
        )
        .await
}

// One deadline for the whole upload, including the final chunk. Never
// reserve a plan or an execution slot while waiting for a request body.
async fn plan_body(req: Request, limit: usize, invalid: Error) -> Result<axum::body::Bytes, Error> {
    crate::before_deadline(
        Instant::now() + BODY_TIMEOUT,
        (StatusCode::REQUEST_TIMEOUT, "plan_body_timeout"),
        async { to_bytes(req.into_body(), limit).await.map_err(|_| invalid) },
    )
    .await
}

async fn empty(req: Request) -> Result<(), Error> {
    plan_body(req, 0, (StatusCode::BAD_REQUEST, "unexpected_body")).await?;
    Ok(())
}

pub async fn approve(
    State(server): State<Server>,
    Path(id): Path<String>,
    req: Request,
) -> Reply<Value> {
    let plans = server.plans.as_ref().ok_or(MISSING)?;
    plans.reviewer(&req)?;
    let confirmations = req.headers().get_all("x-nexus-confirmation");
    let mut values = confirmations.iter();
    let invalid = (StatusCode::FORBIDDEN, "invalid_confirmation");
    let confirmation = values.next().ok_or(invalid)?.clone();
    if values.next().is_some() {
        return Err(invalid);
    }
    empty(req).await?;
    plans
        .with_current(
            &server,
            &id,
            |pending| {
                (confirmation == pending.confirmation)
                    .then_some(())
                    .ok_or(invalid)
            },
            |pending| {
                pending.approved = true;
                json!({"approved":true})
            },
        )
        .await
}

pub async fn cancel(
    State(server): State<Server>,
    Path(id): Path<String>,
    req: Request,
) -> Reply<Value> {
    let plans = server.plans.as_ref().ok_or(MISSING)?;
    let caller = caller(&server, req.headers(), req.uri())?;
    empty(req).await?;
    let mut entries = plans.live()?;
    if entries.get(&id).is_none_or(|p| p.plan.caller != caller) {
        return Err(MISSING);
    }
    entries.remove(&id);
    Ok(response(json!({"cancelled":true})))
}

pub async fn reject(
    State(server): State<Server>,
    Path(id): Path<String>,
    req: Request,
) -> Reply<Value> {
    let plans = server.plans.as_ref().ok_or(MISSING)?;
    plans.reviewer(&req)?;
    empty(req).await?;
    plans.live()?.remove(&id).ok_or(MISSING)?;
    Ok(response(json!({"rejected":true})))
}

const PLAN_TIMEOUT: Error = (StatusCode::GATEWAY_TIMEOUT, "plan_timeout");

async fn run_before<T>(
    expires: Instant,
    work: impl std::future::Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    let deadline = expires.min(Instant::now() + TIMEOUT);
    crate::before_deadline(deadline, PLAN_TIMEOUT, work).await
}

pub async fn execute(
    State(server): State<Server>,
    Path(id): Path<String>,
    req: Request,
) -> Reply<Value> {
    let plans = server.plans.as_ref().ok_or(MISSING)?;
    let caller = caller(&server, req.headers(), req.uri())?;
    empty(req).await?;
    // Report contention only for an approved plan owned by this caller.
    // Reserve capacity and consume the plan together, without awaiting I/O.
    let (pending, _permit) = {
        let mut entries = plans.live()?;
        let p = entries
            .get(&id)
            .filter(|p| p.plan.caller == caller)
            .ok_or(MISSING)?;
        if !p.approved {
            return Err((StatusCode::FORBIDDEN, "approval_required"));
        }
        let permit = plans.running.try_acquire().map_err(|_| BUSY)?;
        (entries.remove(&id).ok_or(MISSING)?, permit)
    };
    let plan = pending.plan;
    run_before(pending.expires, async {
        plan.current(&server).await?;
        let mut results = Vec::new();
        // Repeat the read even for identical positions. Only the checked
        // definition is shared, never a previous observation.
        for &index in &plan.order {
            let call = &plan.proposal.calls[index];
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-nexus-generation",
                call.headers.generation.parse().map_err(|_| STALE)?,
            );
            headers.insert(
                "x-nexus-binding",
                call.headers.binding.parse().map_err(|_| STALE)?,
            );
            if let Some(revision) = &call.headers.revision {
                headers.insert(
                    "x-nexus-composition-revision",
                    revision.parse().map_err(|_| STALE)?,
                );
            }
            let (_, Json(result)) = crate::invoke(
                server.clone(),
                caller.owner(),
                headers,
                call.path.parse().map_err(|_| STALE)?,
                Some(&plan),
            )
            .await?;
            // A different run or provider may have changed during this read.
            // Recheck before dispatching another call or releasing the last result.
            plan.current(&server).await?;
            plan.check_receipt(index, &result)?;
            results.push(BatchResult {
                index: results.len(),
                observation: result,
            });
        }
        Ok(response(json!({"plan_id":id,"results":results})))
    })
    .await
}

#[cfg(test)]
fn fixture_server(definitions: &[u8]) -> Server {
    use crate::{composition, source, workspace::Runtime};
    let runs = source::load("fixtures".into(), None, None).unwrap();
    let catalog = composition::compile(definitions).unwrap();
    let runtime = Arc::new(Runtime::new(runs, catalog).unwrap());
    let plans = Arc::new(Plans::new("reviewer".into(), None));
    Server {
        plans: Some(plans),
        reload: None,
        provider_reload: None,
        primary_reload: None,
        runtime,
        registry: Default::default(),
        access: None,
        owner: "owner".into(),
        viewer: "viewer".into(),
    }
}

#[tokio::test]
async fn receipt_requires_approved_run_and_dependency_graph() {
    let server = fixture_server(
        br#"[
        {"id":"base","label":"base","steps":["read-counts","summarize"]},
        {"id":"brief","label":"brief","steps":[{"use":"base"},"describe"]}
    ]"#,
    );
    let (_, Json(catalog)) = crate::capabilities(
        State(server.clone()),
        [(header::AUTHORIZATION, "Bearer viewer".parse().unwrap())]
            .into_iter()
            .collect(),
        "/capabilities/all".parse().unwrap(),
    )
    .await
    .unwrap();
    let item = catalog["contracts_by_run"]["run-01"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["composition"]["id"] == "brief")
        .unwrap();
    let req = Request::post("/plans/prepare")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(
            json!({"calls":[item["request"]]}).to_string(),
        ))
        .unwrap();
    let mut plan = check(&server, Caller::Viewer, req).await.unwrap();
    let (_, Json(mut result)) = crate::invoke(
        server,
        false,
        HeaderMap::new(),
        item["request"]["path"].as_str().unwrap().parse().unwrap(),
        Some(&plan),
    )
    .await
    .unwrap();
    assert_eq!(plan.check_receipt(0, &result), Ok(()));
    result.provider = "counts";
    assert_eq!(plan.check_receipt(0, &result), Err(STALE));
    result.provider = "fixture";
    result.run = "run-02".into();
    assert_eq!(plan.check_receipt(0, &result), Err(STALE));
    result.run = "run-01".into();
    result.generation = "7".into();
    assert_eq!(plan.check_receipt(0, &result), Err(STALE));
    result.generation = "static".into();
    let actions = std::mem::take(&mut result.actions);
    assert_eq!(plan.check_receipt(0, &result), Err(STALE));
    result.actions = actions;
    let composition = result.composition.take();
    assert_eq!(plan.check_receipt(0, &result), Err(STALE));
    result.composition = composition;
    assert_eq!(plan.check_receipt(0, &result), Ok(()));
    plan.calls[0]["composition"]["dependencies"]["base"]["revision"] = json!("different");
    assert_eq!(plan.check_receipt(0, &result), Err(STALE));
}

#[tokio::test(start_paused = true)]
async fn idle_queue_releases_old_compute_and_recipe_instances_at_expiry() {
    let server = fixture_server(include_bytes!("../compositions.json"));
    let runtime = server.runtime.clone();
    let plans = server.plans.as_ref().unwrap().clone();
    let worker = tokio::spawn(plans.clone().expire());
    tokio::task::yield_now().await;
    let headers = [(header::AUTHORIZATION, "Bearer viewer".parse().unwrap())]
        .into_iter()
        .collect();
    let (_, Json(catalog)) = crate::capabilities(
        State(server.clone()),
        headers,
        "/capabilities/all".parse().unwrap(),
    )
    .await
    .unwrap();
    let call = catalog["contracts_by_run"]["run-01"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["composition"]["id"] == "overview")
        .unwrap();
    let mut requests = vec![&call["request"]; MAX_CALLS];
    let brief = catalog["contracts_by_run"]["run-01"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["composition"]["id"] == "brief")
        .unwrap();
    requests[1] = &brief["request"];
    let req = Request::post("/plans/prepare")
        .header(header::AUTHORIZATION, "Bearer viewer")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(
            json!({"calls":requests}).to_string(),
        ))
        .unwrap();
    let (_, Json(receipt)) = prepare(State(server.clone()), req).await.unwrap();
    let id = receipt["id"].as_str().unwrap().to_owned();
    let review = || {
        inspect(
            State(server.clone()),
            Path(id.clone()),
            Request::get(format!("/plans/{id}/review"))
                .header(header::AUTHORIZATION, "Bearer reviewer")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
    };
    let (_, Json(initial)) = review().await.unwrap();
    assert_eq!(initial["calls"].as_array().unwrap().len(), MAX_CALLS);
    assert_eq!(initial["calls"][1], *brief);
    assert_eq!(
        initial["permission_sets_by_run"]["run-01"],
        json!([["progress", "research-status", "read-counts"]])
    );
    assert_eq!(initial["expires_in_seconds"], TTL.as_secs());
    tokio::time::advance(Duration::from_secs(10)).await;
    let (_, Json(later)) = review().await.unwrap();
    assert_eq!(later["expires_in_seconds"], TTL.as_secs() - 10);
    assert_eq!(later["confirmation"], initial["confirmation"]);
    let (compute, recipe) = {
        let entries = plans.pending.lock().unwrap();
        let pending = &entries[receipt["id"].as_str().unwrap()];
        assert_eq!(pending.plan.leases.len(), 1);
        assert_eq!(pending.plan.calls.len(), 2);
        (
            Arc::downgrade(&pending.plan.contracts),
            Arc::downgrade(&pending.plan.workspace.recipes["overview"]),
        )
    };
    runtime.configure_primary(b"false").unwrap();
    runtime.publish(Default::default()).unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(TTL - Duration::from_secs(11)).await;
    tokio::task::yield_now().await;
    assert!(compute.upgrade().is_some() && recipe.upgrade().is_some());
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    // Inspect directly: calling live() would mask a missing timer.
    assert!(plans.pending.lock().unwrap().is_empty());
    assert!(compute.upgrade().is_none() && recipe.upgrade().is_none());
    worker.abort();
}

#[tokio::test(start_paused = true)]
async fn deadline_wins_over_simultaneously_ready_batch_work() {
    let timeout = Err((StatusCode::GATEWAY_TIMEOUT, "plan_timeout"));
    for lifetime in [Duration::from_secs(1), TTL] {
        let expires = Instant::now() + lifetime;
        let ready_at = Instant::now() + lifetime.min(TIMEOUT);
        let mut dispatched = false;
        let result = run_before(expires, async {
            tokio::time::sleep_until(ready_at).await;
            dispatched = true;
            Ok(())
        })
        .await;
        assert_eq!(result, timeout);
        assert!(!dispatched, "a late wake must not dispatch the next item");
    }
    assert_eq!(run_before(Instant::now(), async { Ok(()) }).await, timeout);
    assert_eq!(
        run_before(Instant::now() + TTL, async { Ok(()) }).await,
        Ok(())
    );
}

#[tokio::test(start_paused = true)]
async fn expired_plan_never_polls_ready_source_even_between_timer_ticks() {
    tokio::time::advance(Duration::from_micros(10)).await;
    let mut started = false;
    let result = run_before(Instant::now(), async {
        started = true;
        Ok(())
    })
    .await;
    assert_eq!(result, Err(PLAN_TIMEOUT));
    assert!(!started);
}

#[tokio::test(start_paused = true)]
async fn final_body_frame_must_arrive_before_deadline() {
    use axum::body::{Body, Bytes};
    for data in [Bytes::new(), Bytes::from_static(b"{}")] {
        let upload = |delay| {
            let frame = data.clone();
            let body = Body::from_stream(futures_util::stream::once(async move {
                tokio::time::sleep(delay).await;
                Ok::<_, std::convert::Infallible>(frame)
            }));
            plan_body(Request::new(body), data.len(), MISSING)
        };
        assert_eq!(
            upload(BODY_TIMEOUT).await,
            Err((StatusCode::REQUEST_TIMEOUT, "plan_body_timeout"))
        );
        assert_eq!(
            upload(BODY_TIMEOUT - Duration::from_millis(10)).await,
            Ok(data)
        );
    }
}
