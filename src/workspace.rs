use crate::{composition::Catalog, Error, Run, StatusCode};
use std::sync::{Arc, RwLock, RwLockReadGuard};
use wex_nexus::runtime::{Lease, Scope, State};

const UNAVAILABLE: Error = (StatusCode::SERVICE_UNAVAILABLE, "workspace_unavailable");

pub struct Workspace {
    pub runs: Arc<Vec<Run>>,
    pub recipes: Arc<Catalog>,
}

pub struct Runtime(RwLock<Scope>);

impl Runtime {
    pub fn new(runs: Vec<Run>, recipes: Catalog) -> std::io::Result<Self> {
        let mut scope = Scope::default();
        let runs = Arc::new(runs);
        let recipes = Arc::new(recipes);
        let invalid = |e| std::io::Error::other(format!("workspace registration: {e:?}"));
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
        Ok(Self(RwLock::new(scope)))
    }

    pub fn diagnostics(&self) -> Result<serde_json::Value, Error> {
        let scope = self.0.read().map_err(|_| UNAVAILABLE)?;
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

    pub fn acquire(&self) -> Result<Lease, Error> {
        self.0
            .read()
            .map_err(|_| UNAVAILABLE)?
            .acquire("workspace")
            .ok_or(UNAVAILABLE)
    }

    pub fn publish(&self, catalog: Catalog) -> Result<bool, Error> {
        let mut scope = self.0.write().map_err(|_| UNAVAILABLE)?;
        let active = scope.acquire("recipes").ok_or(UNAVAILABLE)?;
        if active.get::<Arc<Catalog>>().ok_or(UNAVAILABLE)?.as_ref() == &catalog {
            return Ok(false);
        }
        let next = Arc::new(catalog);
        scope
            .update("recipes", move |_| Ok(next.clone()))
            .map_err(|_| UNAVAILABLE)?;
        Ok(true)
    }

    // Ordinary queries only depend on runs. Catalog updates must not interrupt them.
    pub fn validate_runs(
        &self,
        workspace: &Workspace,
    ) -> Result<RwLockReadGuard<'_, Scope>, Error> {
        let guard = self.0.read().map_err(|_| UNAVAILABLE)?;
        let active = guard.acquire("runs").ok_or(UNAVAILABLE)?;
        if !Arc::ptr_eq(
            active.get::<Arc<Vec<Run>>>().ok_or(UNAVAILABLE)?,
            &workspace.runs,
        ) {
            return Err((StatusCode::CONFLICT, "stale_response"));
        }
        Ok(guard)
    }

    // Hold only during synchronous publication, never during upstream I/O.
    pub fn validate(&self, lease: &Lease) -> Result<RwLockReadGuard<'_, Scope>, Error> {
        let guard = self.0.read().map_err(|_| UNAVAILABLE)?;
        if !guard.current("workspace", lease) {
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
        .0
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
    runtime.0.write().unwrap().remove("recipes").unwrap();
    assert_eq!(runtime.acquire().err(), Some(UNAVAILABLE));
    let report = runtime.diagnostics().unwrap();
    assert_eq!(report["workspace"]["state"], "waiting");
    assert_eq!(
        report["workspace"]["missing"],
        serde_json::json!(["recipes"])
    );
    runtime
        .0
        .write()
        .unwrap()
        .register("broken", &[], |_| Err::<(), _>("private path".into()))
        .unwrap();
    let report = runtime.diagnostics().unwrap();
    assert_eq!(report["broken"]["state"], "failed");
    assert!(!report.to_string().contains("private path"));
    runtime
        .0
        .write()
        .unwrap()
        .register("recipes", &[], move |_| Ok(Arc::new(catalog())))
        .unwrap();
    assert!(runtime.validate(&next).is_err());
    assert!(runtime.validate(&runtime.acquire().unwrap()).is_ok());
}
