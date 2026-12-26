use nexus_core::{Name, ResourceRef, TypeId};
use serde_json::{from_value, json, to_value};

#[test]
fn identifiers_are_logical_and_never_normalized() {
    for invalid in [
        "",
        ".",
        "..",
        "a..b",
        ".a",
        "a.",
        "a b",
        "../file",
        "/tmp",
        "C:\\data",
        "a/b",
        "http://host",
        "a%2fb",
        "a\n",
        "a\0b",
        &"a".repeat(129),
    ] {
        assert!(Name::new(invalid).is_err(), "{invalid:?}");
        assert!(from_value::<Name>(json!(invalid)).is_err());
    }
    for valid in ["wex.sp.Progress", "run-01", "left_value", &"z".repeat(128)] {
        let name = Name::new(valid).unwrap();
        assert_eq!(name.as_str(), valid);
        assert_eq!(to_value(&name).unwrap(), json!(valid));
        assert_eq!(from_value::<Name>(json!(valid)).unwrap(), name);
    }
    assert_ne!(Name::new("X").unwrap(), Name::new("x").unwrap());
}

#[test]
fn resource_revision_is_independent_of_type_version() {
    let run = TypeId::new("wex.run", 1).unwrap();
    let first = ResourceRef::new("run-01", run.clone(), "rev-7").unwrap();
    let second = ResourceRef::new("run-01", run.clone(), "rev-8").unwrap();
    assert_ne!(first, second);
    assert_eq!(first.ty, second.ty);
    assert_ne!(run, TypeId::new("wex.run", 2).unwrap());
    assert!(TypeId::new("wex.run", 0).is_err());
    let wire = json!({"id":"run-01","ty":{"name":"wex.run","version":1},"revision":"rev-7"});
    assert_eq!(to_value(&first).unwrap(), wire);
    assert_eq!(from_value::<ResourceRef>(wire.clone()).unwrap(), first);
    for (field, invalid) in [
        ("id", json!("file:///local")),
        ("revision", json!("")),
        ("directory", json!("/tmp")),
        ("ty", json!({"name":"wex.run","version":0})),
        ("ty", json!({"name":"wex.run","version":1,"extra":true})),
    ] {
        let mut changed = wire.clone();
        changed[field] = invalid;
        assert!(from_value::<ResourceRef>(changed).is_err(), "{field}");
    }
}
