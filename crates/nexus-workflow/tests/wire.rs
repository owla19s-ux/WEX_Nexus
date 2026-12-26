use nexus_workflow::Workflow;
use serde_json::{from_value, json, to_value, Value};

fn example() -> Value {
    json!({
        "format":"v1", "id":"progress.report", "revision":"r3",
        "inputs":[{"name":"run","ty":{"name":"wex.run","version":1}}],
        "nodes":[
            {"id":"a","contract":{"name":"read","version":1},
             "inputs":[{"port":"source","from":{"input":"run"}}],"after":[]},
            {"id":"b","contract":{"name":"report","version":1},
             "inputs":[{"port":"record","from":{"node":"a","port":"result"}}],"after":["a"]}
        ],
        "outputs":[{"name":"text","from":{"node":"b","port":"title"}}]
    })
}

#[test]
fn workflow_round_trip_keeps_order_and_data_bindings_separate() {
    let wire = example();
    let graph: Workflow = from_value(wire.clone()).unwrap();
    assert_eq!(to_value(&graph).unwrap(), wire);
}

#[test]
fn no_privileges_execution_details_or_ambiguous_edges_on_the_wire() {
    for (path, key, value) in [
        ("", "format", json!("v2")),
        ("", "approved", json!(true)),
        ("/nodes/0", "permissions", json!([])),
        ("/nodes/0", "effect", json!("pure")),
        ("/nodes/0/contract", "version", json!(0)),
        ("/nodes/0/contract", "command", json!("unused")),
        ("/nodes/0/inputs/0/from", "directory", json!("relative")),
        ("/nodes/1/inputs/0/from", "input", json!("run")),
        ("/outputs/0/from", "input", json!("run")),
    ] {
        let mut wire = example();
        wire.pointer_mut(path).unwrap()[key] = value;
        assert!(from_value::<Workflow>(wire).is_err(), "{path}/{key}");
    }
}
