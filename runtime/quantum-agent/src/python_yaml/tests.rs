use serde_json::Value;

use super::{Fields, Node, Style, dump, load, replace};
use crate::python_tool::parity::read_fixture;

const RECORDED: &str = include_str!("../../fixtures/parity-units/python_yaml.json");

/// Tags, and a value that holds itself, that PyYAML reads and this port refuses.
const UNSUPPORTED: [&str; 4] = [
    "a: !!int '3'",
    "a: !!set {b}",
    "a: !!binary aGk=",
    "a: &x {b: *x}",
];

fn in_map(value: Node) -> Node {
    Node::map(Fields::from([("value".into(), value)]))
}

/// What `text` is once it was read and written, or nothing if it is refused.
fn reload(text: &str) -> Value {
    load(text).map_or(Value::Null, |node| dump(&in_map(node), Style::Safe).into())
}

#[test]
fn documents_load_as_pyyaml_loads_them() {
    let recorded = read_fixture(RECORDED);
    let mut different = Vec::new();
    for (text, expected) in recorded["loaded"].as_object().unwrap() {
        let unsupported = UNSUPPORTED.contains(&text.as_str());
        let expected = if unsupported {
            &Value::Null
        } else {
            &expected["dumped"]
        };
        let actual = reload(text);
        if actual != *expected {
            different.push(format!("{text:?}: {actual} instead of {expected}"));
        }
    }
    assert!(different.is_empty(), "{different:#?}");
}

#[test]
fn values_are_written_as_pyyaml_writes_them() {
    let recorded = read_fixture(RECORDED);
    for case in recorded["dumped"].as_array().unwrap() {
        let actual = dump(&Node::from(&case["value"]), Style::Safe);
        assert_eq!(Value::from(actual), case["text"], "{}", case["value"]);
    }
}

#[test]
fn a_replaced_value_changes_wherever_it_is_used() {
    let root = load("a: &x [1]\nb: {c: *x}\nd: &y {e: 2}\nf: *y").unwrap();
    let list = root.as_map().unwrap()["a"].clone();
    let changed = replace(&root, &list, &Node::list(vec![Node::text("n")]));
    assert_eq!(
        dump(&changed, Style::Safe),
        "a: &id001\n- n\nb:\n  c: *id001\nd: &id002\n  e: 2\nf: *id002\n"
    );
}
