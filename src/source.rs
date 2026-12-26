//! Local registration and conversion to whole-population counts.
use crate::{progress::Counts, sp, Error, Operation, Plan};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
enum PlanReader {
    Fixture,
    Sp(Arc<Path>),
}

impl PlanReader {
    async fn status(
        &self,
        dir: &Path,
        source: &str,
        before_read: impl Future<Output = Result<(), Error>>,
    ) -> Result<Value, Error> {
        match self {
            Self::Sp(binary) => {
                sp::query(binary, dir, source, sp::Action::Status, before_read).await
            }
            Self::Fixture => {
                before_read.await?;
                let bytes = read_small_file(&dir.join("layout.json")).await?;
                let invalid = (StatusCode::BAD_GATEWAY, "invalid_status");
                let p: Plan = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
                p.validate(source)?;
                serde_json::to_value(p).map_err(|_| invalid)
            }
        }
    }
}

#[derive(Clone)]
enum Reader {
    Counts,
    Plan(PlanReader),
}

enum Handler {
    Progress(Reader),
    ReadCounts(Reader),
    Status(PlanReader),
    Queue(Arc<Path>),
    Window(Arc<Path>),
}

impl Handler {
    fn operation(&self) -> Operation {
        match self {
            Self::Progress(_) => Operation::Progress,
            Self::ReadCounts(_) => Operation::ReadCounts,
            Self::Status(_) => Operation::ResearchStatus,
            Self::Queue(_) => Operation::ResearchQueueStatus,
            Self::Window(_) => Operation::ResearchWindow,
        }
    }
}

pub struct Provider {
    pub name: &'static str,
    handlers: BTreeMap<Operation, Handler>,
}

#[derive(Default)]
struct Registry(BTreeMap<&'static str, Arc<Provider>>);

impl Registry {
    fn register(&mut self, name: &'static str, reader: Reader) -> io::Result<()> {
        if name.is_empty() || self.0.contains_key(name) {
            return Err(io::Error::other("invalid or duplicate provider"));
        }
        let mut handlers = vec![
            Handler::Progress(reader.clone()),
            Handler::ReadCounts(reader.clone()),
        ];
        if let Reader::Plan(plan) = reader {
            if let PlanReader::Sp(binary) = &plan {
                handlers.extend([
                    Handler::Window(binary.clone()),
                    Handler::Queue(binary.clone()),
                ]);
            }
            handlers.push(Handler::Status(plan));
        }
        let handlers = handlers.into_iter().map(|h| (h.operation(), h)).collect();
        self.0.insert(name, Arc::new(Provider { name, handlers }));
        Ok(())
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run<P = Arc<Provider>> {
    pub id: String,
    pub directory: PathBuf,
    pub source: String,
    pub owner_only: bool,
    pub provider: P,
}

pub fn load(root: PathBuf, binary: Option<&Path>, file: Option<PathBuf>) -> io::Result<Vec<Run>> {
    let invalid = || io::Error::other("invalid run registration");
    let mut registry = Registry::default();
    registry.register("counts", Reader::Counts)?;
    registry.register("fixture", Reader::Plan(PlanReader::Fixture))?;
    if let Some(path) = binary {
        registry.register("wex-sp", Reader::Plan(PlanReader::Sp(path.into())))?;
    }
    let mut runs: Vec<Run<String>> = if let Some(file) = file {
        serde_json::from_slice(&crate::reload::read_config(&file)?).map_err(|_| invalid())?
    } else {
        let provider = if binary.is_some() {
            "wex-sp"
        } else {
            "fixture"
        };
        [
            ("run-01", "a", "alpha", false),
            ("run-02", "b", "beta", true),
        ]
        .into_iter()
        .map(|(id, folder, source, owner_only)| Run {
            id: id.into(),
            directory: folder.into(),
            source: source.into(),
            owner_only,
            provider: provider.into(),
        })
        .collect()
    };
    let mut ids = std::collections::HashSet::new();
    for r in &mut runs {
        if !r
            .id
            .strip_prefix("run-")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            || r.id.len() > 48
            || !ids.insert(r.id.clone())
            || r.source.trim().is_empty()
            || r.directory.as_os_str().is_empty()
            || (r.id == "run-02" && !r.owner_only)
        {
            return Err(invalid());
        }
        if r.directory.is_relative() {
            if !r
                .directory
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Err(invalid());
            }
            r.directory = root.join(&r.directory);
        }
    }
    runs.into_iter()
        .map(|r| {
            Ok(Run {
                id: r.id,
                directory: r.directory,
                source: r.source,
                owner_only: r.owner_only,
                provider: registry
                    .0
                    .get(r.provider.as_str())
                    .cloned()
                    .ok_or_else(invalid)?,
            })
        })
        .collect()
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Whole,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    source: String,
    scope: Scope,
    counts: Counts,
    finished: Option<bool>,
}

pub struct Reading {
    pub source: String,
    pub scope: Scope,
    pub counts: Counts,
    pub finished: Option<bool>,
    pub read_at_ms: u128,
}

impl Run {
    pub fn supports(&self, operation: Operation) -> bool {
        self.provider.handlers.contains_key(&operation)
    }

    pub fn supported(&self) -> impl Iterator<Item = Operation> + '_ {
        self.provider.handlers.keys().copied()
    }

    pub async fn execute(
        &self,
        dir: &Path,
        operation: Operation,
        index: Option<u64>,
        before_read: impl Future<Output = Result<(), Error>>,
        transform: impl FnOnce(Reading) -> Result<Value, Error>,
    ) -> Result<Value, Error> {
        let unsupported = (StatusCode::NOT_FOUND, "unknown_run");
        match self.provider.handlers.get(&operation).ok_or(unsupported)? {
            Handler::Progress(reader) | Handler::ReadCounts(reader) => {
                let reading = self.read_counts(dir, reader, before_read).await?;
                transform(reading)
            }
            Handler::Status(plan) => plan.status(dir, &self.source, before_read).await,
            Handler::Queue(binary) => {
                sp::query(binary, dir, &self.source, sp::Action::Queue, before_read).await
            }
            Handler::Window(binary) => {
                sp::query(
                    binary,
                    dir,
                    &self.source,
                    sp::Action::Window(index.ok_or(unsupported)?),
                    before_read,
                )
                .await
            }
        }
    }

    async fn read_counts(
        &self,
        dir: &Path,
        reader: &Reader,
        before_read: impl Future<Output = Result<(), Error>>,
    ) -> Result<Reading, Error> {
        let doc: Document = match reader {
            Reader::Counts => {
                before_read.await?;
                let bytes = read_small_file(&dir.join("counts.json")).await?;
                let doc: Document = serde_json::from_slice(&bytes)
                    .map_err(|_| (StatusCode::BAD_GATEWAY, "invalid_population"))?;
                if doc.source != self.source {
                    return Err((StatusCode::CONFLICT, "verify_identity"));
                }
                doc
            }
            Reader::Plan(plan) => {
                let value = plan.status(dir, &self.source, before_read).await?;
                let p: Plan = serde_json::from_value(value)
                    .map_err(|_| (StatusCode::BAD_GATEWAY, "invalid_status"))?;
                Document {
                    source: p.source,
                    scope: Scope::Whole,
                    finished: Some(p.finished),
                    counts: Counts {
                        total: p.total,
                        completed: p.completed,
                        failed: p.failed,
                        interrupted: p.interrupted,
                    },
                }
            }
        };
        if !doc.counts.valid() {
            return Err((StatusCode::BAD_GATEWAY, "invalid_counts"));
        }
        Ok(Reading {
            source: doc.source,
            scope: doc.scope,
            counts: doc.counts,
            finished: doc.finished,
            read_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "clock_error"))?
                .as_millis(),
        })
    }
}

pub(crate) async fn read_small_file(path: &Path) -> Result<Vec<u8>, Error> {
    use std::io::Read;
    const LIMIT: u64 = 65536;
    // Source stalls must not occupy the slots used for access decisions.
    static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "source_unavailable");
    let path = path.to_owned();
    crate::bounded_read(&READS, unavailable, move || {
        if !path.metadata().map_err(|_| unavailable)?.is_file() {
            return Err(unavailable);
        }
        let file = std::fs::File::open(path).map_err(|_| unavailable)?;
        if !file.metadata().map_err(|_| unavailable)?.is_file() {
            return Err(unavailable);
        }
        let mut bytes = Vec::new();
        file.take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unavailable)?;
        if bytes.len() as u64 > LIMIT {
            return Err((StatusCode::BAD_GATEWAY, "output_limit"));
        }
        Ok(bytes)
    })
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn registration_controls_discovery_and_dispatch() {
    let mut registry = Registry::default();
    registry.register("tasks", Reader::Counts).unwrap();
    assert!(registry
        .register("tasks", Reader::Plan(PlanReader::Fixture))
        .is_err());
    let run = Run {
        id: "run-03".into(),
        directory: "fixtures/c".into(),
        source: "tasks".into(),
        owner_only: false,
        provider: registry.0["tasks"].clone(),
    };
    let actions = crate::permitted(&run, false, None);
    assert!(actions == [Operation::Progress, Operation::ReadCounts]);
    let api = crate::contracts::Api::new(true).unwrap();
    for op in actions.iter().copied() {
        let output = run
            .execute(&run.directory, op, None, async { Ok(()) }, |reading| {
                api.invoke(op, &actions, reading, None)
            })
            .await
            .unwrap();
        assert_eq!(output["source"], "tasks");
        assert!(output[if op == Operation::Progress {
            "summary"
        } else {
            "counts"
        }]
        .is_object());
    }
    for op in [
        Operation::ResearchStatus,
        Operation::ResearchQueueStatus,
        Operation::ResearchWindow,
    ] {
        assert!(!run.supports(op));
        assert_eq!(
            run.execute(&run.directory, op, None, async { Ok(()) }, |reading| api
                .invoke(op, &actions, reading, None))
                .await
                .err(),
            Some((StatusCode::NOT_FOUND, "unknown_run"))
        );
    }
}
