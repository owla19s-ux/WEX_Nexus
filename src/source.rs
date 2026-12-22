//! Local registration and conversion to whole-population counts.
use crate::{progress::Counts, sp, Error, Operation, Plan};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    Fixture,
    WexSp,
    Counts,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub id: String,
    pub directory: PathBuf,
    pub source: String,
    pub owner_only: bool,
    pub provider: Provider,
}

pub fn load(root: PathBuf, binary: Option<&Path>, file: Option<PathBuf>) -> io::Result<Vec<Run>> {
    let invalid = || io::Error::other("invalid run registration");
    let mut runs: Vec<Run> = if let Some(file) = file {
        serde_json::from_slice(&std::fs::read(file)?).map_err(|_| invalid())?
    } else {
        let provider = if binary.is_some() {
            Provider::WexSp
        } else {
            Provider::Fixture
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
            provider,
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
            || (r.provider == Provider::WexSp && binary.is_none())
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
    Ok(runs)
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
    pub fn supported(&self) -> &'static [Operation] {
        use Operation::*;
        match self.provider {
            Provider::WexSp => &[
                Progress,
                ResearchStatus,
                ResearchWindow,
                ResearchQueueStatus,
                ReadCounts,
            ],
            Provider::Fixture => &[Progress, ResearchStatus, ReadCounts],
            Provider::Counts => &[Progress, ReadCounts],
        }
    }

    pub async fn query(
        &self,
        binary: Option<&Path>,
        dir: &Path,
        action: sp::Action,
    ) -> Result<Value, Error> {
        match self.provider {
            Provider::WexSp => {
                sp::query(
                    binary.ok_or((StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"))?,
                    dir,
                    &self.source,
                    action,
                )
                .await
            }
            Provider::Fixture => {
                let bytes = read_small_file(&dir.join("layout.json")).await?;
                let invalid = (StatusCode::BAD_GATEWAY, "invalid_status");
                let p: Plan = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
                p.validate(&self.source)?;
                serde_json::to_value(p).map_err(|_| invalid)
            }
            Provider::Counts => Err((StatusCode::NOT_FOUND, "unsupported_action")),
        }
    }

    pub async fn read_counts(&self, binary: Option<&Path>, dir: &Path) -> Result<Reading, Error> {
        let doc: Document = match self.provider {
            Provider::Counts => {
                let bytes = read_small_file(&dir.join("counts.json")).await?;
                let doc: Document = serde_json::from_slice(&bytes)
                    .map_err(|_| (StatusCode::BAD_GATEWAY, "invalid_population"))?;
                if doc.source != self.source {
                    return Err((StatusCode::CONFLICT, "verify_identity"));
                }
                doc
            }
            Provider::Fixture | Provider::WexSp => {
                let value = self.query(binary, dir, sp::Action::Status).await?;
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

async fn read_small_file(path: &Path) -> Result<Vec<u8>, Error> {
    use tokio::io::AsyncReadExt;
    const LIMIT: u64 = 65536;
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "source_unavailable");
    if !tokio::fs::metadata(path)
        .await
        .map_err(|_| unavailable)?
        .is_file()
    {
        return Err(unavailable);
    }
    let f = tokio::fs::File::open(path).await.map_err(|_| unavailable)?;
    let mut bytes = Vec::new();
    f.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| unavailable)?;
    if bytes.len() as u64 > LIMIT {
        return Err((StatusCode::BAD_GATEWAY, "output_limit"));
    }
    Ok(bytes)
}
