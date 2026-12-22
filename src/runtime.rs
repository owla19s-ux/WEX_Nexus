//! Process-local services. Mutations are serialized by the scope owner.
use std::{
    any::Any,
    collections::BTreeMap,
    sync::{Arc, Weak},
};

type Value = Box<dyn Any + Send + Sync>;
type Factory = Box<dyn Fn(&Bindings) -> Result<Value, String> + Send + Sync>;

#[derive(Debug, PartialEq)]
pub enum Error {
    Duplicate,
    Missing,
    Cycle,
    Invalid,
}

#[derive(Debug, PartialEq)]
pub enum State {
    Waiting(Vec<String>),
    Ready,
    Failed(String),
}

struct Instance {
    // Field order matters: a service's Drop runs while its providers still live.
    value: Value,
    dependencies: Bindings,
}

#[derive(Clone)]
pub struct Lease(Arc<Instance>);

impl Lease {
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.value.downcast_ref()
    }
    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub struct Bindings(BTreeMap<String, Lease>);

impl Bindings {
    pub fn get<T: Any>(&self, name: &str) -> Result<&T, String> {
        self.0
            .get(name)
            .and_then(Lease::get)
            .ok_or_else(|| format!("missing or incompatible dependency: {name}"))
    }
}

struct Failure {
    reason: String,
    // Remember identity without keeping obsolete provider resources alive.
    providers: BTreeMap<String, Weak<Instance>>,
}

struct Entry {
    needs: Vec<String>,
    start: Factory,
    active: Option<Lease>,
    failure: Option<Failure>,
}

#[derive(Default)]
pub struct Scope {
    entries: BTreeMap<String, Entry>,
    order: Vec<String>,
}

impl Scope {
    /// Registered services in provider-first order, including inactive entries.
    pub fn services(&self) -> impl Iterator<Item = (&str, &[String], State)> {
        self.order.iter().map(|name| {
            (
                name.as_str(),
                self.entries[name].needs.as_slice(),
                self.state(name).expect("registered service"),
            )
        })
    }

    pub fn state(&self, name: &str) -> Option<State> {
        let e = self.entries.get(name)?;
        Some(if let Some(failure) = &e.failure {
            State::Failed(failure.reason.clone())
        } else if e.active.is_some() {
            State::Ready
        } else {
            State::Waiting(
                e.needs
                    .iter()
                    .filter(|n| self.acquire(n).is_none())
                    .cloned()
                    .collect(),
            )
        })
    }

    pub fn acquire(&self, name: &str) -> Option<Lease> {
        self.entries.get(name)?.active.clone()
    }

    pub fn current(&self, name: &str, lease: &Lease) -> bool {
        self.acquire(name).is_some_and(|active| active.same(lease))
    }

    pub fn register<T, F>(&mut self, name: &str, needs: &[&str], start: F) -> Result<(), Error>
    where
        T: Any + Send + Sync,
        F: Fn(&Bindings) -> Result<T, String> + Send + Sync + 'static,
    {
        if self.entries.contains_key(name) {
            return Err(Error::Duplicate);
        }
        if name.is_empty()
            || needs
                .iter()
                .enumerate()
                .any(|(i, n)| n.is_empty() || needs[..i].contains(n))
        {
            return Err(Error::Invalid);
        }
        self.entries.insert(
            name.into(),
            Entry {
                needs: needs.iter().map(|s| s.to_string()).collect(),
                start: Box::new(move |deps| start(deps).map(|v| Box::new(v) as Value)),
                active: None,
                failure: None,
            },
        );
        // Missing providers are external to this sort until registered.
        let mut order = Vec::new();
        while order.len() < self.entries.len() {
            let next = self.entries.iter().find(|(key, e)| {
                !order.contains(*key)
                    && e.needs
                        .iter()
                        .all(|n| !self.entries.contains_key(n) || order.contains(n))
            });
            let Some((key, _)) = next else {
                self.entries.remove(name);
                return Err(Error::Cycle);
            };
            order.push(key.clone());
        }
        self.order = order;
        self.reconcile();
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> Result<(), Error> {
        let entry = self.entries.remove(name).ok_or(Error::Missing)?;
        self.order.retain(|n| n != name);
        drop(entry);
        self.reconcile();
        Ok(())
    }

    pub fn retry(&mut self, name: &str) -> Result<(), Error> {
        let entry = self.entries.get_mut(name).ok_or(Error::Missing)?;
        if entry.failure.take().is_none() {
            return Err(Error::Invalid);
        }
        self.reconcile();
        Ok(())
    }

    /// Validate and construct a replacement before publishing it. Failed
    /// candidates leave the current provider and all consumers untouched.
    pub fn update<T, F>(&mut self, name: &str, start: F) -> Result<(), String>
    where
        T: Any + Send + Sync,
        F: Fn(&Bindings) -> Result<T, String> + Send + Sync + 'static,
    {
        self.replace(name, start, false)
    }

    /// Prepare the entire active dependent chain before publishing configuration.
    /// Factories must allow temporary coexistence and release candidates on Drop.
    /// Previously inactive consumers still follow normal recovery after commit.
    pub fn update_checked<T, F>(&mut self, name: &str, start: F) -> Result<(), String>
    where
        T: Any + Send + Sync,
        F: Fn(&Bindings) -> Result<T, String> + Send + Sync + 'static,
    {
        self.replace(name, start, true)
    }

    fn replace<T, F>(&mut self, name: &str, start: F, checked: bool) -> Result<(), String>
    where
        T: Any + Send + Sync,
        F: Fn(&Bindings) -> Result<T, String> + Send + Sync + 'static,
    {
        let entry = self.entries.get(name).ok_or("unknown service")?;
        let old = entry.active.as_ref().ok_or("inactive service")?;
        if !old.0.value.is::<T>() {
            return Err("incompatible service type".into());
        }
        let dependencies = Bindings(old.0.dependencies.0.clone());
        let value = Box::new(start(&dependencies)?);
        let candidate = Lease(Arc::new(Instance {
            value,
            dependencies,
        }));
        let mut staged = BTreeMap::from([(name.to_owned(), candidate)]);
        if checked {
            for key in &self.order {
                let consumer = &self.entries[key];
                if consumer.active.is_none()
                    || !consumer.needs.iter().any(|n| staged.contains_key(n))
                {
                    continue;
                }
                let bindings = consumer
                    .needs
                    .iter()
                    .map(|n| {
                        let lease = staged
                            .get(n)
                            .cloned()
                            .or_else(|| self.acquire(n))
                            .ok_or("inactive dependency")?;
                        Ok::<_, String>((n.clone(), lease))
                    })
                    .collect::<Result<_, _>>()?;
                let dependencies = Bindings(bindings);
                let value = (consumer.start)(&dependencies)?;
                staged.insert(
                    key.clone(),
                    Lease(Arc::new(Instance {
                        value,
                        dependencies,
                    })),
                );
            }
        }
        self.entries.get_mut(name).unwrap().start =
            Box::new(move |deps| start(deps).map(|v| Box::new(v) as Value));
        for (key, lease) in staged {
            self.entries.get_mut(&key).unwrap().active = Some(lease);
        }
        self.reconcile();
        Ok(())
    }

    fn reconcile(&mut self) {
        for name in &self.order {
            let entry = &self.entries[name];
            let bindings = entry
                .needs
                .iter()
                .map(|n| self.acquire(n).map(|v| (n.clone(), v)))
                .collect::<Option<BTreeMap<_, _>>>();
            let entry = self.entries.get_mut(name).unwrap();
            let Some(map) = bindings else {
                entry.active = None;
                entry.failure = None;
                continue;
            };
            if entry.failure.as_ref().is_some_and(|failure| {
                map.iter()
                    .all(|(name, lease)| failure.providers[name].ptr_eq(&Arc::downgrade(&lease.0)))
            }) {
                continue;
            }
            entry.failure = None;
            if entry
                .active
                .as_ref()
                .is_some_and(|old| map.iter().all(|(n, v)| old.0.dependencies.0[n].same(v)))
            {
                continue;
            }
            entry.active = None;
            let dependencies = Bindings(map);
            match (entry.start)(&dependencies) {
                Ok(value) => {
                    entry.active = Some(Lease(Arc::new(Instance {
                        value,
                        dependencies,
                    })))
                }
                Err(reason) => {
                    entry.failure = Some(Failure {
                        reason,
                        providers: dependencies
                            .0
                            .iter()
                            .map(|(name, lease)| (name.clone(), Arc::downgrade(&lease.0)))
                            .collect(),
                    })
                }
            }
        }
    }
}
