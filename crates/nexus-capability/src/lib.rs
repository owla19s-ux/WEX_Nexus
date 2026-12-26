//! Trusted, portable contracts. Resolution here is purely structural.
//! Provider availability, authorization and leases belong to the host.
#![forbid(unsafe_code)]

use nexus_core::{InvalidId, Name, TypeId};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractId {
    pub name: Name,
    pub version: NonZeroU32,
}

impl ContractId {
    pub fn new(name: &str, version: u32) -> Result<Self, InvalidId> {
        Ok(Self {
            name: Name::new(name)?,
            version: NonZeroU32::new(version).ok_or(InvalidId::ZeroVersion)?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeKind {
    Resource,
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Pure,
    Read,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Port {
    pub name: Name,
    pub ty: TypeId,
}

impl Port {
    pub fn new(name: Name, ty: TypeId) -> Self {
        Self { name, ty }
    }
}

/// Permission names are conjunctive requirements, never grants. A pure
/// operation can still require permission to use a protected computation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Contract {
    pub id: ContractId,
    pub inputs: Vec<Port>,
    pub outputs: Vec<Port>,
    pub effect: Effect,
    pub permissions: BTreeSet<Name>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    DuplicateType(TypeId),
    UnknownType(TypeId),
    DuplicateContract(ContractId),
    DuplicatePort(Name),
    NoOutput,
    MissingPermission,
    EffectMismatch,
    ResourceOutput,
}

#[derive(Default)]
pub struct Catalog {
    types: BTreeMap<TypeId, TypeKind>,
    contracts: BTreeMap<ContractId, Contract>,
}

impl Catalog {
    pub fn register_type(&mut self, id: TypeId, kind: TypeKind) -> Result<(), Error> {
        if self.types.contains_key(&id) {
            return Err(Error::DuplicateType(id));
        }
        self.types.insert(id, kind);
        Ok(())
    }

    pub fn kind(&self, id: &TypeId) -> Option<TypeKind> {
        self.types.get(id).copied()
    }

    pub fn get(&self, id: &ContractId) -> Option<&Contract> {
        self.contracts.get(id)
    }

    fn check_ports(&self, ports: &[Port]) -> Result<bool, Error> {
        let mut seen = BTreeSet::new();
        let mut resource = false;
        for port in ports {
            if !seen.insert(&port.name) {
                return Err(Error::DuplicatePort(port.name.clone()));
            }
            resource |= self
                .kind(&port.ty)
                .ok_or_else(|| Error::UnknownType(port.ty.clone()))?
                == TypeKind::Resource;
        }
        Ok(resource)
    }

    /// Resource references must come from explicit workflow inputs in v1.
    /// Nodes cannot mint a new reference that was absent at review.
    pub fn register(&mut self, contract: Contract) -> Result<(), Error> {
        if self.contracts.contains_key(&contract.id) {
            return Err(Error::DuplicateContract(contract.id));
        }
        if contract.outputs.is_empty() {
            return Err(Error::NoOutput);
        }
        let reads = self.check_ports(&contract.inputs)?;
        if self.check_ports(&contract.outputs)? {
            return Err(Error::ResourceOutput);
        }
        if reads != (contract.effect == Effect::Read) {
            return Err(Error::EffectMismatch);
        }
        if reads && contract.permissions.is_empty() {
            return Err(Error::MissingPermission);
        }
        self.contracts.insert(contract.id.clone(), contract);
        Ok(())
    }
}
