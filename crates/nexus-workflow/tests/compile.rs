mod common;
use common::*;
use nexus_capability::{ContractId, Effect};
use nexus_core::TypeId;
use nexus_workflow::{compile, Error, MAX_NODES};

#[test]
fn independent_reads_feed_a_two_input_comparison_with_two_exports() {
    let (c, mut w) = comparison();
    let plan = compile(&w, &c).unwrap();
    let order: Vec<_> = plan.steps().iter().map(|s| s.id.as_str()).collect();
    assert_eq!(order, ["left", "right", "diff", "report"]);
    assert_eq!(plan.outputs()[&n("report")].ty, ty("text"));
    assert_eq!(plan.outputs()[&n("note")].from.node, n("diff"));
    assert_eq!(plan.steps()[0].contract.effect, Effect::Read);
    assert!(plan.steps()[1]
        .contract
        .permissions
        .contains(&n("progress.read")));
    assert_eq!(plan.steps()[2].inputs[&n("lhs")], output("left", "value"));
    w.nodes[2].inputs.reverse();
    w.nodes.reverse();
    w.inputs.reverse();
    w.outputs.reverse();
    assert_eq!(compile(&w, &c).unwrap(), plan);
}

#[test]
fn order_does_not_create_a_data_edge_or_coalesce_repeated_calls() {
    let (c, mut w) = comparison();
    w.inputs.pop();
    w.nodes[1].inputs[0].from = input("a");
    w.nodes[0].after.push(n("right"));
    let plan = compile(&w, &c).unwrap();
    assert_eq!(plan.steps()[0].id, n("right"));
    assert_eq!(plan.steps()[1].id, n("left"));
    assert_eq!(plan.steps()[0].inputs, plan.steps()[1].inputs);
    assert_eq!(plan.steps()[1].after, [n("right")].into());
    w.nodes[1].after.push(n("report"));
    assert_eq!(compile(&w, &c), Err(Error::Cycle));
}

#[test]
fn rejects_bad_declarations_and_disconnected_work() {
    let (c, w) = comparison();
    let mut changed = w.clone();
    changed.nodes.push(w.nodes[0].clone());
    assert_eq!(compile(&changed, &c), Err(Error::DuplicateNode(n("left"))));
    let mut changed = w.clone();
    changed.inputs.push(w.inputs[0].clone());
    assert_eq!(compile(&changed, &c), Err(Error::DuplicateInput(n("a"))));
    let mut changed = w.clone();
    changed.outputs.push(w.outputs[0].clone());
    assert_eq!(
        compile(&changed, &c),
        Err(Error::DuplicateExport(n("report")))
    );
    let mut changed = w.clone();
    changed.inputs.push(port("unused", "run"));
    assert_eq!(compile(&changed, &c), Err(Error::UnusedInput(n("unused"))));
    let mut changed = w.clone();
    changed
        .nodes
        .push(node("extra", "read", vec![("run", input("a"))]));
    assert_eq!(compile(&changed, &c), Err(Error::UnusedNode(n("extra"))));
    changed.nodes.resize(MAX_NODES + 1, w.nodes[0].clone());
    assert_eq!(compile(&changed, &c), Err(Error::Limit));
    let mut changed = w.clone();
    changed.outputs.clear();
    assert_eq!(compile(&changed, &c), Err(Error::NoOutput));
}

#[test]
fn rejects_dangling_references_and_version_drift() {
    let (mut c, w) = comparison();
    let mut changed = w.clone();
    changed.nodes[0].contract = ContractId::new("read", 2).unwrap();
    assert_eq!(
        compile(&changed, &c),
        Err(Error::UnknownContract(changed.nodes[0].contract.clone()))
    );
    let mut changed = w.clone();
    changed.nodes[2].inputs[0].from = output("left", "gone");
    assert_eq!(
        compile(&changed, &c),
        Err(Error::UnknownOutput(n("left"), n("gone")))
    );
    let mut changed = w.clone();
    changed.outputs[0].from.node = n("gone");
    assert_eq!(compile(&changed, &c), Err(Error::UnknownNode(n("gone"))));
    let mut changed = w.clone();
    changed.nodes[0].after.push(n("gone"));
    assert_eq!(compile(&changed, &c), Err(Error::UnknownNode(n("gone"))));
    let mut changed = w.clone();
    changed.nodes[0].inputs[0].from = input("gone");
    assert_eq!(compile(&changed, &c), Err(Error::UnknownInput(n("gone"))));
    let mut changed = w.clone();
    let v2 = TypeId::new("run", 2).unwrap();
    changed.inputs[0].ty = v2.clone();
    assert_eq!(compile(&changed, &c), Err(Error::UnknownType(v2.clone())));
    c.register_type(v2, nexus_capability::TypeKind::Resource)
        .unwrap();
    assert_eq!(
        compile(&changed, &c),
        Err(Error::TypeMismatch(n("left"), n("run")))
    );
}

#[test]
fn every_target_port_must_be_bound_exactly_once() {
    let (c, w) = comparison();
    let mut changed = w.clone();
    changed.nodes[2].inputs.pop();
    assert_eq!(
        compile(&changed, &c),
        Err(Error::MissingPort(n("diff"), n("rhs")))
    );
    let mut changed = w.clone();
    changed.nodes[2].inputs[1].port = n("lhs");
    assert_eq!(
        compile(&changed, &c),
        Err(Error::DuplicatePort(n("diff"), n("lhs")))
    );
    let mut changed = w.clone();
    changed.nodes[2].inputs[1].port = n("oops");
    assert_eq!(
        compile(&changed, &c),
        Err(Error::UnknownPort(n("diff"), n("oops")))
    );
}

#[test]
fn tabular_processing_uses_the_same_compiler_without_experiment_types() {
    use nexus_capability::{Catalog, TypeKind};
    use nexus_workflow::{Format, Workflow};
    let mut c = Catalog::default();
    c.register_type(ty("dataset"), TypeKind::Resource).unwrap();
    for kind in ["rows", "number", "text"] {
        c.register_type(ty(kind), TypeKind::Value).unwrap();
    }
    for declaration in [
        contract(
            "table.filter",
            &[("data", "dataset"), ("min", "number")],
            &[("rows", "rows")],
            Some("dataset.read"),
        ),
        contract(
            "table.aggregate",
            &[("rows", "rows")],
            &[("count", "number"), ("sum", "number")],
            None,
        ),
        contract(
            "stats.summary",
            &[("count", "number"), ("sum", "number")],
            &[("text", "text")],
            None,
        ),
    ] {
        c.register(declaration).unwrap();
    }
    let graph = Workflow {
        format: Format::V1,
        id: n("table.stats"),
        revision: n("v1"),
        inputs: vec![port("data", "dataset"), port("threshold", "number")],
        nodes: vec![
            node(
                "summary",
                "stats.summary",
                vec![
                    ("count", output("totals", "count")),
                    ("sum", output("totals", "sum")),
                ],
            ),
            node(
                "filter",
                "table.filter",
                vec![("data", input("data")), ("min", input("threshold"))],
            ),
            node(
                "totals",
                "table.aggregate",
                vec![("rows", output("filter", "rows"))],
            ),
        ],
        outputs: vec![export("result", "summary", "text")],
    };
    let plan = compile(&graph, &c).unwrap();
    assert_eq!(plan.inputs()[&n("threshold")].1, TypeKind::Value);
    assert_eq!(plan.id(), &n("table.stats"));
    assert_eq!(plan.revision(), &n("v1"));
    assert_eq!(
        plan.steps()
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>(),
        ["filter", "totals", "summary"]
    );
    assert_eq!(plan.outputs()[&n("result")].ty, ty("text"));
}

#[test]
fn data_and_order_edges_share_a_predecessor_without_double_counting() {
    let (c, mut w) = comparison();
    w.nodes[2].after.push(n("left"));
    assert_eq!(compile(&w, &c).unwrap().steps().len(), 4);
    w.nodes[2].after.push(n("left"));
    assert_eq!(
        compile(&w, &c),
        Err(Error::DuplicateOrder(n("diff"), n("left")))
    );
    w.nodes[2].after = vec![n("diff")];
    assert_eq!(compile(&w, &c), Err(Error::Cycle));
}

#[test]
fn a_pure_data_cycle_with_compatible_ports_still_fails() {
    let (mut c, mut w) = comparison();
    c.register(contract(
        "echo",
        &[("input", "text")],
        &[("output", "text")],
        None,
    ))
    .unwrap();
    w.nodes = vec![
        node("a", "echo", vec![("input", output("b", "output"))]),
        node("b", "echo", vec![("input", output("a", "output"))]),
    ];
    w.inputs.clear();
    w.outputs = vec![export("result", "a", "output")];
    assert_eq!(compile(&w, &c), Err(Error::Cycle));
}

#[test]
fn graph_limits_count_all_links_including_order_and_exports() {
    use nexus_workflow::MAX_LINKS;
    let (c, mut w) = comparison();
    w.inputs.truncate(1);
    w.nodes = (0..MAX_NODES)
        .map(|i| {
            let mut step = node(&format!("read-{i}"), "read", vec![("run", input("a"))]);
            if i > 0 {
                step.after.push(n(&format!("read-{}", i - 1)));
            }
            step
        })
        .collect();
    let last = format!("read-{}", MAX_NODES - 1);
    w.outputs = (0..MAX_LINKS - 2 * MAX_NODES)
        .map(|i| export(&format!("out-{i}"), &last, "value"))
        .collect();
    assert_eq!(compile(&w, &c).unwrap().steps().len(), MAX_NODES);
    w.outputs.push(export("overflow", &last, "value"));
    assert_eq!(compile(&w, &c), Err(Error::Limit));
}
