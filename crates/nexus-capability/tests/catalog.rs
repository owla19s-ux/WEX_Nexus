use nexus_capability::{Catalog, Contract, ContractId, Effect, Error, Port, TypeKind};
use nexus_core::{Name, TypeId};

fn id(s: &str) -> Name {
    Name::new(s).unwrap()
}
fn ty(s: &str) -> TypeId {
    TypeId::new(s, 1).unwrap()
}
fn catalog() -> Catalog {
    let mut c = Catalog::default();
    c.register_type(ty("table"), TypeKind::Resource).unwrap();
    c.register_type(ty("rows"), TypeKind::Value).unwrap();
    c
}
fn reader() -> Contract {
    Contract {
        id: ContractId::new("table.scan", 1).unwrap(),
        inputs: vec![Port::new(id("source"), ty("table"))],
        outputs: vec![Port::new(id("result"), ty("rows"))],
        effect: Effect::Read,
        permissions: [id("table.read")].into(),
    }
}

#[test]
fn registration_is_exact_and_does_not_replace_existing_definitions() {
    let mut catalog = catalog();
    assert!(ContractId::new("table.scan", 0).is_err());
    assert_eq!(
        catalog.register_type(ty("table"), TypeKind::Value),
        Err(Error::DuplicateType(ty("table")))
    );
    assert_eq!(catalog.kind(&ty("table")), Some(TypeKind::Resource));
    let original = reader();
    catalog.register(original.clone()).unwrap();
    let mut changed = original.clone();
    changed.permissions = [id("other.read")].into();
    assert_eq!(
        catalog.register(changed.clone()),
        Err(Error::DuplicateContract(original.id.clone()))
    );
    assert_eq!(catalog.get(&original.id), Some(&original));
    changed.id = ContractId::new("table.scan", 2).unwrap();
    assert!(catalog.get(&changed.id).is_none());
    catalog.register(changed.clone()).unwrap();
    assert_eq!(catalog.get(&changed.id), Some(&changed));
}

#[test]
fn invalid_ports_cannot_be_published() {
    let mut catalog = catalog();
    let mut c = reader();
    c.outputs.clear();
    assert_eq!(catalog.register(c), Err(Error::NoOutput));
    for input in [true, false] {
        let mut c = reader();
        let ports = if input { &mut c.inputs } else { &mut c.outputs };
        let name = ports[0].name.clone();
        ports.push(ports[0].clone());
        assert_eq!(catalog.register(c), Err(Error::DuplicatePort(name)));
        let mut c = reader();
        let port = if input {
            &mut c.inputs[0]
        } else {
            &mut c.outputs[0]
        };
        let unknown = TypeId::new(port.ty.name.as_str(), 2).unwrap();
        port.ty = unknown.clone();
        assert_eq!(catalog.register(c), Err(Error::UnknownType(unknown)));
    }
    assert!(catalog.get(&reader().id).is_none());
}

#[test]
fn a_resource_read_requires_a_permission_and_a_declared_resource() {
    let mut catalog = catalog();
    let mut c = reader();
    c.permissions.clear();
    assert_eq!(catalog.register(c), Err(Error::MissingPermission));
    let mut c = reader();
    c.effect = Effect::Pure;
    assert_eq!(catalog.register(c), Err(Error::EffectMismatch));
    let mut c = reader();
    c.inputs[0].ty = ty("rows");
    assert_eq!(catalog.register(c.clone()), Err(Error::EffectMismatch));
    c.effect = Effect::Pure;
    c.permissions.clear();
    c.outputs[0].ty = ty("table");
    assert_eq!(catalog.register(c.clone()), Err(Error::ResourceOutput));
    c.outputs[0].ty = ty("rows");
    catalog.register(c).unwrap();
}
