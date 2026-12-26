use crate::{
    composition::{Catalog, Recipe},
    source::Provider,
    Error, Run, StatusCode,
};
use std::sync::{Arc, RwLock, RwLockReadGuard};
use wex_nexus::runtime::{Lease, Scope, State};

const UNAVAILABLE: Error = (StatusCode::SERVICE_UNAVAILABLE, "workspace_unavailable");

struct Workspace {
    runs: Arc<Vec<Run>>,
    recipes: Arc<Catalog>,
}

pub struct Discovery {
    #[cfg(test)]
    lease: Lease,
    pub runs: Arc<Vec<Run>>,
    pub recipes: Option<Arc<Catalog>>,
}

pub struct PlanSnapshot {
    runs_lease: Lease,
    pub runs: Arc<Vec<Run>>,
    pub recipes: Catalog,
}

pub struct Query {
    runs: Lease,
    recipe: Result<Option<Arc<Recipe>>, Error>,
}

impl Query {
    pub fn runs(&self) -> &[Run] {
        self.runs
            .get::<Arc<Vec<Run>>>()
            .expect("registered runs type")
    }

    pub fn recipe(&self) -> Result<Option<&Recipe>, Error> {
        self.recipe.as_ref().map(Option::as_deref).map_err(|e| *e)
    }
}

#[derive(Clone)]
struct Adapter {
    provider: Arc<Provider>,
    revision: String,
}

pub struct BoundRun {
    revision: String,
    pub run: Run,
    lease: Lease,
}

fn provider_key(name: &str) -> String {
    format!("provider/{name}")
}

impl BoundRun {
    pub fn acquire(scope: &Scope, registration: &Run) -> Option<Self> {
        let name = registration.provider.name;
        let lease = scope.acquire(&provider_key(name))?;
        let adapter = lease.get::<Adapter>()?;
        let provider = &adapter.provider;
        if provider.name != name {
            return None;
        }
        let run = Run {
            provider: provider.clone(),
            ..registration.clone()
        };
        Some(Self {
            run,
            revision: adapter.revision.clone(),
            lease,
        })
    }

    pub fn binding(&self, api: &crate::contracts::Api) -> String {
        format!("{}.{}", self.revision, api.revision)
    }

    pub fn validate(&self, scope: &Scope) -> Result<(), Error> {
        if !scope.current(&provider_key(self.run.provider.name), &self.lease) {
            return Err((StatusCode::CONFLICT, "stale_response"));
        }
        Ok(())
    }
}

pub struct Runtime {
    scope: RwLock<Scope>,
    contracts: RwLock<Arc<crate::contracts::Api>>,
}

impl Runtime {
    pub fn new(runs: Vec<Run>, recipes: Catalog) -> std::io::Result<Self> {
        let mut scope = Scope::default();
        let runs = Arc::new(runs);
        let recipes = Arc::new(recipes);
        let invalid = |e| std::io::Error::other(format!("workspace registration: {e:?}"));
        // Providers are independent. A missing adapter must not suspend all runs.
        for run in runs.iter() {
            let key = provider_key(run.provider.name);
            if scope.state(&key).is_none() {
                let provider = Adapter {
                    provider: run.provider.clone(),
                    revision: crate::revision()?,
                };
                scope
                    .register(&key, &[], move |_| Ok(provider.clone()))
                    .map_err(invalid)?;
            }
        }
        scope
            .register("workspace", &["runs", "recipes"], |deps| {
                Ok(Workspace {
                    runs: deps.get::<Arc<Vec<Run>>>("runs")?.clone(),
                    recipes: deps.get::<Arc<Catalog>>("recipes")?.clone(),
                })
            })
            .map_err(invalid)?;
        scope
            .register("runs", &[], move |_| Ok(runs.clone()))
            .map_err(invalid)?;
        scope
            .register("recipes", &[], move |_| Ok(recipes.clone()))
            .map_err(invalid)?;
        if scope.state("workspace") != Some(State::Ready) {
            return Err(std::io::Error::other("workspace startup failed"));
        }
        Ok(Self {
            scope: RwLock::new(scope),
            contracts: RwLock::new(Arc::new(crate::contracts::Api::new(true)?)),
        })
    }

    pub fn contracts(&self) -> Result<Arc<crate::contracts::Api>, Error> {
        Ok(self.contracts.read().map_err(|_| UNAVAILABLE)?.clone())
    }
    pub fn validate_contracts(&self, old: &Arc<crate::contracts::Api>) -> Result<(), Error> {
        if !Arc::ptr_eq(old, &self.contracts()?) {
            return Err((StatusCode::CONFLICT, "stale_response"));
        }
        Ok(())
    }
    pub fn configure_primary(&self, bytes: &[u8]) -> std::io::Result<bool> {
        let primary: bool = serde_json::from_slice(bytes)?;
        let mut active = self
            .contracts
            .write()
            .map_err(|_| std::io::Error::other("contracts unavailable"))?;
        if active.primary == primary {
            return Ok(false);
        }
        *active = Arc::new(crate::contracts::Api::new(primary)?);
        Ok(true)
    }

    pub fn configure_providers(&self, bytes: &[u8]) -> std::io::Result<bool> {
        use std::{
            collections::{BTreeMap, BTreeSet},
            io,
        };
        let invalid = || io::Error::other("invalid provider list");
        let names: Vec<&str> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        let enabled: BTreeSet<_> = names.iter().copied().collect();
        let mut scope = self
            .scope
            .write()
            .map_err(|_| io::Error::other("workspace unavailable"))?;
        let runs = scope.acquire("runs").ok_or_else(invalid)?;
        let providers: BTreeMap<_, _> = runs
            .get::<Arc<Vec<Run>>>()
            .ok_or_else(invalid)?
            .iter()
            .map(|run| (run.provider.name, run.provider.clone()))
            .collect();
        if names.len() != enabled.len() || enabled.iter().any(|name| !providers.contains_key(name))
        {
            return Err(invalid());
        }
        // Provider roots have no dependencies. Validate the complete list before
        // changing membership, and preserve leases for unchanged roots.
        // Allocate revisions before changing membership so entropy failure is atomic.
        let mut additions = BTreeMap::new();
        for (&name, provider) in &providers {
            if enabled.contains(name) && scope.state(&provider_key(name)).is_none() {
                additions.insert(
                    name,
                    Adapter {
                        provider: provider.clone(),
                        revision: crate::revision()?,
                    },
                );
            }
        }
        let mut changed = false;
        for name in providers.keys().copied() {
            let key = provider_key(name);
            match (enabled.contains(name), scope.state(&key).is_some()) {
                (true, false) => {
                    let adapter = additions.remove(name).ok_or_else(invalid)?;
                    scope.register(&key, &[], move |_| Ok(adapter.clone()))
                }
                (false, true) => scope.remove(&key),
                _ => continue,
            }
            .map_err(|_| invalid())?;
            changed = true;
        }
        Ok(changed)
    }

    pub fn diagnostics(&self) -> Result<serde_json::Value, Error> {
        let scope = self.scope.read().map_err(|_| UNAVAILABLE)?;
        let mut services = serde_json::Map::new();
        for (name, needs, state) in scope.services() {
            // Factory errors may contain private configuration.
            let (status, missing) = match state {
                State::Ready => ("ready", vec![]),
                State::Waiting(names) => ("waiting", names),
                State::Failed(_) => ("failed", vec![]),
            };
            services.insert(
                name.into(),
                serde_json::json!({
                    "state": status, "needs": needs, "missing": missing
                }),
            );
        }
        Ok(services.into())
    }

    // Capture the catalog and bind providers under one read guard. The
    // HTTP caller completes policy I/O before entering this section.
    pub fn discovery(&self) -> Result<(Discovery, RwLockReadGuard<'_, Scope>), Error> {
        let scope = self.scope.read().map_err(|_| UNAVAILABLE)?;
        let snapshot = Self::snapshot(&scope)?;
        Ok((snapshot, scope))
    }

    #[cfg(test)]
    pub fn acquire(&self) -> Result<Discovery, Error> {
        self.discovery().map(|(snapshot, _)| snapshot)
    }

    fn snapshot(scope: &Scope) -> Result<Discovery, Error> {
        if let Some(lease) = scope.acquire("workspace") {
            let workspace = lease.get::<Workspace>().ok_or(UNAVAILABLE)?;
            return Ok(Discovery {
                runs: workspace.runs.clone(),
                recipes: Some(workspace.recipes.clone()),
                #[cfg(test)]
                lease,
            });
        }
        // Only a missing catalog permits partial discovery. Do not mask
        // failures of the aggregate service or the required run registry.
        if scope.acquire("recipes").is_some() {
            return Err(UNAVAILABLE);
        }
        let lease = scope.acquire("runs").ok_or(UNAVAILABLE)?;
        Ok(Discovery {
            runs: lease.get::<Arc<Vec<Run>>>().ok_or(UNAVAILABLE)?.clone(),
            recipes: None,
            #[cfg(test)]
            lease,
        })
    }

    pub fn publish(&self, mut catalog: Catalog) -> Result<bool, Error> {
        let mut scope = self.scope.write().map_err(|_| UNAVAILABLE)?;
        let active = scope.acquire("recipes").ok_or(UNAVAILABLE)?;
        let current = active.get::<Arc<Catalog>>().ok_or(UNAVAILABLE)?;
        if current.as_ref() == &catalog {
            return Ok(false);
        }
        // Preserve identity only across consecutive, unchanged registrations.
        for (name, candidate) in &mut catalog {
            if let Some(old) = current.get(name) {
                if old == candidate {
                    *candidate = old.clone();
                }
            }
        }
        crate::composition::link_dependencies(&mut catalog);
        let next = Arc::new(catalog);
        scope
            .update_checked("recipes", move |_| Ok(next.clone()))
            .map_err(|_| UNAVAILABLE)?;
        Ok(true)
    }

    pub fn bind(&self, registration: &Run) -> Result<BoundRun, Error> {
        let scope = self.scope.read().map_err(|_| UNAVAILABLE)?;
        BoundRun::acquire(&scope, registration)
            .ok_or((StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"))
    }

    pub fn query(&self, name: Option<&str>) -> Result<Query, Error> {
        let scope = self.scope.read().map_err(|_| UNAVAILABLE)?;
        let runs = scope.acquire("runs").ok_or(UNAVAILABLE)?;
        // Resolve against this snapshot, but surface lookup errors only after authorization.
        let recipe = name
            .map(|id| {
                scope
                    .acquire("recipes")
                    .ok_or(UNAVAILABLE)?
                    .get::<Arc<Catalog>>()
                    .ok_or(UNAVAILABLE)?
                    .get(id)
                    .cloned()
                    .ok_or((StatusCode::NOT_FOUND, "unknown_composition"))
            })
            .transpose();
        Ok(Query { runs, recipe })
    }

    // Plans depend on the registry and each selected recipe, not the whole catalog.
    pub fn plan_snapshot<'a>(
        &self,
        ids: impl Iterator<Item = &'a str>,
    ) -> Result<PlanSnapshot, Error> {
        let scope = self.scope.read().map_err(|_| UNAVAILABLE)?;
        let runs_lease = scope.acquire("runs").ok_or(UNAVAILABLE)?;
        let mut recipes = Catalog::new();
        if let Some(active) = scope.acquire("recipes") {
            let catalog = active.get::<Arc<Catalog>>().ok_or(UNAVAILABLE)?;
            for id in ids {
                if let Some(recipe) = catalog.get(id) {
                    recipes.insert(id.to_owned(), recipe.clone());
                }
            }
        }
        Ok(PlanSnapshot {
            runs: runs_lease
                .get::<Arc<Vec<Run>>>()
                .ok_or(UNAVAILABLE)?
                .clone(),
            runs_lease,
            recipes,
        })
    }

    pub fn validate_registry(
        &self,
        snapshot: &PlanSnapshot,
    ) -> Result<RwLockReadGuard<'_, Scope>, Error> {
        self.validate_runs(&snapshot.runs_lease)
    }

    fn validate_runs(&self, runs: &Lease) -> Result<RwLockReadGuard<'_, Scope>, Error> {
        let guard = self.scope.read().map_err(|_| UNAVAILABLE)?;
        let stale = (StatusCode::CONFLICT, "stale_response");
        if !guard.current("runs", runs) {
            return Err(stale);
        }
        Ok(guard)
    }

    pub fn validate_recipe(guard: &Scope, recipe: &Arc<Recipe>) -> Result<(), Error> {
        let stale = (StatusCode::CONFLICT, "stale_response");
        let active = guard.acquire("recipes").ok_or(stale)?;
        let current = active.get::<Arc<Catalog>>().ok_or(UNAVAILABLE)?;
        if !current
            .get(&recipe.id)
            .is_some_and(|r| Arc::ptr_eq(r, recipe))
        {
            return Err(stale);
        }
        Ok(())
    }

    pub fn validate_query(&self, query: &Query) -> Result<RwLockReadGuard<'_, Scope>, Error> {
        let guard = self.validate_runs(&query.runs)?;
        if let Some(recipe) = query.recipe.as_ref().map_err(|e| *e)? {
            Self::validate_recipe(&guard, recipe)?;
        }
        Ok(guard)
    }

    // Test snapshots are deliberately held across publications.
    #[cfg(test)]
    pub fn validate(&self, snapshot: &Discovery) -> Result<RwLockReadGuard<'_, Scope>, Error> {
        let guard = self.scope.read().map_err(|_| UNAVAILABLE)?;
        let current = match &snapshot.recipes {
            Some(_) => guard.current("workspace", &snapshot.lease),
            None => guard.current("runs", &snapshot.lease) && guard.acquire("recipes").is_none(),
        };
        if !current {
            return Err((StatusCode::CONFLICT, "stale_response"));
        }
        Ok(guard)
    }
}

#[test]
fn workspace_tracks_catalog_lifetime() {
    let catalog = || crate::composition::compile(include_bytes!("../compositions.json")).unwrap();
    let runtime = Runtime::new(vec![], catalog()).unwrap();
    let old = runtime.acquire().unwrap();
    runtime
        .scope
        .write()
        .unwrap()
        .update("recipes", move |_| Ok(Arc::new(catalog())))
        .unwrap();
    assert!(matches!(
        runtime.validate(&old),
        Err((StatusCode::CONFLICT, "stale_response"))
    ));
    let next = runtime.acquire().unwrap();
    assert!(runtime.validate(&next).is_ok());
    runtime.scope.write().unwrap().remove("recipes").unwrap();
    let partial = runtime.acquire().unwrap();
    assert!(partial.recipes.is_none());
    assert!(runtime.validate(&partial).is_ok());
    let report = runtime.diagnostics().unwrap();
    assert_eq!(report["workspace"]["state"], "waiting");
    assert_eq!(
        report["workspace"]["missing"],
        serde_json::json!(["recipes"])
    );
    runtime
        .scope
        .write()
        .unwrap()
        .register("broken", &[], |_| Err::<(), _>("private path".into()))
        .unwrap();
    let report = runtime.diagnostics().unwrap();
    assert_eq!(report["broken"]["state"], "failed");
    assert!(!report.to_string().contains("private path"));
    runtime
        .scope
        .write()
        .unwrap()
        .register("recipes", &[], move |_| Ok(Arc::new(catalog())))
        .unwrap();
    assert!(runtime.validate(&next).is_err());
    assert!(runtime.validate(&partial).is_err());
    assert!(runtime.validate(&runtime.acquire().unwrap()).is_ok());
}

#[test]
fn queries_follow_only_continuously_registered_dependencies() {
    let catalog = || crate::composition::compile(include_bytes!("../compositions.json")).unwrap();
    let runtime = Runtime::new(vec![], catalog()).unwrap();
    let plain = runtime.query(None).unwrap();
    let overview = runtime.query(Some("overview")).unwrap();
    let brief = runtime.query(Some("brief")).unwrap();
    let mut reduced = catalog();
    reduced.remove("overview");
    assert!(runtime.publish(reduced).unwrap());
    assert!(runtime.validate_query(&overview).is_err());
    assert!(runtime.validate_query(&brief).is_ok());
    assert!(runtime.publish(catalog()).unwrap());
    assert!(runtime.validate_query(&overview).is_err());
    assert!(runtime.validate_query(&brief).is_ok());
    runtime.scope.write().unwrap().remove("recipes").unwrap();
    assert!(runtime.validate_query(&brief).is_err());
    assert!(runtime.query(Some("brief")).unwrap().recipe().is_err());
    assert!(runtime.query(None).is_ok());
    assert!(runtime.validate_query(&plain).is_ok());
    runtime.scope.write().unwrap().remove("runs").unwrap();
    assert!(runtime.validate_query(&plain).is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn discovery_survives_catalog_outage_without_expanding_access() {
    use crate::{capabilities, status, Server};
    use axum::{
        extract::State,
        http::{header, HeaderMap},
    };
    fn catalog() -> Catalog {
        crate::composition::compile(include_bytes!("../compositions.json")).unwrap()
    }
    let runs = crate::source::load("fixtures".into(), None, None).unwrap();
    let server = Server {
        plans: None,
        reload: None,
        provider_reload: None,
        primary_reload: None,
        runtime: Arc::new(Runtime::new(runs, catalog()).unwrap()),
        registry: Default::default(),
        access: None,
        owner: "owner".into(),
        viewer: "viewer".into(),
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, "Bearer viewer".parse().unwrap());
    let discover = || {
        capabilities(
            State(server.clone()),
            headers.clone(),
            "/capabilities".parse().unwrap(),
        )
    };
    let call = |path: &str| {
        status(
            State(server.clone()),
            headers.clone(),
            path.parse().unwrap(),
        )
    };
    let before = discover().await.unwrap().1 .0;
    assert_eq!(before["runs"], serde_json::json!(["run-01"]));
    assert!(before["compositions"]["overview"].is_object());
    server
        .runtime
        .scope
        .write()
        .unwrap()
        .remove("recipes")
        .unwrap();
    assert_eq!(
        call("/compositions/overview/run-02").await.err(),
        Some((StatusCode::FORBIDDEN, "denied"))
    );
    let partial = discover().await.unwrap().1 .0;
    for key in [
        "runs",
        "providers",
        "actions",
        "actions_by_run",
        "steps_by_run",
    ] {
        assert_eq!(partial[key], before[key]);
    }
    assert_eq!(partial["compositions"], serde_json::json!({}));
    assert_eq!(
        partial["compositions_by_run"],
        serde_json::json!({"run-01":[]})
    );
    assert!(call("/progress/run-01").await.is_ok());
    assert_eq!(
        call("/progress/run-02").await.err(),
        Some((StatusCode::FORBIDDEN, "denied"))
    );
    assert_eq!(
        call("/compositions/overview/run-01").await.err(),
        Some(UNAVAILABLE)
    );
    server
        .runtime
        .scope
        .write()
        .unwrap()
        .register("recipes", &[], |_| Ok(Arc::new(catalog())))
        .unwrap();
    let restored = discover().await.unwrap().1 .0;
    assert_eq!(
        restored["compositions_by_run"],
        before["compositions_by_run"]
    );
    assert_ne!(
        restored["compositions"]["overview"]["revision"],
        before["compositions"]["overview"]["revision"]
    );
    assert!(call("/compositions/overview/run-01").await.is_ok());
    server
        .runtime
        .scope
        .write()
        .unwrap()
        .remove("runs")
        .unwrap();
    assert_eq!(discover().await.err(), Some(UNAVAILABLE));
}

#[test]
fn rejected_catalog_keeps_discovery_and_inflight_recipe_current() {
    let runtime = Runtime::new(
        vec![],
        crate::composition::compile(include_bytes!("../compositions.json")).unwrap(),
    )
    .unwrap();
    runtime
        .scope
        .write()
        .unwrap()
        .register("reader", &["workspace"], |deps| {
            if deps.get::<Workspace>("workspace")?.recipes.is_empty() {
                return Err("reader requires a recipe".into());
            }
            Ok(())
        })
        .unwrap();
    let discovery = runtime.acquire().unwrap();
    let request = runtime.query(Some("overview")).unwrap();
    assert_eq!(runtime.publish(Catalog::new()), Err(UNAVAILABLE));
    assert!(runtime.validate(&discovery).is_ok());
    assert!(runtime.validate_query(&request).is_ok());
    assert_eq!(runtime.diagnostics().unwrap()["reader"]["state"], "ready");
    runtime.scope.write().unwrap().remove("reader").unwrap();
    assert_eq!(runtime.publish(Catalog::new()), Ok(true));
    assert!(runtime.validate(&discovery).is_err());
    assert!(runtime.validate_query(&request).is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn provider_restart_isolated_by_service_instance() {
    use crate::{capabilities, status, Server};
    use axum::{
        extract::State,
        http::{header, HeaderMap},
    };
    let runs =
        crate::source::load("fixtures".into(), None, Some("fixtures/runs.json".into())).unwrap();
    let runtime = Arc::new(Runtime::new(runs, Catalog::new()).unwrap());
    let server = Server {
        plans: None,
        reload: None,
        provider_reload: None,
        primary_reload: None,
        runtime: runtime.clone(),
        registry: Default::default(),
        access: None,
        owner: "owner".into(),
        viewer: "viewer".into(),
    };
    let headers = |owner: bool| {
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            if owner {
                "Bearer owner"
            } else {
                "Bearer viewer"
            }
            .parse()
            .unwrap(),
        );
        h
    };
    let discover = || {
        capabilities(
            State(server.clone()),
            headers(true),
            "/capabilities".parse().unwrap(),
        )
    };
    let call =
        |owner, path: &str| status(State(server.clone()), headers(owner), path.parse().unwrap());
    let snapshot = runtime.acquire().unwrap();
    let old = runtime.bind(&snapshot.runs[0]).unwrap();
    let counts = runtime.bind(&snapshot.runs[2]).unwrap();
    let before = discover().await.unwrap().1 .0;
    let key = provider_key("fixture");
    runtime.scope.write().unwrap().remove(&key).unwrap();
    let partial = discover().await.unwrap().1 .0;
    assert_eq!(partial["runs"], serde_json::json!(["run-03"]));
    assert_eq!(partial["providers"], serde_json::json!({"run-03":"counts"}));
    assert!(call(true, "/progress/run-03").await.is_ok());
    assert_eq!(
        call(false, "/progress/run-02").await.err(),
        Some((StatusCode::FORBIDDEN, "denied"))
    );
    assert_eq!(
        call(true, "/progress/run-01").await.err(),
        Some((StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"))
    );
    let adapter = Adapter {
        provider: old.run.provider.clone(),
        revision: crate::revision().unwrap(),
    };
    runtime
        .scope
        .write()
        .unwrap()
        .register(&key, &[], move |_| Ok(adapter.clone()))
        .unwrap();
    {
        let current = runtime.scope.read().unwrap();
        assert_eq!(
            old.validate(&current),
            Err((StatusCode::CONFLICT, "stale_response"))
        );
        assert!(counts.validate(&current).is_ok());
    }
    let after = discover().await.unwrap().1 .0;
    assert_ne!(
        after["contracts_by_run"]["run-01"],
        before["contracts_by_run"]["run-01"]
    );
    assert_eq!(
        after["contracts_by_run"]["run-03"],
        before["contracts_by_run"]["run-03"]
    );
    assert!(call(true, "/progress/run-01").await.is_ok());
}
