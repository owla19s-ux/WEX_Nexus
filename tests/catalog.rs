use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use wex_nexus::{
    capability::{catalog::*, *},
    runtime::Scope,
};

const BUILD: Contract = Contract {
    name: "project.build",
    version: 1,
};
const CHECK: Contract = Contract {
    name: "project.check",
    version: 1,
};
const INTERNAL: Contract = Contract {
    name: "internal.link",
    version: 1,
};

fn description(contract: Contract, level: Level) -> Description {
    Description {
        contract,
        level,
        domain: "development",
        title: if contract == BUILD {
            "构建项目"
        } else {
            "检查项目"
        },
        input: "ProjectRef",
        output: "BuildResult",
    }
}

fn register(scope: &mut Scope, name: &str, calls: Arc<AtomicUsize>) {
    scope
        .register(name, &[], move |_| {
            let mut p = Plugin::default();
            let calls = calls.clone();
            p.offer(INTERNAL, Boundary::LocalPure, move |n: u32| {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(n + 1)
            })
            .unwrap();
            Ok(p)
        })
        .unwrap();
}

#[test]
fn discovery_preserves_encapsulation_and_checks_nested_access() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut s = Scope::default();
    register(&mut s, "toolchain-a", calls.clone());
    s.register("builder", &[], |_| {
        let mut p = Plugin::default();
        let plan = Plan::<u32, u32>::require(
            INTERNAL,
            Selection::Priority(vec!["toolchain-a".into(), "toolchain-b".into()]),
        )
        .unwrap();
        p.offer_plan(BUILD, plan).unwrap();
        p.offer(CHECK, Boundary::LocalPure, |n: u32| Ok(n)).unwrap();
        Ok(p)
    })
    .unwrap();
    let mut catalog = Catalog::default();
    let allow = |_: &Selected| true;
    let restricted = |s: &Selected| s.contract != INTERNAL;
    assert!(catalog.domains(&s, &allow, true).is_empty());
    for (contract, level) in [(BUILD, Level::Standard), (CHECK, Level::Advanced)] {
        catalog
            .publish::<u32, u32>(
                description(contract, level),
                Selection::Fixed("builder".into()),
            )
            .unwrap();
    }
    let entries = catalog.discover(&s, &allow, "development", false);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].contract, BUILD);
    let json = serde_json::to_string(&entries).unwrap();
    assert!(
        !json.contains("toolchain") && !json.contains("internal.link") && !json.contains("builder")
    );
    assert_eq!(catalog.discover(&s, &allow, "development", true).len(), 2);
    assert!(catalog.domains(&s, &restricted, false).is_empty());
    assert_eq!(
        catalog.discover(&s, &restricted, "development", true)[0].contract,
        CHECK
    );
    assert!(catalog
        .discover(&s, &|_| false, "development", true)
        .is_empty());
    assert_eq!(
        catalog.bind::<u32, u32>(INTERNAL, &s, &allow).err(),
        Some(Error::Denied)
    );
    assert_eq!(
        catalog.bind::<u32, u32>(BUILD, &s, &restricted).err(),
        Some(Error::Denied)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let old = catalog.bind::<u32, u32>(BUILD, &s, &allow).unwrap();
    assert_eq!(old.call(&s, &restricted, 1), Err(Error::Denied));
    s.remove("toolchain-a").unwrap();
    assert!(catalog.domains(&s, &allow, false).is_empty());
    register(&mut s, "toolchain-b", calls.clone());
    assert_eq!(old.call(&s, &allow, 1), Err(Error::Stale));
    assert_eq!(catalog.domains(&s, &allow, false).len(), 1);
    let restored = catalog.bind::<u32, u32>(BUILD, &s, &allow).unwrap();
    assert_eq!(restored.call(&s, &allow, 1), Ok(2));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn publication_is_explicit_and_type_checked() {
    let mut catalog = Catalog::default();
    let mut d = description(BUILD, Level::Standard);
    let publish = |catalog: &mut Catalog, d| {
        catalog.publish::<u32, u32>(d, Selection::Fixed("builder".into()))
    };
    d.title = " ";
    assert_eq!(publish(&mut catalog, d), Err(Error::Invalid));
    d.title = "Build";
    publish(&mut catalog, d).unwrap();
    assert_eq!(publish(&mut catalog, d), Err(Error::Duplicate));
    assert_eq!(
        catalog
            .bind::<String, u32>(BUILD, &Scope::default(), &|_| true)
            .err(),
        Some(Error::Invalid)
    );
}
