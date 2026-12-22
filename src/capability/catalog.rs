//! Explicit public surface over typed plans. Discovery never invokes a handler.
use super::{Binding, Contract, Error, Permit, Plan};
use crate::runtime::Scope;
use serde::Serialize;
use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Standard,
    Advanced,
}

/// Human-readable contract metadata, not executable code or an authorization grant.
#[derive(Clone, Copy, Serialize)]
pub struct Description {
    pub contract: Contract,
    pub domain: &'static str,
    pub title: &'static str,
    pub input: &'static str,
    pub output: &'static str,
    pub level: Level,
}

trait Published: Send + Sync {
    fn available(&self, scope: &Scope, permit: &Permit<'_>) -> bool;
    fn typed(&self) -> &dyn Any;
}

impl<I: 'static, O: 'static> Published for Plan<I, O> {
    fn available(&self, scope: &Scope, permit: &Permit<'_>) -> bool {
        self.resolve(scope, permit).is_ok()
    }
    fn typed(&self) -> &dyn Any {
        self
    }
}

#[derive(Default)]
pub struct Catalog(BTreeMap<Contract, (Description, Box<dyn Published>)>);

impl Catalog {
    /// Publish only an explicit contract. The root and every nested provider
    /// must pass the same resolver checks as a direct invocation.
    pub fn publish<I: 'static, O: 'static>(
        &mut self,
        description: Description,
        selection: super::Selection,
    ) -> Result<(), Error> {
        let contract = description.contract;
        if [
            description.domain,
            description.title,
            description.input,
            description.output,
            contract.name,
        ]
        .iter()
        .any(|s| s.trim().is_empty())
        {
            return Err(Error::Invalid);
        }
        if self.0.contains_key(&contract) {
            return Err(Error::Duplicate);
        }
        let plan = Plan::<I, O>::require(contract, selection)?;
        self.0.insert(contract, (description, Box::new(plan)));
        Ok(())
    }

    fn visible<'a>(
        &'a self,
        scope: &'a Scope,
        permit: &'a Permit<'a>,
        domain: Option<&'a str>,
        advanced: bool,
    ) -> impl Iterator<Item = Description> + 'a {
        self.0.values().filter_map(move |(d, plan)| {
            if (!advanced && d.level == Level::Advanced)
                || domain.is_some_and(|name| name != d.domain)
            {
                return None;
            }
            plan.available(scope, permit).then_some(*d)
        })
    }

    pub fn domains(
        &self,
        scope: &Scope,
        permit: &Permit<'_>,
        advanced: bool,
    ) -> BTreeSet<&'static str> {
        self.visible(scope, permit, None, advanced)
            .map(|d| d.domain)
            .collect()
    }

    pub fn discover(
        &self,
        scope: &Scope,
        permit: &Permit<'_>,
        domain: &str,
        advanced: bool,
    ) -> Vec<Description> {
        self.visible(scope, permit, Some(domain), advanced)
            .collect()
    }

    /// Resolve again at use time. A discovery result conveys no authority.
    pub fn bind<I: 'static, O: 'static>(
        &self,
        contract: Contract,
        scope: &Scope,
        permit: &Permit<'_>,
    ) -> Result<Binding<I, O>, Error> {
        let (_, plan) = self.0.get(&contract).ok_or(Error::Denied)?;
        plan.typed()
            .downcast_ref::<Plan<I, O>>()
            .ok_or(Error::Invalid)?
            .resolve(scope, permit)
    }
}
