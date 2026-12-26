//! Portable workflow definitions. Deserialization establishes syntax only.
//! Array declarations preserve duplicate names for semantic validation.
#![forbid(unsafe_code)]

use nexus_capability::{ContractId, Port};
use nexus_core::Name;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub format: Format,
    pub id: Name,
    pub revision: Name,
    pub inputs: Vec<Port>,
    pub nodes: Vec<Node>,
    pub outputs: Vec<Export>,
}

/// Each occurrence is distinct, even if it invokes the same contract with
/// identical inputs. Only explicit references share the output of a node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: Name,
    pub contract: ContractId,
    pub inputs: Vec<Binding>,
    /// Additional ordering constraints. These do not carry a value.
    pub after: Vec<Name>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub port: Name,
    pub from: Source,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Source {
    Input { input: Name },
    Output(Outlet),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outlet {
    pub node: Name,
    pub port: Name,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Export {
    pub name: Name,
    pub from: Outlet,
}

mod compiler;
pub use compiler::{compile, Error, Plan, PlannedOutput, Step, MAX_LINKS, MAX_NODES};
