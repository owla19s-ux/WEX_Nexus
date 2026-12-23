//! Compile authorized read-only compositions before opening any source.
mod organization;
use crate::{progress::Summary, source::Reading, Error, Operation};
use axum::http::StatusCode;
use organization::{Context, Inputs, Output, Registry, Strategy};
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

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Instruction {
    Step(Step),
    Organize {
        organize: String,
        inputs: Vec<String>,
    },
    Join {
        join: Vec<String>,
    },
    Reference {
        #[serde(rename = "use")]
        target: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    id: String,
    label: String,
    steps: Vec<Instruction>,
}

impl Definition {
    fn organization(&self) -> Option<(&str, &[String])> {
        match self.steps.as_slice() {
            [Instruction::Join { join }] => Some(("join", join)),
            [Instruction::Organize { organize, inputs }] => Some((organize, inputs)),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct Recipe {
    reference: Option<Arc<Recipe>>,
    strategy: Strategy,
    expanded: usize,
    inputs: Vec<String>,
    pub(crate) revision: String,
    pub(crate) id: String,
    label: String,
    pub(crate) steps: Vec<Step>,
    // Direct target first. Include labels in equality so upstream changes
    // invalidate dependent revisions without affecting unrelated branches.
    dependencies: Vec<(String, String)>,
    branches: BTreeMap<String, Arc<Recipe>>,
}

// Publication compares definitions and keeps the previous Arc (and revision)
// for continuously registered recipes whose content did not change.
impl PartialEq for Recipe {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.strategy.name == other.strategy.name
            && self.inputs == other.inputs
            && self.label == other.label
            && self.steps == other.steps
            && self.dependencies == other.dependencies
            && self.branches == other.branches
    }
}

pub type Catalog = BTreeMap<String, Arc<Recipe>>;

pub fn compile(bytes: &[u8]) -> io::Result<Catalog> {
    compile_with(bytes, &Registry::builtins()?)
}

fn compile_with(bytes: &[u8], registry: &Registry) -> io::Result<Catalog> {
    let linear = registry.get("linear")?;
    let invalid = || io::Error::other("invalid or duplicate composition");
    let definitions: Vec<Definition> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    let mut indexed = BTreeMap::new();
    for recipe in definitions {
        let id = &recipe.id;
        if id.is_empty()
            || id.len() > 48
            || !id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || recipe.label.trim().is_empty()
            || recipe.label.len() > 120
            || recipe.steps.is_empty()
            || recipe.steps.len() > 3
            || indexed.contains_key(id)
        {
            return Err(invalid());
        }
        indexed.insert(id.clone(), recipe);
    }
    let mut catalog = Catalog::new();
    for (id, definition) in &indexed {
        if definition.organization().is_some() {
            continue;
        }
        // Every named composition consumes a run, so references can only
        // occur at the head of a pipeline. Expand once, never dispatch recursively.
        let mut chain = vec![definition];
        while let Some(Instruction::Reference { target }) =
            chain.last().and_then(|d| d.steps.first())
        {
            if chain.len() >= 17 || chain.iter().any(|d| d.id == *target) {
                return Err(invalid());
            }
            chain.push(indexed.get(target).ok_or_else(invalid)?);
        }
        let mut steps = Vec::new();
        for item in chain.iter().rev() {
            for (position, instruction) in item.steps.iter().enumerate() {
                match instruction {
                    Instruction::Step(step) => steps.push(*step),
                    Instruction::Reference { .. } if position == 0 => (),
                    _ => return Err(invalid()),
                }
            }
        }
        let recipe = Recipe {
            reference: None,
            strategy: linear,
            expanded: 1,
            inputs: vec![],
            id: id.clone(),
            label: definition.label.clone(),
            steps,
            revision: revision()?,
            branches: BTreeMap::new(),
            dependencies: chain
                .iter()
                .skip(1)
                .map(|d| (d.id.clone(), d.label.clone()))
                .collect(),
        };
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
        catalog.insert(recipe.id.clone(), Arc::new(recipe));
    }
    // Compile one dependency layer at a time. All branches consume the same
    // reading. Bound expanded work as well as depth for shared subgraphs.
    for _ in 0..8 {
        let ready: Vec<_> = indexed
            .iter()
            .filter_map(|(id, d)| {
                let (name, names) = d.organization()?;
                (!catalog.contains_key(id) && names.iter().all(|n| catalog.contains_key(n)))
                    .then_some((id, name, names))
            })
            .collect();
        if ready.is_empty() {
            break;
        }
        for (id, name, names) in ready {
            let strategy = registry.get(name)?;
            let Inputs::Descriptions { min, ordered } = strategy.inputs else {
                return Err(invalid());
            };
            if !(min.max(1)..=16).contains(&names.len()) {
                return Err(invalid());
            }
            let mut branches = BTreeMap::new();
            let mut steps = Vec::new();
            let mut expanded = 1;
            for name in names {
                let branch = catalog.get(name).ok_or_else(invalid)?;
                expanded += branch.expanded;
                if expanded > 128 || branch.text_output().is_none() {
                    return Err(invalid());
                }
                let read = &branch.steps[0];
                if steps.is_empty() {
                    steps = vec![*read, Step::Summarize];
                }
                if steps[0] != *read || branches.insert(name.clone(), branch.clone()).is_some() {
                    return Err(invalid());
                }
            }
            catalog.insert(
                id.clone(),
                Arc::new(Recipe {
                    reference: None,
                    strategy,
                    expanded,
                    inputs: if ordered {
                        names.to_vec()
                    } else {
                        branches.keys().cloned().collect()
                    },
                    id: id.clone(),
                    label: indexed[id].label.clone(),
                    steps,
                    revision: revision()?,
                    dependencies: vec![],
                    branches,
                }),
            );
        }
    }
    if catalog.len() != indexed.len() {
        return Err(invalid());
    }
    link_dependencies(&mut catalog);
    Ok(catalog)
}

// Resolve links against the final catalog after unchanged revisions have been
// retained. Linear references precede organizations, then smaller subgraphs
// precede their parents. No live registry lookup is needed during a receipt.
pub fn link_dependencies(catalog: &mut Catalog) {
    let mut order: Vec<_> = catalog
        .values()
        .map(|r| (r.expanded, r.dependencies.len(), r.id.clone()))
        .collect();
    order.sort_unstable();
    for (_, _, id) in order {
        let recipe = &catalog[&id];
        let reference = recipe
            .dependencies
            .first()
            .map(|(name, _)| catalog[name].clone());
        let same_reference = match (&recipe.reference, &reference) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same_reference
            && recipe
                .branches
                .iter()
                .all(|(name, branch)| Arc::ptr_eq(branch, &catalog[name]))
        {
            continue;
        }
        let mut linked = recipe.as_ref().clone();
        linked.reference = reference;
        for (name, branch) in &mut linked.branches {
            *branch = catalog[name].clone();
        }
        catalog.insert(id, Arc::new(linked));
    }
}

fn revision() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| io::Error::other("cannot allocate composition revision"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum TextOutput {
    Step(Step),
    Strategy(&'static str),
}
pub type PlanKey = (&'static str, Vec<Step>, Vec<(String, TextOutput)>);

#[derive(Serialize)]
pub struct Receipt {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    dependencies: BTreeMap<String, Dependency>,
    #[serde(skip_serializing_if = "Option::is_none")]
    organization: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<String>,
    id: String,
    revision: String,
    steps: Vec<Step>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    uses: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    branches: BTreeMap<String, TextOutput>,
}

#[derive(Serialize)]
struct Dependency {
    revision: String,
    label: String,
    organization: &'static str,
    steps: Vec<Step>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<String>,
    #[serde(rename = "use", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
}

impl Recipe {
    fn text_output(&self) -> Option<TextOutput> {
        if self.strategy.produces_text {
            Some(TextOutput::Strategy(self.strategy.name))
        } else if let [_, Step::Summarize, step @ (Step::Describe | Step::Exceptions)] =
            self.steps.as_slice()
        {
            Some(TextOutput::Step(*step))
        } else {
            None
        }
    }

    fn outputs(&self) -> BTreeMap<String, TextOutput> {
        self.branches
            .iter()
            .map(|(id, r)| (id.clone(), r.text_output().expect("validated description")))
            .collect()
    }

    pub fn plan_key(&self) -> PlanKey {
        (
            self.strategy.name,
            self.steps.clone(),
            self.inputs
                .iter()
                .map(|id| {
                    (
                        id.clone(),
                        self.branches[id]
                            .text_output()
                            .expect("validated description"),
                    )
                })
                .collect(),
        )
    }

    fn collect_dependencies(&self, nodes: &mut BTreeMap<String, Dependency>) {
        for child in self.reference.iter().chain(self.branches.values()) {
            if nodes.contains_key(&child.id) {
                continue;
            }
            nodes.insert(
                child.id.clone(),
                Dependency {
                    revision: child.revision.clone(),
                    label: child.label.clone(),
                    organization: child.strategy.name,
                    steps: child.steps.clone(),
                    inputs: child.inputs.clone(),
                    reference: child.reference.as_ref().map(|r| r.id.clone()),
                },
            );
            child.collect_dependencies(nodes);
        }
    }

    // Capture the exact definition held by the validated query, never a fresh lookup.
    pub fn receipt(&self) -> Receipt {
        let mut dependencies = BTreeMap::new();
        self.collect_dependencies(&mut dependencies);
        Receipt {
            dependencies,
            organization: (!self.inputs.is_empty()).then_some(self.strategy.name),
            inputs: self.inputs.clone(),
            id: self.id.clone(),
            revision: self.revision.clone(),
            steps: self.steps.clone(),
            branches: self.outputs(),
            uses: self.dependencies.iter().map(|(id, _)| id.clone()).collect(),
        }
    }

    pub fn permissions(&self) -> crate::Rights {
        self.steps
            .iter()
            .map(|s| s.signature().permission)
            .chain(
                self.branches
                    .values()
                    .flat_map(|branch| branch.permissions()),
            )
            .collect()
    }

    pub fn allowed(&self, actions: &[Operation]) -> bool {
        self.permissions()
            .iter()
            .all(|op| op.satisfied(|a| actions.contains(&a)))
    }
    pub fn contract(&self, run: &str, generation: &str) -> Value {
        let name = format!("composition.{}", self.id);
        let permissions = self.permissions();
        json!({"description":{"contract":{"name":name,"version":1},"domain":"progress",
            "title":self.label,"level":"standard","input":"PopulationReading","output":"CompositionResult"},
            "permission":"progress","permissions":permissions,"permission_sets":[permissions],"effect":"read-only","composition":self.receipt(),
            "request":{"method":"GET","path":format!("/invoke/{name}/1/{run}"),
            "headers":{"X-Nexus-Generation":generation,"X-Nexus-Composition-Revision":self.revision}}})
    }

    pub fn describe(&self) -> Value {
        let signatures: Vec<_> = self.steps.iter().map(|s| s.signature()).collect();
        let mut description = json!({"revision":self.revision,"label":self.label,"steps":self.steps,"signatures":signatures});
        description["organization"] = json!(self.strategy.name);
        if !self.dependencies.is_empty() {
            description["uses"] = json!(self
                .dependencies
                .iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>());
        }
        if !self.branches.is_empty() {
            description["inputs"] = json!(self.inputs);
            description["branches"] = json!(self.outputs());
        }
        description
    }
}

// The authorized adapter has already executed the first step exactly once.
pub struct Computed {
    pub metadata: Value,
    pub summary: Option<Summary>,
}

pub fn compute(reading: Reading, raw: bool) -> Result<Computed, Error> {
    let mut result = json!({"source":reading.source,"scope":reading.scope,"read_at_ms":reading.read_at_ms,"finished":reading.finished});
    if raw {
        result["counts"] = json!(reading.counts);
        return Ok(Computed {
            metadata: result,
            summary: None,
        });
    }
    // All validated non-raw pipelines have exactly one summary node.
    let invalid = (StatusCode::BAD_GATEWAY, "invalid_counts");
    let summary = reading.counts.summarize().ok_or(invalid)?;
    Ok(Computed {
        metadata: result,
        summary: Some(summary),
    })
}

pub fn render(computed: Computed, recipe: Option<&Recipe>) -> Result<Value, Error> {
    let mut result = computed.metadata;
    let invalid = (StatusCode::BAD_GATEWAY, "invalid_counts");
    let Some(summary) = computed.summary else {
        return if recipe.is_none() {
            Ok(result)
        } else {
            Err(invalid)
        };
    };
    if let Some(recipe) = recipe {
        let context = Context {
            summary: &summary,
            recipe,
        };
        match (recipe.strategy.execute)(&context).ok_or(invalid)? {
            Output::Summary => (),
            Output::Text(text) => result["description"] = text.into(),
            Output::Branches(values) => result["branches"] = json!(values),
        }
    }
    result["summary"] = json!(summary);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_must_be_bounded_acyclic_and_typed() {
        let base = json!({"id":"base","label":"base","steps":["read-counts","summarize"]});
        for steps in [
            json!([{"use":"missing"}]),
            json!([{"use":"child"}]),
            json!([{"use":"base","path":"x"}]),
            json!([{"use":"base"},"summarize"]),
            json!(["read-counts",{"use":"base"}]),
        ] {
            let config = json!([base,{"id":"child","label":"child","steps":steps}]);
            assert!(compile(config.to_string().as_bytes()).is_err(), "{config}");
        }
        let mut chain = vec![base];
        for i in 1..=17 {
            let target = if i == 1 {
                "base".to_string()
            } else {
                format!("c{}", i - 1)
            };
            chain.push(json!({"id":format!("c{i}"),"label":"alias","steps":[{"use":target}]}));
        }
        assert!(compile(&serde_json::to_vec(&chain).unwrap()).is_err());
        chain.pop();
        assert!(compile(&serde_json::to_vec(&chain).unwrap()).is_ok());
        chain[0]["steps"] = json!([{"use":"c1"}]);
        assert!(compile(&serde_json::to_vec(&chain).unwrap()).is_err());
    }

    #[test]
    fn reports_compose_only_with_bounded_text_inputs() {
        let mut definitions = vec![
            json!({"id":"base","label":"base","steps":["read-counts","summarize","describe"]}),
        ];
        let report = |id: String, inputs: Vec<String>| json!({"id":id,"label":id,"steps":[{"organize":"report","inputs":inputs}]});
        let valid = |items: &[Value]| compile(&serde_json::to_vec(items).unwrap()).is_ok();
        let mut previous = "base".to_string();
        for level in 1..=9 {
            let id = format!("r{level}");
            definitions.push(report(id.clone(), vec![previous]));
            previous = id;
            assert_eq!(valid(&definitions), level <= 8);
        }
        definitions.truncate(1);
        definitions.push(report("a".into(), vec!["b".into()]));
        definitions.push(report("b".into(), vec!["a".into()]));
        assert!(!valid(&definitions));
        definitions.truncate(1);
        definitions.push(report("a".into(), vec!["base".into()]));
        definitions.push(json!({"id":"j","label":"j","steps":[{"join":["base","a"]}]}));
        assert!(valid(&definitions));
        definitions.push(report("bad".into(), vec!["j".into()]));
        assert!(!valid(&definitions));
        definitions.truncate(1);
        let mut inputs = vec!["base".to_string()];
        for level in 1..=7 {
            let pair = vec![format!("a{level}"), format!("b{level}")];
            for id in &pair {
                definitions.push(report(id.clone(), inputs.clone()));
            }
            inputs = pair;
            assert_eq!(valid(&definitions), level <= 6);
        }
    }

    #[test]
    fn join_requires_distinct_compatible_descriptions() {
        let definitions: Value =
            serde_json::from_slice(include_bytes!("../compositions.json")).unwrap();
        for names in [
            vec!["brief"],
            vec!["brief", "brief"],
            vec!["overview", "brief"],
            vec!["brief", "missing"],
            vec!["brief", "report"],
        ] {
            let mut items = definitions.clone();
            items
                .as_array_mut()
                .unwrap()
                .push(json!({"id":"report","label":"Report","steps":[{"join":names}]}));
            assert!(compile(&serde_json::to_vec(&items).unwrap()).is_err());
        }
    }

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
