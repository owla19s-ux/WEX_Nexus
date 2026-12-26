use nexus_capability::{Catalog, Contract, ContractId, Effect, Port, TypeKind};
use nexus_core::{Name, TypeId};
use nexus_workflow::{Binding, Export, Format, Node, Outlet, Source, Workflow};

pub fn n(s: &str) -> Name {
    Name::new(s).unwrap()
}
pub fn ty(s: &str) -> TypeId {
    TypeId::new(s, 1).unwrap()
}
pub fn port(name: &str, kind: &str) -> Port {
    Port::new(n(name), ty(kind))
}
pub fn contract(
    id: &str,
    inputs: &[(&str, &str)],
    outputs: &[(&str, &str)],
    read: Option<&str>,
) -> Contract {
    Contract {
        id: ContractId::new(id, 1).unwrap(),
        inputs: inputs.iter().map(|(p, t)| port(p, t)).collect(),
        outputs: outputs.iter().map(|(p, t)| port(p, t)).collect(),
        effect: if read.is_some() {
            Effect::Read
        } else {
            Effect::Pure
        },
        permissions: read.into_iter().map(n).collect(),
    }
}
pub fn node(id: &str, cap: &str, bindings: Vec<(&str, Source)>) -> Node {
    Node {
        id: n(id),
        contract: ContractId::new(cap, 1).unwrap(),
        inputs: bindings
            .into_iter()
            .map(|(p, from)| Binding { port: n(p), from })
            .collect(),
        after: vec![],
    }
}
pub fn input(s: &str) -> Source {
    Source::Input { input: n(s) }
}
pub fn output(node: &str, port: &str) -> Source {
    Source::Output(Outlet {
        node: n(node),
        port: n(port),
    })
}
pub fn export(name: &str, node: &str, port: &str) -> Export {
    Export {
        name: n(name),
        from: Outlet {
            node: n(node),
            port: n(port),
        },
    }
}

pub fn comparison() -> (Catalog, Workflow) {
    let mut c = Catalog::default();
    c.register_type(ty("run"), TypeKind::Resource).unwrap();
    for value in ["progress", "delta", "text"] {
        c.register_type(ty(value), TypeKind::Value).unwrap();
    }
    for declaration in [
        contract(
            "read",
            &[("run", "run")],
            &[("value", "progress")],
            Some("progress.read"),
        ),
        contract(
            "compare",
            &[("lhs", "progress"), ("rhs", "progress")],
            &[("diff", "delta"), ("note", "text")],
            None,
        ),
        contract(
            "describe",
            &[("value", "delta")],
            &[("message", "text")],
            None,
        ),
    ] {
        c.register(declaration).unwrap();
    }
    let graph = Workflow {
        format: Format::V1,
        id: n("progress.compare"),
        revision: n("r1"),
        inputs: vec![port("a", "run"), port("b", "run")],
        nodes: vec![
            node("left", "read", vec![("run", input("a"))]),
            node("right", "read", vec![("run", input("b"))]),
            node(
                "diff",
                "compare",
                vec![
                    ("lhs", output("left", "value")),
                    ("rhs", output("right", "value")),
                ],
            ),
            node(
                "report",
                "describe",
                vec![("value", output("diff", "diff"))],
            ),
        ],
        outputs: vec![
            export("report", "report", "message"),
            export("note", "diff", "note"),
        ],
    };
    (c, graph)
}
