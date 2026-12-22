use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use wex_nexus::runtime::{Error, Scope, State};

#[test]
fn isolated_declared_bindings_and_graph_validation() {
    let mut s = Scope::default();
    let mut other = Scope::default();
    other.register("a", &[], |_| Ok(42u32)).unwrap();
    s.register("b", &["a"], |d| Ok(*d.get::<u32>("a")? + 1))
        .unwrap();
    assert_eq!(s.state("b"), Some(State::Waiting(vec!["a".into()])));
    assert_eq!(s.register("a", &["b"], |_| Ok(())), Err(Error::Cycle));
    assert_eq!(s.register("a", &["a"], |_| Ok(())), Err(Error::Cycle));
    assert_eq!(
        s.register("a", &["b", "b"], |_| Ok(())),
        Err(Error::Invalid)
    );
    s.register("a", &[], |_| Ok(1u32)).unwrap();
    assert_eq!(s.register("a", &[], |_| Ok(())), Err(Error::Duplicate));
    assert_eq!(s.acquire("b").unwrap().get::<u32>(), Some(&2));
    s.register("hidden", &[], |d| d.get::<u32>("a").copied())
        .unwrap();
    assert!(matches!(s.state("hidden"), Some(State::Failed(_))));
    s.remove("a").unwrap();
    assert!(s.acquire("b").is_none());
    assert_eq!(other.acquire("a").unwrap().get::<u32>(), Some(&42));
    s.register("a", &[], |_| Ok(5u32)).unwrap();
    assert_eq!(s.acquire("b").unwrap().get::<u32>(), Some(&6));
}

#[test]
fn failure_requires_retry() {
    let mut s = Scope::default();
    let fail = AtomicBool::new(true);
    s.register("a", &[], move |_| {
        if fail.swap(false, Ordering::Relaxed) {
            Err("offline".into())
        } else {
            Ok(())
        }
    })
    .unwrap();
    s.register("b", &["a"], |_| Ok(())).unwrap();
    assert_eq!(s.state("a"), Some(State::Failed("offline".into())));
    assert!(s.acquire("b").is_none());
    s.retry("a").unwrap();
    assert_eq!(s.state("b"), Some(State::Ready));
    assert_eq!(s.retry("a"), Err(Error::Invalid));
}

struct Probe(&'static str, Arc<Mutex<Vec<&'static str>>>);
impl Drop for Probe {
    fn drop(&mut self) {
        self.1.lock().unwrap().push(self.0);
    }
}

#[test]
fn diamond_drains_after_last_request() {
    let log = Arc::new(Mutex::new(vec![]));
    let mut s = Scope::default();
    for (name, needs) in [
        ("d", vec!["b", "c"]),
        ("b", vec!["a"]),
        ("c", vec!["a"]),
        ("a", vec![]),
        ("x", vec![]),
    ] {
        let events = log.clone();
        s.register(name, &needs, move |_| Ok(Probe(name, events.clone())))
            .unwrap();
    }
    let request = s.acquire("d").unwrap();
    let independent = s.acquire("x").unwrap();
    s.remove("a").unwrap();
    assert!(s.current("x", &independent));
    assert!(!s.current("d", &request));
    assert!(log.lock().unwrap().is_empty());
    drop(request);
    assert!(matches!(
        log.lock().unwrap().as_slice(),
        ["d", "b", "c", "a"] | ["d", "c", "b", "a"]
    ));
    drop(independent);
    drop(s);
    assert_eq!(log.lock().unwrap().last(), Some(&"x"));
}

#[tokio::test(flavor = "current_thread")]
async fn rejected_update_and_late_completion() {
    let mut s = Scope::default();
    s.register("a", &[], |_| Ok(1u32)).unwrap();
    s.register("b", &["a"], |d| Ok(*d.get::<u32>("a")? + 1))
        .unwrap();
    let old = s.acquire("b").unwrap();
    assert!(s.update("a", |_| Err::<u32, _>("invalid".into())).is_err());
    assert!(s.update("a", |_| Ok(false)).is_err());
    assert!(s.current("b", &old));
    let (release, wait) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        wait.await.unwrap();
        old
    });
    s.update("a", |_| Ok(2u32)).unwrap();
    s.update("a", |_| Ok(1u32)).unwrap();
    release.send(()).unwrap();
    let late = task.await.unwrap();
    assert_eq!(late.get::<u32>(), s.acquire("b").unwrap().get::<u32>());
    assert!(!s.current("b", &late));
}

#[test]
fn failed_activation_is_scoped_to_its_dependency_instances() {
    use std::sync::atomic::AtomicUsize;
    let mut scope = Scope::default();
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    scope.register("input", &[], |_| Ok(false)).unwrap();
    scope.register("config", &[], |_| Ok(7u32)).unwrap();
    scope
        .register("consumer", &["input", "config"], move |deps| {
            count.fetch_add(1, Ordering::Relaxed);
            if !*deps.get::<bool>("input")? {
                return Err("not ready".into());
            }
            deps.get::<u32>("config").copied()
        })
        .unwrap();
    scope
        .register("output", &["consumer"], |deps| {
            deps.get::<u32>("consumer").copied()
        })
        .unwrap();
    let old = scope.acquire("input").unwrap();
    scope.register("unrelated", &[], |_| Ok(())).unwrap();
    assert!(scope
        .update("input", |_| Err::<bool, _>("invalid".into()))
        .is_err());
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
    scope.update("input", |_| Ok(true)).unwrap();
    assert_eq!(attempts.load(Ordering::Relaxed), 2);
    assert_eq!(scope.acquire("output").unwrap().get::<u32>(), Some(&7));
    assert!(!scope.current("input", &old));
    scope.update("input", |_| Ok(false)).unwrap();
    assert!(matches!(scope.state("consumer"), Some(State::Failed(_))));
    assert!(scope.acquire("output").is_none());
    scope.remove("input").unwrap();
    assert_eq!(
        scope.state("consumer"),
        Some(State::Waiting(vec!["input".into()]))
    );
    scope.register("input", &[], |_| Ok(true)).unwrap();
    assert_eq!(scope.state("output"), Some(State::Ready));
    assert_eq!(attempts.load(Ordering::Relaxed), 4);
}
