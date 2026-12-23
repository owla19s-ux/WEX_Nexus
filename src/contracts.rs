//! HTTP projection of explicitly published, pure transforms over authorized readings.
use crate::{composition, source::Reading, Error, Operation, StatusCode};
use serde_json::{json, Value};
use std::io;
use wex_nexus::{
    capability::{
        catalog::{Catalog, Description, Level},
        Boundary, Contract, Plugin, Selected, Selection,
    },
    runtime::Scope,
};

const BACKUP: &str = "direct";
const DOMAIN: &str = "progress";
const PLUGIN: &str = "population";
const ROUTES: [(Description, Operation); 2] = [
    (
        Description {
            contract: Contract {
                name: "progress.summary",
                version: 1,
            },
            domain: DOMAIN,
            title: "查询整体进度",
            input: "PopulationReading",
            output: "ProgressSummary",
            level: Level::Standard,
        },
        Operation::Progress,
    ),
    (
        Description {
            contract: Contract {
                name: "progress.counts",
                version: 1,
            },
            domain: DOMAIN,
            title: "读取完整计数",
            input: "PopulationReading",
            output: "PopulationCounts",
            level: Level::Advanced,
        },
        Operation::ReadCounts,
    ),
];

pub fn operation(name: &str, version: &str) -> Option<Operation> {
    ROUTES
        .iter()
        .find(|(c, _)| c.contract.name == name && c.contract.version.to_string() == version)
        .map(|(_, op)| *op)
}

fn permitted(selected: &Selected, actions: &[Operation]) -> bool {
    matches!(selected.plugin.as_str(), PLUGIN | BACKUP)
        && ROUTES.iter().any(|(c, op)| {
            c.contract == selected.contract && op.satisfied(|a| actions.contains(&a))
        })
}

// Immutable compute scope. Data provider lifetimes remain in the workspace.
pub struct Api {
    pub revision: String,
    pub primary: bool,
    catalog: Catalog,
    scope: Scope,
}

impl Api {
    pub fn new(primary: bool) -> io::Result<Self> {
        let mut scope = Scope::default();
        if primary {
            scope
                .register(PLUGIN, &[], |_| {
                    let mut plugin = Plugin::default();
                    for (description, op) in ROUTES {
                        plugin
                            .offer(
                                description.contract,
                                Boundary::LocalPure,
                                move |reading: Reading| {
                                    composition::compute(reading, op == Operation::ReadCounts)
                                        .map_err(|_| wex_nexus::capability::Error::Execution)
                                },
                            )
                            .map_err(|_| "invalid transform")?;
                    }
                    Ok(plugin)
                })
                .map_err(|_| io::Error::other("transform registration failed"))?;
            if scope.acquire(PLUGIN).is_none() {
                return Err(io::Error::other("transform startup failed"));
            }
        }
        scope
            .register(BACKUP, &[], |_| {
                let mut plugin = Plugin::default();
                for (description, op) in ROUTES {
                    plugin
                        .offer(
                            description.contract,
                            Boundary::LocalPure,
                            move |reading: Reading| direct(reading, op),
                        )
                        .map_err(|_| "invalid direct transform")?;
                }
                Ok(plugin)
            })
            .map_err(|_| io::Error::other("backup registration failed"))?;
        if scope.acquire(BACKUP).is_none() {
            return Err(io::Error::other("backup startup failed"));
        }
        let mut catalog = Catalog::default();
        for (description, _) in ROUTES {
            catalog
                .publish::<Reading, composition::Computed>(
                    description,
                    Selection::Priority(vec![PLUGIN.into(), BACKUP.into()]),
                )
                .map_err(|_| io::Error::other("contract publication failed"))?;
        }
        Ok(Self {
            revision: crate::revision()?,
            primary,
            catalog,
            scope,
        })
    }

    pub fn discover(
        &self,
        run: &str,
        generation: &str,
        actions: &[Operation],
        advanced: bool,
    ) -> Vec<Value> {
        self.catalog
            .discover(&self.scope, &|s| permitted(s, actions), DOMAIN, advanced)
            .into_iter()
            .map(|description| {
                let c = description.contract;
                let op = ROUTES.iter().find(|(key, _)| key.contract == c).unwrap().1;
                let sets=crate::permission_sets(&crate::Rights::from([op]),actions);
                json!({"description":description,"permission":op,"permission_sets":sets,"effect":"read-only",
                "request":{"method":"GET","path":format!("/invoke/{}/{}/{}",c.name,c.version,run),
                           "headers":{"X-Nexus-Generation":generation}}})
            })
            .collect()
    }

    pub fn invoke(
        &self,
        op: Operation,
        actions: &[Operation],
        reading: Reading,
        recipe: Option<&composition::Recipe>,
    ) -> Result<Value, Error> {
        let deny = (StatusCode::FORBIDDEN, "denied");
        let contract = ROUTES
            .iter()
            .find(|(_, operation)| *operation == op)
            .ok_or(deny)?
            .0
            .contract;
        let permit = |s: &Selected| permitted(s, actions);
        let bound = self
            .catalog
            .bind::<Reading, composition::Computed>(contract, &self.scope, &permit)
            .map_err(|_| deny)?;
        let computed = bound
            .call(&self.scope, &permit, reading)
            .map_err(|_| (StatusCode::BAD_GATEWAY, "invalid_counts"))?;
        composition::render(computed, recipe)
    }
}

// The fallback consumes the same authorized reading without using the recipe engine.
fn direct(
    r: Reading,
    op: Operation,
) -> Result<composition::Computed, wex_nexus::capability::Error> {
    let mut value = json!({
        "source": r.source, "scope": r.scope,
        "read_at_ms": r.read_at_ms, "finished": r.finished
    });
    let summary = if op == Operation::ReadCounts {
        value["counts"] = json!(r.counts);
        None
    } else {
        let summary = r
            .counts
            .summarize()
            .ok_or(wex_nexus::capability::Error::Execution)?;
        Some(summary)
    };
    Ok(composition::Computed {
        metadata: value,
        summary,
    })
}

#[test]
fn compute_priority_preserves_operation_permissions() {
    for (primary, expected) in [(true, PLUGIN), (false, BACKUP)] {
        let api = Api::new(primary).unwrap();
        for (description, op) in ROUTES {
            let bind = |actions: &[Operation]| {
                api.catalog.bind::<Reading, composition::Computed>(
                    description.contract,
                    &api.scope,
                    &|s| permitted(s, actions),
                )
            };
            assert!(bind(&[]).is_err());
            let binding = bind(&[op, Operation::ReadCounts]).unwrap();
            assert_eq!(binding.selected().next().unwrap().plugin, expected);
        }
    }
}
