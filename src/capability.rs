//! Typed, request-local resolution over the existing service lifecycle.
pub mod catalog;
use crate::runtime::{Lease, Scope};
use std::{any::Any, collections::BTreeMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Ord, PartialOrd, serde::Serialize)]
pub struct Contract {
    pub name: &'static str,
    pub version: u32,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Boundary {
    LocalPure,
    External,
    Stateful,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Duplicate,
    Denied,
    Waiting(Contract),
    Stale,
    Execution,
    Cycle,
    Limit,
}

type Handler<I, O> = Arc<dyn Fn(I) -> Result<O, Error> + Send + Sync>;
struct Offer {
    boundary: Boundary,
    handler: Box<dyn Any + Send + Sync>,
}

#[derive(Default)]
pub struct Plugin(BTreeMap<Contract, Offer>);

impl Plugin {
    pub fn offer_plan<I: 'static, O: 'static>(
        &mut self,
        contract: Contract,
        plan: Plan<I, O>,
    ) -> Result<(), Error> {
        if contract.name.is_empty() {
            return Err(Error::Invalid);
        }
        if self.0.contains_key(&contract) {
            return Err(Error::Duplicate);
        }
        self.0.insert(
            contract,
            Offer {
                boundary: Boundary::LocalPure,
                handler: Box::new(plan),
            },
        );
        Ok(())
    }

    pub fn offer<I: 'static, O: 'static>(
        &mut self,
        contract: Contract,
        boundary: Boundary,
        f: impl Fn(I) -> Result<O, Error> + Send + Sync + 'static,
    ) -> Result<(), Error> {
        if contract.name.is_empty() {
            return Err(Error::Invalid);
        }
        if self.0.contains_key(&contract) {
            return Err(Error::Duplicate);
        }
        let handler: Handler<I, O> = Arc::new(f);
        self.0.insert(
            contract,
            Offer {
                boundary,
                handler: Box::new(handler),
            },
        );
        Ok(())
    }
}

pub enum Selection {
    Fixed(String),
    Priority(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selected {
    pub plugin: String,
    pub contract: Contract,
}

pub type Permit<'a> = dyn Fn(&Selected) -> bool + 'a;
struct Search {
    path: Vec<Selected>,
    remaining: usize,
}
type Resolve<I, O> =
    dyn Fn(&Scope, &Permit<'_>, &mut Search) -> Result<Binding<I, O>, Error> + Send + Sync;
pub struct Plan<I, O>(Arc<Resolve<I, O>>);

impl<I, O> Clone for Plan<I, O> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

pub struct Binding<I, O> {
    nodes: Vec<(Selected, Lease)>,
    execute: Handler<I, O>,
}

impl<I: 'static, O: 'static> Plan<I, O> {
    pub fn require(contract: Contract, selection: Selection) -> Result<Self, Error> {
        let names = match selection {
            Selection::Fixed(name) => vec![name],
            Selection::Priority(names) => names,
        };
        if contract.name.is_empty()
            || names.is_empty()
            || names
                .iter()
                .enumerate()
                .any(|(i, n)| n.is_empty() || names[..i].contains(n))
        {
            return Err(Error::Invalid);
        }
        Ok(Self(Arc::new(move |scope, permit, search| {
            let mut unavailable = Error::Denied;
            for name in &names {
                search.remaining = search.remaining.checked_sub(1).ok_or(Error::Limit)?;
                let selected = Selected {
                    plugin: name.clone(),
                    contract,
                };
                if !permit(&selected) {
                    continue;
                }
                if unavailable == Error::Denied {
                    unavailable = Error::Waiting(contract);
                }
                if search.path.contains(&selected) {
                    unavailable = Error::Cycle;
                    continue;
                }
                let Some(lease) = scope.acquire(name) else {
                    continue;
                };
                let Some(offer) = lease.get::<Plugin>().and_then(|p| p.0.get(&contract)) else {
                    continue;
                };
                if offer.boundary != Boundary::LocalPure {
                    continue;
                }
                if let Some(plan) = offer.handler.downcast_ref::<Plan<I, O>>() {
                    if search.path.len() >= 16 {
                        return Err(Error::Limit);
                    }
                    search.path.push(selected.clone());
                    let result = (plan.0)(scope, permit, search);
                    search.path.pop();
                    match result {
                        Ok(mut bound) => {
                            bound.nodes.insert(0, (selected, lease));
                            return Ok(bound);
                        }
                        Err(Error::Limit) => return Err(Error::Limit),
                        Err(e) => {
                            unavailable = e;
                            continue;
                        }
                    }
                }
                let Some(handler) = offer.handler.downcast_ref::<Handler<I, O>>() else {
                    continue;
                };
                return Ok(Binding {
                    execute: handler.clone(),
                    nodes: vec![(selected, lease)],
                });
            }
            Err(unavailable)
        })))
    }

    /// Resolve both sides before either handler can run.
    pub fn then<T: 'static>(self, next: Plan<O, T>) -> Plan<I, T> {
        Plan(Arc::new(move |scope, permit, search| {
            let mut first = (self.0)(scope, permit, search)?;
            let second = (next.0)(scope, permit, search)?;
            first.nodes.extend(second.nodes);
            Ok(Binding {
                nodes: first.nodes,
                execute: Arc::new(move |input| (second.execute)((first.execute)(input)?)),
            })
        }))
    }

    pub fn resolve(&self, scope: &Scope, permit: &Permit<'_>) -> Result<Binding<I, O>, Error> {
        (self.0)(
            scope,
            permit,
            &mut Search {
                path: vec![],
                remaining: 256,
            },
        )
    }
}

impl<I, O> Binding<I, O> {
    pub fn selected(&self) -> impl Iterator<Item = &Selected> {
        self.nodes.iter().map(|(s, _)| s)
    }

    pub fn validate(&self, scope: &Scope, permit: &Permit<'_>) -> Result<(), Error> {
        for (selected, lease) in &self.nodes {
            if !permit(selected) {
                return Err(Error::Denied);
            }
            if !scope.current(&selected.plugin, lease) {
                return Err(Error::Stale);
            }
        }
        Ok(())
    }

    pub fn call(&self, scope: &Scope, permit: &Permit<'_>, input: I) -> Result<O, Error> {
        self.validate(scope, permit)?;
        let result = (self.execute)(input);
        self.validate(scope, permit)?;
        result
    }
}
