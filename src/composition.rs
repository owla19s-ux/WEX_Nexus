//! Validate a linear read-only data flow at registration, before any source is opened.
use crate::{source::Reading, Error, Operation};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io, sync::Arc};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    ResearchStatus,
    ReadCounts,
    Summarize,
    Describe,
    Exceptions,
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Run,
    Counts,
    Summary,
    Description,
}

#[derive(Serialize)]
struct Signature {
    input: Kind,
    output: Kind,
    permission: Operation,
}

impl Step {
    fn signature(self) -> Signature {
        use Kind::*;
        let (input, output, permission) = match self {
            Self::ResearchStatus => (Run, Counts, Operation::ResearchStatus),
            Self::ReadCounts => (Run, Counts, Operation::ReadCounts),
            Self::Summarize => (Counts, Summary, Operation::Progress),
            Self::Describe | Self::Exceptions => (Summary, Description, Operation::Progress),
        };
        Signature {
            input,
            output,
            permission,
        }
    }
}

// Discovery exposes the same typed steps used by the compiler, grouped by run.
// Steps are not endpoints. Only an administrator-registered recipe can execute.
pub fn available_steps(actions: &[Operation]) -> Vec<Value> {
    use Step::*;
    if !actions.contains(&Operation::Progress) {
        return Vec::new();
    }
    [ReadCounts, ResearchStatus, Summarize, Describe, Exceptions]
        .into_iter()
        .filter_map(|step| {
            let signature = step.signature();
            actions.contains(&signature.permission).then(|| {
                json!({
                    "id":step, "signature":signature,
                    "can_finish":matches!(signature.output,Kind::Summary|Kind::Description)
                })
            })
        })
        .collect()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    #[serde(skip)]
    pub(crate) revision: String,
    #[serde(skip_serializing)]
    pub(crate) id: String,
    label: String,
    pub(crate) steps: Vec<Step>,
}

// Publication compares definitions and keeps the previous Arc (and revision)
// for continuously registered recipes whose content did not change.
impl PartialEq for Recipe {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.label == other.label && self.steps == other.steps
    }
}

pub type Catalog = BTreeMap<String, Arc<Recipe>>;

pub fn compile(bytes: &[u8]) -> io::Result<Catalog> {
    let invalid = || io::Error::other("invalid or duplicate composition");
    let definitions: Vec<Recipe> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let mut catalog = Catalog::new();
    for mut recipe in definitions {
        let id = &recipe.id;
        if id.is_empty()
            || id.len() > 48
            || !id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || recipe.label.trim().is_empty()
            || recipe.label.len() > 120
            || catalog.contains_key(id)
        {
            return Err(invalid());
        }
        let mut kind = Kind::Run;
        for step in &recipe.steps {
            let signature = step.signature();
            if kind != signature.input {
                return Err(invalid());
            }
            kind = signature.output;
        }
        if !matches!(kind, Kind::Summary | Kind::Description) {
            return Err(invalid());
        }
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)
            .map_err(|_| io::Error::other("cannot allocate composition revision"))?;
        recipe.revision = format!("{:032x}", u128::from_be_bytes(bytes));
        catalog.insert(recipe.id.clone(), Arc::new(recipe));
    }
    Ok(catalog)
}

#[derive(Serialize)]
pub struct Receipt {
    id: String,
    revision: String,
    steps: Vec<Step>,
}

impl Recipe {
    // Capture the exact definition held by the validated query, never a fresh lookup.
    pub fn receipt(&self) -> Receipt {
        Receipt {
            id: self.id.clone(),
            revision: self.revision.clone(),
            steps: self.steps.clone(),
        }
    }

    pub fn allowed(&self, actions: &[Operation]) -> bool {
        self.steps
            .iter()
            .all(|s| actions.contains(&s.signature().permission))
    }
    pub fn describe(&self) -> Value {
        let signatures: Vec<_> = self.steps.iter().map(|s| s.signature()).collect();
        json!({"revision":self.revision,"label":self.label,"steps":self.steps,"signatures":signatures})
    }
}

// The authorized adapter has already executed the first step exactly once.
pub fn apply(recipe: Option<&Recipe>, reading: Reading, raw: bool) -> Result<Value, Error> {
    let mut result = json!({"source":reading.source,"scope":reading.scope,"read_at_ms":reading.read_at_ms,"finished":reading.finished});
    if raw {
        result["counts"] = json!(reading.counts);
        return Ok(result);
    }
    let transforms = recipe.map_or(&[Step::Summarize][..], |r| &r.steps[1..]);
    let invalid = (StatusCode::BAD_GATEWAY, "invalid_counts");
    let mut counts = Some(reading.counts);
    let mut summary = None;
    for step in transforms {
        match step {
            Step::Summarize => {
                summary = Some(counts.take().and_then(|c| c.summarize()).ok_or(invalid)?)
            }
            Step::Describe => {
                result["description"] = summary.as_ref().ok_or(invalid)?.describe().into()
            }
            Step::Exceptions => {
                result["description"] = summary.as_ref().ok_or(invalid)?.exceptions().into()
            }
            _ => return Err(invalid),
        }
    }
    result["summary"] = json!(summary.ok_or(invalid)?);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_pipelines_are_rejected_at_startup() {
        for steps in [
            vec!["read-counts", "summarize", "summarize"],
            vec!["read-counts", "summarize", "read-counts"],
            vec!["read-counts", "summarize", "describe", "exceptions"],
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
