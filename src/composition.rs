//! Compile trusted local definitions into the supported read-only pipelines.
//! The HTTP handler authorizes and invokes the source exactly once per request.
use crate::{progress::Counts, Error, Plan};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    id: String,
    label: String,
    steps: Vec<String>,
}

#[derive(Clone, Copy)]
pub enum Output {
    Summary,
    Description,
    Exceptions,
}

#[derive(Serialize)]
pub struct Recipe {
    steps: Vec<String>,
    label: String,
    #[serde(skip)]
    pub output: Output,
}

pub type Catalog = BTreeMap<String, Recipe>;

pub fn compile(bytes: &[u8]) -> io::Result<Catalog> {
    let invalid = || io::Error::other("invalid or duplicate composition");
    let definitions: Vec<Definition> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let mut catalog = Catalog::new();
    for Definition { id, label, steps } in definitions {
        if id.is_empty()
            || id.len() > 48
            || !id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || label.trim().is_empty()
            || label.len() > 120
            || catalog.contains_key(&id)
        {
            return Err(invalid());
        }
        let names: Vec<_> = steps.iter().map(String::as_str).collect();
        let output = match names.as_slice() {
            ["research-status", "summarize"] => Output::Summary,
            ["research-status", "summarize", "describe"] => Output::Description,
            ["research-status", "summarize", "exceptions"] => Output::Exceptions,
            _ => return Err(invalid()),
        };
        catalog.insert(
            id,
            Recipe {
                label,
                output,
                steps,
            },
        );
    }
    Ok(catalog)
}

impl Output {
    pub fn apply(self, plan: Plan) -> Result<Value, Error> {
        let counts = Counts {
            total: plan.total,
            completed: plan.completed,
            failed: plan.failed,
            interrupted: plan.interrupted,
        };
        let summary = counts
            .summarize()
            .ok_or((StatusCode::BAD_GATEWAY, "invalid_counts"))?;
        let read_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "clock_error"))?
            .as_millis();
        let message = match self {
            Self::Summary => None,
            Self::Description => Some(summary.describe()),
            Self::Exceptions => Some(summary.exceptions()),
        };
        let mut result = json!({"source":plan.source,"read_at_ms":read_at,"finished":plan.finished,"summary":summary});
        if let Some(text) = message {
            result["description"] = text.into();
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_pipelines_are_rejected_at_startup() {
        for steps in [
            vec!["research-window", "summarize"],
            vec!["research-status", "describe"],
            vec!["research-local-step", "summarize"],
            vec!["research-status", "summarize", "brief"],
        ] {
            let input = json!([{"id":"a","label":"A","steps":steps}]);
            assert!(compile(input.to_string().as_bytes()).is_err());
        }
        let valid = json!({"id":"a","label":"A","steps":["research-status","summarize"]});
        assert!(compile(json!([valid, valid]).to_string().as_bytes()).is_err());
        for field in ["path", "token", "command"] {
            let mut invalid = valid.clone();
            invalid[field] = "extra".into();
            assert!(compile(json!([invalid]).to_string().as_bytes()).is_err());
        }
    }
}
