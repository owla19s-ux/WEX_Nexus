use wex_nexus::{capability::*, runtime::Scope};
const ADD: Contract = Contract {
    name: "math.add",
    version: 1,
};
const TIMES: Contract = Contract {
    name: "math.times-five",
    version: 1,
};
type Sum = Plan<(i32, i32), i32>;
fn all(_: &Selected) -> bool {
    true
}
fn sum(names: &[&str]) -> Sum {
    Plan::require(
        ADD,
        Selection::Priority(names.iter().map(|s| s.to_string()).collect()),
    )
    .unwrap()
}
fn install(scope: &mut Scope, name: &str) {
    scope
        .register(name, &[], |_| {
            let mut p = Plugin::default();
            p.offer(ADD, Boundary::LocalPure, |(x, y): (i32, i32)| {
                x.checked_add(y).ok_or(Error::Execution)
            })
            .unwrap();
            Ok(p)
        })
        .unwrap();
}
#[test]
fn failover_restoration_and_pinning() {
    let mut s = Scope::default();
    install(&mut s, "A");
    install(&mut s, "B");
    let c = sum(&["A", "B"]);
    let fixed = Sum::require(ADD, Selection::Fixed("A".into())).unwrap();
    let old = c.resolve(&s, &all).unwrap();
    assert_eq!(old.selected().next().unwrap().plugin, "A");
    assert_eq!(old.call(&s, &all, (3, 4)), Ok(7));
    s.remove("A").unwrap();
    assert_eq!(fixed.resolve(&s, &all).err(), Some(Error::Waiting(ADD)));
    let backup = c.resolve(&s, &all).unwrap();
    assert_eq!(backup.selected().next().unwrap().plugin, "B");
    assert_eq!(backup.call(&s, &all, (3, 4)), Ok(7));
    s.remove("B").unwrap();
    assert_eq!(c.resolve(&s, &all).err(), Some(Error::Waiting(ADD)));
    install(&mut s, "A");
    assert_eq!(old.call(&s, &all, (3, 4)), Err(Error::Stale));
    for plan in [c, fixed] {
        assert_eq!(
            plan.resolve(&s, &all).unwrap().call(&s, &all, (3, 4)),
            Ok(7)
        );
    }
}

#[test]
fn authorize_and_match_before_dispatch() {
    let mut s = Scope::default();
    for (name, version, boundary) in [
        ("cloud", 1, Boundary::External),
        ("state", 1, Boundary::Stateful),
        ("v2", 2, Boundary::LocalPure),
    ] {
        s.register(name, &[], move |_| {
            let mut p = Plugin::default();
            p.offer(
                Contract { version, ..ADD },
                boundary,
                |_: (i32, i32)| -> Result<i32, Error> { panic!() },
            )
            .unwrap();
            Ok(p)
        })
        .unwrap();
    }
    s.register("wrong", &[], |_| {
        let mut p = Plugin::default();
        p.offer(ADD, Boundary::LocalPure, |x: String| Ok(x))
            .unwrap();
        Ok(p)
    })
    .unwrap();
    install(&mut s, "A");
    install(&mut s, "B");
    let plan = sum(&["cloud", "state", "v2", "wrong", "A", "B"]);
    let binding = plan.resolve(&s, &|id| id.plugin != "A").unwrap();
    assert_eq!(binding.selected().next().unwrap().plugin, "B");
    assert_eq!(binding.call(&s, &|_| false, (3, 4)), Err(Error::Denied));
    assert_eq!(binding.call(&s, &all, (3, 4)), Ok(7));
    assert_eq!(plan.resolve(&s, &|_| false).err(), Some(Error::Denied));
}

#[test]
fn reusable_composition_can_replace_plugin_and_tracks_nested_leases() {
    let mut s = Scope::default();
    install(&mut s, "A");
    install(&mut s, "B");
    s.register("C", &[], |_| {
        let mut p = Plugin::default();
        p.offer_plan(ADD, sum(&["B"])).unwrap();
        p.offer(TIMES, Boundary::LocalPure, |x: i32| {
            x.checked_mul(5).ok_or(Error::Execution)
        })
        .unwrap();
        Ok(p)
    })
    .unwrap();
    let e = sum(&["A", "C"])
        .then(Plan::<i32, i32>::require(TIMES, Selection::Fixed("C".into())).unwrap());
    assert_eq!(e.resolve(&s, &all).unwrap().call(&s, &all, (3, 4)), Ok(35));
    s.remove("A").unwrap();
    let binding = e.resolve(&s, &all).unwrap();
    assert_eq!(
        binding
            .selected()
            .map(|n| n.plugin.as_str())
            .collect::<Vec<_>>(),
        ["C", "B", "C"]
    );
    assert_eq!(binding.call(&s, &all, (3, 4)), Ok(35));
    assert_eq!(
        binding.call(&s, &|n| n.plugin != "B", (3, 4)),
        Err(Error::Denied)
    );
    s.remove("B").unwrap();
    assert_eq!(binding.validate(&s, &all), Err(Error::Stale));
    assert_eq!(e.resolve(&s, &all).err(), Some(Error::Waiting(ADD)));
    install(&mut s, "B");
    assert_eq!(e.resolve(&s, &all).unwrap().call(&s, &all, (3, 4)), Ok(35));
}

#[test]
fn recursive_alternative_cannot_loop() {
    let mut s = Scope::default();
    s.register("loop", &[], |_| {
        let mut p = Plugin::default();
        p.offer_plan(ADD, sum(&["loop"])).unwrap();
        Ok(p)
    })
    .unwrap();
    assert_eq!(sum(&["loop"]).resolve(&s, &all).err(), Some(Error::Cycle));
    install(&mut s, "B");
    assert_eq!(
        sum(&["loop", "B"])
            .resolve(&s, &all)
            .unwrap()
            .call(&s, &all, (3, 4)),
        Ok(7)
    );
}

#[test]
fn preflight_and_execution_failure_never_replay() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let mut s = Scope::default();
    for (name, fail) in [("A", true), ("B", false)] {
        let count = calls.clone();
        s.register(name, &[], move |_| {
            let mut p = Plugin::default();
            let count = count.clone();
            p.offer(ADD, Boundary::LocalPure, move |_: (i32, i32)| {
                count.fetch_add(1, Ordering::Relaxed);
                if fail {
                    Err(Error::Execution)
                } else {
                    Ok(7i32)
                }
            })
            .unwrap();
            Ok(p)
        })
        .unwrap();
    }
    let plan = sum(&["A", "B"]);
    let chain = plan
        .clone()
        .then(Plan::<i32, i32>::require(TIMES, Selection::Fixed("missing".into())).unwrap());
    assert_eq!(chain.resolve(&s, &all).err(), Some(Error::Waiting(TIMES)));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert_eq!(
        plan.resolve(&s, &all).unwrap().call(&s, &all, (3, 4)),
        Err(Error::Execution)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
