use crate::{Error, Plan};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, sync::Semaphore, time::Instant};

const INVALID: Error = (StatusCode::BAD_GATEWAY, "invalid_status");
const LIMIT: u64 = 65536;
static SLOTS: Semaphore = Semaphore::const_new(4);

pub enum Action {
    Status,
    Queue,
    Window(u64),
}

#[derive(Serialize, Deserialize)]
struct Queue {
    id: String,
    total: u64,
    completed: u64,
    failed: u64,
    interrupted: u64,
    finished: bool,
    blocked: bool,
    plans: Vec<Plan>,
}

#[derive(Serialize, Deserialize)]
struct Window {
    id: String,
    total: u64,
    start: u64,
    count: u64,
    batch_id: String,
    batch: Option<Batch>,
}

#[derive(Serialize, Deserialize)]
struct Batch {
    id: String,
    finished: bool,
    cases: Vec<Case>,
}

#[derive(Serialize, Deserialize)]
struct Case {
    id: String,
    status: String,
}

async fn execute(binary: &Path, dir: &Path, action: &Action) -> Result<Vec<u8>, Error> {
    let _slot = SLOTS
        .try_acquire()
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "busy"))?;
    let mut cmd = Command::new(binary);
    cmd.arg(dir)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    match action {
        Action::Status => cmd.args(["research-status", "layout"]),
        Action::Queue => cmd.args(["research-queue-status", "demo"]),
        Action::Window(index) => cmd
            .args(["research-window", "layout"])
            .arg(index.to_string()),
    };
    let mut child = cmd
        .spawn()
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"))?;
    let failed = (StatusCode::BAD_GATEWAY, "runtime_failed");
    let mut stdout = child.stdout.take().ok_or(failed)?.take(LIMIT + 1);
    let mut bytes = Vec::new();
    stdout.read_to_end(&mut bytes).await.map_err(|_| failed)?;
    if bytes.len() as u64 > LIMIT {
        return Err((StatusCode::BAD_GATEWAY, "output_limit"));
    }
    if !child.wait().await.map_err(|_| failed)?.success() {
        return Err(failed);
    }
    Ok(bytes)
}

async fn verify_source(dir: &Path, source: &str) -> Result<(), Error> {
    let bytes = crate::source::read_small_file(&dir.join(".nexus-source")).await?;
    let marker = std::str::from_utf8(&bytes)
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "source_unavailable"))?;
    if marker.trim() != source {
        return Err((StatusCode::CONFLICT, "verify_identity"));
    }
    Ok(())
}

async fn run_with_timeout(
    command: impl std::future::Future<Output = Result<Vec<u8>, Error>>,
) -> Result<Vec<u8>, Error> {
    crate::before_deadline(
        Instant::now() + Duration::from_secs(5),
        (StatusCode::GATEWAY_TIMEOUT, "runtime_timeout"),
        command,
    )
    .await
}

pub async fn query(
    binary: &Path,
    dir: &Path,
    source: &str,
    action: Action,
    before_read: impl std::future::Future<Output = Result<(), Error>>,
) -> Result<Value, Error> {
    verify_source(dir, source).await?;
    before_read.await?;
    let result = run_with_timeout(execute(binary, dir, &action)).await;
    verify_source(dir, source).await?;
    let bytes = result?;
    let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    match action {
        Action::Status => {
            let object = value.as_object_mut().ok_or(INVALID)?;
            object.insert("source".into(), source.into());
            let plan: Plan = serde_json::from_value(value).map_err(|_| INVALID)?;
            plan.validate(source)?;
            serde_json::to_value(plan)
        }
        Action::Queue => {
            // Only the single registered plan is in this session's scope.
            let plans = value["plans"].as_array_mut().ok_or(INVALID)?;
            if plans.len() != 1 {
                return Err(INVALID);
            }
            plans[0]
                .as_object_mut()
                .ok_or(INVALID)?
                .insert("source".into(), source.into());
            let q: Queue = serde_json::from_value(value).map_err(|_| INVALID)?;
            let p = &q.plans[0];
            p.validate(source)?;
            if q.id != "demo"
                || q.finished != p.finished
                || q.blocked != (p.failed > 0 || p.interrupted > 0)
                || (q.total, q.completed, q.failed, q.interrupted)
                    != (p.total, p.completed, p.failed, p.interrupted)
            {
                return Err(INVALID);
            }
            serde_json::to_value(q)
        }
        Action::Window(index) => {
            if value.get("batch").is_none() {
                return Err(INVALID);
            }
            let w: Window = serde_json::from_value(value).map_err(|_| INVALID)?;
            let end = w.start.checked_add(w.count).ok_or(INVALID)?;
            if w.id != "layout"
                || w.batch_id != format!("layout-{}", w.start)
                || end > w.total
                || !(w.start..end).contains(&index)
                || w.count > 64
                || w.batch.as_ref().is_some_and(|b| {
                    b.id != w.batch_id
                        || b.cases.len() as u64 != w.count
                        || b.cases
                            .iter()
                            .any(|c| !c.id.starts_with(&format!("{}-", w.batch_id)))
                })
            {
                return Err(INVALID);
            }
            serde_json::to_value(w)
        }
    }
    .map_err(|_| INVALID)
}

#[tokio::test(start_paused = true)]
async fn late_runtime_output_is_never_used() {
    let response = run_with_timeout(async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(vec![1])
    })
    .await;
    assert_eq!(
        response,
        Err((StatusCode::GATEWAY_TIMEOUT, "runtime_timeout"))
    );
    assert_eq!(run_with_timeout(async { Ok(vec![2]) }).await, Ok(vec![2]));
}
