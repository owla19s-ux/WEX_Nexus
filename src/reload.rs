//! Independent local configuration watchers, each with a single writer.
use crate::{
    composition::{compile, Catalog, PlanKey},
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
    Delayed,
    Rejected,
    Stopped,
}

pub struct Watcher {
    path: PathBuf,
    previous: Vec<u8>,
    known: BTreeMap<String, PlanKey>,
}

pub(crate) fn read_config(path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    if !path.metadata()?.is_file() {
        return Err(io::Error::other("expected regular configuration file"));
    }
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected regular configuration file"));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("configuration file exceeds 1 MiB"));
    }
    Ok(bytes)
}

pub fn load(
    path: Option<PathBuf>,
    flag: Option<OsString>,
) -> io::Result<(Catalog, Option<Watcher>)> {
    let Some(flag) = flag else {
        let catalog = match path {
            Some(path) => compile(&read_config(&path)?)?,
            None => compile(include_bytes!("../compositions.json"))?,
        };
        return Ok((catalog, None));
    };
    let invalid = || io::Error::other("set NEXUS_RELOAD_COMPOSITIONS=1 with NEXUS_COMPOSITIONS");
    if flag != "1" {
        return Err(invalid());
    }
    let path = path.ok_or_else(invalid)?;
    let previous = read_config(&path)?;
    let catalog = compile(&previous)?;
    let known = catalog
        .iter()
        .map(|(id, r)| (id.clone(), r.plan_key()))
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
                Some(steps) if steps != &r.plan_key() => {
                    return Err(io::Error::other(
                        "changed steps require a new composition id",
                    ))
                }
                None => added.push((id.clone(), r.plan_key())),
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

    pub async fn run(mut self, runtime: Arc<Runtime>, health: Sender) {
        poll("composition", health, move || {
            let bytes = read_config(&self.path)?;
            self.apply(&runtime, bytes)
        })
        .await
    }
}

type Sender = tokio::sync::watch::Sender<Health>;
pub type Monitor = tokio::sync::watch::Receiver<Health>;

pub fn status(monitor: &Option<Monitor>) -> Health {
    match monitor {
        None => Health::Disabled,
        Some(rx) if rx.has_changed().is_err() => Health::Stopped,
        Some(rx) => *rx.borrow(),
    }
}

pub fn watch_config(
    label: &'static str,
    apply: fn(&Runtime, &[u8]) -> io::Result<bool>,
    path: PathBuf,
    runtime: Arc<Runtime>,
) -> io::Result<(Monitor, tokio::task::JoinHandle<()>)> {
    let mut previous = read_config(&path)?;
    apply(&runtime, &previous)?;
    let (tx, rx) = tokio::sync::watch::channel(Health::Healthy);
    let task = tokio::spawn(poll(label, tx, move || {
        let bytes = read_config(&path)?;
        if previous == bytes {
            return Ok(false);
        }
        let changed = apply(&runtime, &bytes)?;
        previous = bytes;
        Ok(changed)
    }));
    Ok((rx, task))
}

async fn poll<F: FnMut() -> io::Result<bool> + Send + 'static>(
    label: &'static str,
    health: Sender,
    mut check: F,
) {
    let mut failed = false;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Parsing also belongs off the single HTTP executor thread.
        let mut worker = tokio::task::spawn_blocking(move || {
            let result = check();
            (check, result)
        });
        // This worker owns the watcher's previous configuration and may
        // publish it. Never abandon it and race a second writer against it.
        let (outcome, delayed) =
            match tokio::time::timeout(Duration::from_secs(2), &mut worker).await {
                Ok(outcome) => (outcome, false),
                Err(_) => {
                    health.send_replace(Health::Delayed);
                    (worker.await, true)
                }
            };
        let Ok((next, result)) = outcome else {
            eprintln!("{label} watcher stopped unexpectedly");
            return;
        };
        check = next;
        match result {
            Ok(true) => eprintln!("{label} configuration updated"),
            Ok(false) if failed => eprintln!("{label} configuration restored"),
            Err(_) if !failed => {
                eprintln!("{label} reload rejected, retaining active configuration")
            }
            _ => {}
        }
        if delayed || failed != result.is_err() {
            failed = result.is_err();
            health.send_replace(if failed {
                Health::Rejected
            } else {
                Health::Healthy
            });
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
            .map(|(id, r)| (id.clone(), r.plan_key()))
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

#[tokio::test(start_paused = true)]
async fn slow_check_reports_delay_without_overlapping_the_next_poll() {
    check_delayed_reload(false).await;
    check_delayed_reload(true).await;
}

#[cfg(test)]
async fn check_delayed_reload(reject: bool) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (health, mut monitor) = tokio::sync::watch::channel(Health::Healthy);
    let (release, blocked) = std::sync::mpsc::channel();
    let (ready, started) = tokio::sync::oneshot::channel();
    let mut ready = Some(ready);
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = attempts.clone();
    let task = tokio::spawn(poll("test", health, move || {
        counter.fetch_add(1, Ordering::SeqCst);
        if let Some(ready) = ready.take() {
            ready.send(()).unwrap();
            let _ = blocked.recv_timeout(Duration::from_secs(5));
        }
        if reject {
            Err(io::Error::other("invalid replacement"))
        } else {
            Ok(false)
        }
    }));
    started.await.unwrap();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::task::yield_now().await;
    let state = serde_json::to_value(*monitor.borrow_and_update()).unwrap();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::task::yield_now().await;
    release.send(()).unwrap();
    assert_eq!(state, "delayed");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    tokio::time::timeout(Duration::from_secs(2), monitor.changed())
        .await
        .unwrap()
        .unwrap();
    let recovered = serde_json::to_value(*monitor.borrow()).unwrap();
    assert_eq!(recovered, if reject { "rejected" } else { "healthy" });
    task.abort();
    let _ = task.await;
    assert!(matches!(status(&Some(monitor)), Health::Stopped));
}
