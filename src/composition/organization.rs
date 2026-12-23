//! Trusted in-process strategies. Inputs have already been authorized by the core.
use super::{Recipe, Step};
use crate::progress::Summary;
use std::{collections::BTreeMap, io};

#[derive(Clone, Copy)]
pub(super) enum Inputs {
    Pipeline,
    Descriptions { min: usize, ordered: bool },
}

pub(super) enum Output {
    Summary,
    Text(String),
    Branches(BTreeMap<String, String>),
}

pub(super) struct Context<'a> {
    pub summary: &'a Summary,
    pub recipe: &'a Recipe,
}

impl Context<'_> {
    pub fn render(&self, step: Step) -> Option<String> {
        match step {
            Step::Describe => Some(self.summary.describe()),
            Step::Exceptions => Some(self.summary.exceptions()),
            _ => None,
        }
    }

    pub fn branch(&self, id: &str) -> Option<String> {
        let recipe = self.recipe.branches.get(id)?;
        match (recipe.strategy.execute)(&Context {
            summary: self.summary,
            recipe,
        })? {
            Output::Text(text) => Some(text),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Strategy {
    pub name: &'static str,
    pub inputs: Inputs,
    pub produces_text: bool,
    pub execute: fn(&Context<'_>) -> Option<Output>,
}

#[derive(Default)]
pub(super) struct Registry(BTreeMap<&'static str, Strategy>);

impl Registry {
    pub fn register(&mut self, strategy: Strategy) -> io::Result<()> {
        if strategy.name.is_empty() || self.0.contains_key(strategy.name) {
            return Err(io::Error::other("invalid or duplicate organization"));
        }
        self.0.insert(strategy.name, strategy);
        Ok(())
    }

    pub fn get(&self, name: &str) -> io::Result<Strategy> {
        self.0
            .get(name)
            .copied()
            .ok_or_else(|| io::Error::other("unknown organization"))
    }

    pub fn builtins() -> io::Result<Self> {
        let mut registry = Self::default();
        registry.register(Strategy {
            name: "linear",
            produces_text: false,
            inputs: Inputs::Pipeline,
            execute: linear,
        })?;
        registry.register(Strategy {
            name: "join",
            produces_text: false,
            inputs: Inputs::Descriptions {
                min: 2,
                ordered: false,
            },
            execute: join,
        })?;
        registry.register(Strategy {
            name: "report",
            produces_text: true,
            inputs: Inputs::Descriptions {
                min: 1,
                ordered: true,
            },
            execute: report,
        })?;
        Ok(registry)
    }
}

fn linear(ctx: &Context<'_>) -> Option<Output> {
    match ctx.recipe.steps.get(2) {
        None => Some(Output::Summary),
        Some(step) => Some(Output::Text(ctx.render(*step)?)),
    }
}

fn join(ctx: &Context<'_>) -> Option<Output> {
    let mut values = BTreeMap::new();
    for id in &ctx.recipe.inputs {
        values.insert(id.clone(), ctx.branch(id)?);
    }
    Some(Output::Branches(values))
}

fn report(ctx: &Context<'_>) -> Option<Output> {
    let mut lines = Vec::new();
    for id in &ctx.recipe.inputs {
        lines.push(format!(
            "{}：{}",
            ctx.recipe.branches[id].label,
            ctx.branch(id)?
        ));
    }
    Some(Output::Text(lines.join("\n")))
}

#[test]
fn new_strategy_runs_without_a_dispatch_case() {
    use crate::{
        composition::{compile_with, compute, render},
        progress::Counts,
        source::{Reading, Scope},
    };
    let mut registry = Registry::builtins().unwrap();
    let config = br#"[
        {"id":"single","label":"single","steps":["read-counts","summarize","describe"]},
        {"id":"pick","label":"pick","steps":[{"organize":"first","inputs":["single"]}]}
    ]"#;
    assert!(compile_with(config, &registry).is_err());
    let first = Strategy {
        name: "first",
        produces_text: true,
        inputs: Inputs::Descriptions {
            min: 1,
            ordered: true,
        },
        execute: |ctx| {
            Some(Output::Text(format!(
                "first {}",
                ctx.branch(ctx.recipe.inputs.first()?)?
            )))
        },
    };
    registry.register(first).unwrap();
    assert!(registry.register(first).is_err());
    let catalog = compile_with(config, &registry).unwrap();
    let recipe = &catalog["pick"];
    let computed = compute(
        Reading {
            source: "test".into(),
            scope: Scope::Whole,
            read_at_ms: 1,
            finished: None,
            counts: Counts {
                total: 2,
                completed: 1,
                failed: 0,
                interrupted: 0,
            },
        },
        false,
    )
    .unwrap();
    let result = render(computed, Some(recipe)).unwrap();
    assert!(result["description"]
        .as_str()
        .unwrap()
        .starts_with("first "));
    assert_eq!(recipe.describe()["organization"], "first");
}
