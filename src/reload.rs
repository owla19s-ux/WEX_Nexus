//! A single local writer owns the history of published recipe IDs.
use crate::{
    composition::{compile, Catalog, Step},
    workspace::Runtime,
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Disabled,
    Healthy,
    Rejected,
    Stopped,
}

pub struct Watcher {
    path: PathBuf,
    previous: Vec<u8>,
    known: BTreeMap<String, Vec<Step>>,
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    if !path.metadata()?.is_file() {
        return Err(io::Error::other("expected regular composition file"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("watched composition file exceeds 1 MiB"));
    }
    Ok(bytes)
}

pub fn load(
    path: Option<PathBuf>,
    flag: Option<OsString>,
) -> io::Result<(Catalog, Option<Watcher>)> {
    let Some(flag) = flag else {
        let catalog = match path {
            Some(path) => compile(&std::fs::read(path)?)?,
            None => compile(include_bytes!("../compositions.json"))?,
        };
        return Ok((catalog, None));
    };
    let invalid = || io::Error::other("set NEXUS_RELOAD_COMPOSITIONS=1 with NEXUS_COMPOSITIONS");
    if flag != "1" {
        return Err(invalid());
    }
    let path = path.ok_or_else(invalid)?;
    let previous = read(&path)?;
    let catalog = compile(&previous)?;
    let known = catalog
        .iter()
        .map(|(id, r)| (id.clone(), r.steps.clone()))
        .collect();
    Ok((
        catalog,
        Some(Watcher {
            path,
            previous,
            known,
        }),
    ))
}

impl Watcher {
    fn apply(&mut self, runtime: &Runtime, bytes: Vec<u8>) -> io::Result<bool> {
        if bytes == self.previous {
            return Ok(false);
        }
        let catalog = compile(&bytes)?;
        let mut added = Vec::new();
        for (id, r) in &catalog {
            match self.known.get(id) {
                Some(steps) if steps != &r.steps => {
                    return Err(io::Error::other(
                        "changed steps require a new composition id",
                    ))
                }
                None => added.push((id.clone(), r.steps.clone())),
                _ => {}
            }
        }
        let changed = runtime
            .publish(catalog)
            .map_err(|_| io::Error::other("workspace unavailable"))?;
        self.known.extend(added);
        self.previous = bytes;
        Ok(changed)
    }

    pub async fn run(mut self, runtime: Arc<Runtime>, health: tokio::sync::watch::Sender<Health>) {
        let mut failed = false;
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            // Parsing also belongs off the single HTTP executor thread.
            let target = runtime.clone();
            let Ok((watcher, result)) = tokio::task::spawn_blocking(move || {
                let result = read(&self.path).and_then(|bytes| self.apply(&target, bytes));
                (self, result)
            })
            .await
            else {
                eprintln!("composition watcher stopped unexpectedly");
                return;
            };
            self = watcher;
            match result {
                Ok(true) => eprintln!("composition catalog updated"),
                Ok(false) if failed => eprintln!("composition catalog restored"),
                Err(_) if !failed => {
                    eprintln!("composition reload rejected, retaining active catalog")
                }
                _ => {}
            }
            if failed != result.is_err() {
                failed = result.is_err();
                health.send_replace(if failed {
                    Health::Rejected
                } else {
                    Health::Healthy
                });
            }
        }
    }
}

#[test]
fn reload_preserves_identity_and_rejects_reused_steps() {
    let bytes = include_bytes!("../compositions.json").to_vec();
    let catalog = compile(&bytes).unwrap();
    let mut watcher = Watcher {
        path: PathBuf::new(),
        previous: bytes.clone(),
        known: catalog
            .iter()
            .map(|(id, r)| (id.clone(), r.steps.clone()))
            .collect(),
    };
    let runtime = Runtime::new(vec![], catalog).unwrap();
    let old = runtime.acquire().unwrap();
    let mut equivalent = bytes.clone();
    equivalent.push(b' ');
    assert!(!watcher.apply(&runtime, equivalent).unwrap());
    assert!(watcher.apply(&runtime, b"[".to_vec()).is_err());
    assert!(runtime.validate(&old).is_ok());
    assert!(watcher.apply(&runtime, b"[]".to_vec()).unwrap());
    let empty = runtime.acquire().unwrap();
    let changed = String::from_utf8(bytes.clone())
        .unwrap()
        .replace("describe", "exceptions");
    assert!(watcher.apply(&runtime, changed.into_bytes()).is_err());
    assert!(runtime.validate(&empty).is_ok());
    assert!(watcher.apply(&runtime, bytes).unwrap());
    assert!(runtime.validate(&old).is_err());
}

#[test]
fn watch_requires_explicit_path_and_flag() {
    assert!(load(None, None).unwrap().1.is_none());
    assert!(load(None, Some("1".into())).is_err());
    assert!(load(Some("compositions.json".into()), Some("true".into())).is_err());
}
