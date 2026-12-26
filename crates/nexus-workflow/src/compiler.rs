use crate::{Outlet, Source, Workflow};
use nexus_capability::{Catalog, Contract, ContractId, TypeKind};
use nexus_core::{Name, TypeId};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_NODES: usize = 128;
/// Combined budget for declared inputs, node bindings, order edges and exports.
pub const MAX_LINKS: usize = 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Limit,
    NoOutput,
    DuplicateNode(Name),
    DuplicateInput(Name),
    DuplicateExport(Name),
    DuplicateOrder(Name, Name),
    UnknownContract(ContractId),
    UnknownType(TypeId),
    UnknownNode(Name),
    UnknownInput(Name),
    UnknownOutput(Name, Name),
    UnknownPort(Name, Name),
    MissingPort(Name, Name),
    DuplicatePort(Name, Name),
    TypeMismatch(Name, Name),
    UnusedInput(Name),
    UnusedNode(Name),
    Cycle,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Step<'a> {
    pub id: Name,
    pub contract: &'a Contract,
    pub inputs: BTreeMap<Name, Source>,
    pub after: BTreeSet<Name>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PlannedOutput {
    pub from: Outlet,
    pub ty: TypeId,
}

/// A checked logical plan borrows the exact catalog declarations. It contains
/// neither provider handles nor an authorization decision.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan<'a> {
    id: Name,
    revision: Name,
    inputs: BTreeMap<Name, (TypeId, TypeKind)>,
    steps: Vec<Step<'a>>,
    outputs: BTreeMap<Name, PlannedOutput>,
}

impl<'a> Plan<'a> {
    pub fn id(&self) -> &Name {
        &self.id
    }
    pub fn revision(&self) -> &Name {
        &self.revision
    }
    pub fn inputs(&self) -> &BTreeMap<Name, (TypeId, TypeKind)> {
        &self.inputs
    }
    pub fn steps(&self) -> &[Step<'a>] {
        &self.steps
    }
    pub fn outputs(&self) -> &BTreeMap<Name, PlannedOutput> {
        &self.outputs
    }
}

fn output_type<'a>(
    nodes: &BTreeMap<Name, &'a Contract>,
    from: &Outlet,
) -> Result<&'a TypeId, Error> {
    let contract = nodes
        .get(&from.node)
        .ok_or_else(|| Error::UnknownNode(from.node.clone()))?;
    contract
        .outputs
        .iter()
        .find(|p| p.name == from.port)
        .map(|p| &p.ty)
        .ok_or_else(|| Error::UnknownOutput(from.node.clone(), from.port.clone()))
}

fn check_size(graph: &Workflow) -> Result<(), Error> {
    if graph.nodes.len() > MAX_NODES {
        return Err(Error::Limit);
    }
    let mut budget = MAX_LINKS;
    for size in [graph.inputs.len(), graph.outputs.len()].into_iter().chain(
        graph
            .nodes
            .iter()
            .flat_map(|n| [n.inputs.len(), n.after.len()]),
    ) {
        budget = budget.checked_sub(size).ok_or(Error::Limit)?;
    }
    if graph.outputs.is_empty() {
        return Err(Error::NoOutput);
    }
    Ok(())
}

/// No provider is contacted. Resolve all node contracts before checking edges
/// so forward references are independent of the order of declarations.
pub fn compile<'a>(graph: &Workflow, catalog: &'a Catalog) -> Result<Plan<'a>, Error> {
    check_size(graph)?;
    let mut inputs = BTreeMap::new();
    for port in &graph.inputs {
        let kind = catalog
            .kind(&port.ty)
            .ok_or_else(|| Error::UnknownType(port.ty.clone()))?;
        if inputs
            .insert(port.name.clone(), (port.ty.clone(), kind))
            .is_some()
        {
            return Err(Error::DuplicateInput(port.name.clone()));
        }
    }
    let mut contracts = BTreeMap::new();
    for node in &graph.nodes {
        let contract = catalog
            .get(&node.contract)
            .ok_or_else(|| Error::UnknownContract(node.contract.clone()))?;
        if contracts.insert(node.id.clone(), contract).is_some() {
            return Err(Error::DuplicateNode(node.id.clone()));
        }
    }
    let mut used_inputs = BTreeSet::new();
    let mut steps = BTreeMap::new();
    for node in &graph.nodes {
        let id = &node.id;
        let contract = contracts[id];
        let mut bindings = BTreeMap::new();
        for binding in &node.inputs {
            let name = &binding.port;
            let port = contract
                .inputs
                .iter()
                .find(|p| p.name == *name)
                .ok_or_else(|| Error::UnknownPort(id.clone(), name.clone()))?;
            if bindings
                .insert(name.clone(), binding.from.clone())
                .is_some()
            {
                return Err(Error::DuplicatePort(id.clone(), name.clone()));
            }
            let actual = match &binding.from {
                Source::Input { input } => {
                    used_inputs.insert(input);
                    &inputs
                        .get(input)
                        .ok_or_else(|| Error::UnknownInput(input.clone()))?
                        .0
                }
                Source::Output(from) => output_type(&contracts, from)?,
            };
            if *actual != port.ty {
                return Err(Error::TypeMismatch(id.clone(), name.clone()));
            }
        }
        for port in &contract.inputs {
            if !bindings.contains_key(&port.name) {
                return Err(Error::MissingPort(id.clone(), port.name.clone()));
            }
        }
        let mut after = BTreeSet::new();
        for predecessor in &node.after {
            if !contracts.contains_key(predecessor) {
                return Err(Error::UnknownNode(predecessor.clone()));
            }
            if !after.insert(predecessor.clone()) {
                return Err(Error::DuplicateOrder(id.clone(), predecessor.clone()));
            }
        }
        steps.insert(
            id.clone(),
            Step {
                id: id.clone(),
                contract,
                inputs: bindings,
                after,
            },
        );
    }
    let mut outputs = BTreeMap::new();
    for export in &graph.outputs {
        let ty = output_type(&contracts, &export.from)?.clone();
        let output = PlannedOutput {
            from: export.from.clone(),
            ty,
        };
        if outputs.insert(export.name.clone(), output).is_some() {
            return Err(Error::DuplicateExport(export.name.clone()));
        }
    }
    let steps = ordered(steps, &outputs)?;
    if let Some(unused) = inputs.keys().find(|k| !used_inputs.contains(k)) {
        return Err(Error::UnusedInput(unused.clone()));
    }
    Ok(Plan {
        id: graph.id.clone(),
        revision: graph.revision.clone(),
        inputs,
        steps,
        outputs,
    })
}

// Kahn's algorithm with a stable name tie-break. A producer connected to
// multiple ports or also named in "after" counts as one predecessor.
fn ordered<'a>(
    mut nodes: BTreeMap<Name, Step<'a>>,
    outputs: &BTreeMap<Name, PlannedOutput>,
) -> Result<Vec<Step<'a>>, Error> {
    let mut counts = BTreeMap::new();
    let mut children: BTreeMap<Name, BTreeSet<Name>> = BTreeMap::new();
    let mut ready = BTreeSet::new();
    for (id, step) in &nodes {
        let producers = step.inputs.values().filter_map(|s| match s {
            Source::Output(out) => Some(&out.node),
            Source::Input { .. } => None,
        });
        let mut count = 0;
        for parent in step.after.iter().chain(producers) {
            if children
                .entry(parent.clone())
                .or_default()
                .insert(id.clone())
            {
                count += 1;
            }
        }
        if count == 0 {
            ready.insert(id.clone());
        }
        counts.insert(id.clone(), count);
    }
    let mut result = Vec::with_capacity(nodes.len());
    while let Some(id) = ready.pop_first() {
        result.push(nodes.remove(&id).expect("ready node indexed once"));
        for child in children.get(&id).into_iter().flatten() {
            let count = counts.get_mut(child).expect("indexed successor");
            *count -= 1;
            if *count == 0 {
                ready.insert(child.clone());
            }
        }
    }
    if !nodes.is_empty() {
        return Err(Error::Cycle);
    }
    // In a DAG every node leads to a sink. Require each sink to contribute
    // an export so unrelated reads cannot be silently appended.
    let sinks: BTreeSet<_> = outputs.values().map(|o| &o.from.node).collect();
    for step in &result {
        if !children.contains_key(&step.id) && !sinks.contains(&step.id) {
            return Err(Error::UnusedNode(step.id.clone()));
        }
    }
    Ok(result)
}
