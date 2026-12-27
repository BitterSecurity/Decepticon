//! YAML values whose lists and maps keep an identity, as Python objects do.
//!
//! PyYAML writes the second use of one object as an alias, so a value that two
//! places share must stay one object here too.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use indexmap::{Equivalent, IndexMap};
use serde_json::{Map, Value};

use crate::python_tool::type_name;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Node {
    /// `None`, a boolean, an integer or text, or a number of a JSON file.
    Scalar(Value),
    /// A value that JSON lacks, with the text that YAML has for it.
    Plain {
        yaml: String,
        type_name: &'static str,
    },
    List(Rc<Vec<Node>>),
    Map(Rc<Fields>),
}

/// The key of a map. Text looks up the text keys.
#[derive(Clone, Debug)]
pub(crate) enum Key {
    Text(String),
    /// Any other scalar: its text in YAML and its Python `str()`.
    Other {
        yaml: String,
        text: String,
    },
}

pub(crate) type Fields = IndexMap<Key, Node>;

/// The text that equal keys share: in Python `1`, `1.0` and `True` are one key.
fn canonical(yaml: &str) -> String {
    match yaml {
        "true" => return "1".into(),
        "false" => return "0".into(),
        _ => {}
    }
    let is_whole = |number: &f64| number.fract() == 0.0 && number.abs() < 1e18;
    match yaml.parse::<f64>().ok().filter(is_whole) {
        Some(number) if yaml.parse::<i128>().is_err() => (number as i64).to_string(),
        _ => yaml.into(),
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(one), Self::Text(other)) => one == other,
            (Self::Other { yaml: one, .. }, Self::Other { yaml: other, .. }) => {
                canonical(one) == canonical(other)
            }
            _ => false,
        }
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Text(text) => text.hash(state),
            Self::Other { yaml, .. } => canonical(yaml).hash(state),
        }
    }
}

impl Equivalent<Key> for str {
    fn equivalent(&self, key: &Key) -> bool {
        matches!(key, Key::Text(text) if text == self)
    }
}

impl From<&str> for Key {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}

impl From<String> for Key {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl Key {
    /// Python `str(key)`.
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Text(text) | Self::Other { text, .. } => text,
        }
    }
}

impl Node {
    pub(crate) fn text(value: impl Into<String>) -> Self {
        Self::Scalar(Value::String(value.into()))
    }

    pub(crate) fn map(fields: Fields) -> Self {
        Self::Map(Rc::new(fields))
    }

    pub(crate) fn list(items: Vec<Self>) -> Self {
        Self::List(Rc::new(items))
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Scalar(Value::String(text)) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn as_map(&self) -> Option<&Rc<Fields>> {
        match self {
            Self::Map(fields) => Some(fields),
            _ => None,
        }
    }

    pub(crate) fn as_list(&self) -> Option<&Rc<Vec<Self>>> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    /// Python `type(value).__name__`.
    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Self::Scalar(value) => type_name(value),
            Self::Plain { type_name, .. } => type_name,
            Self::List(_) => "list",
            Self::Map(_) => "dict",
        }
    }

    /// Where the list or map is; scalars have no identity.
    pub(super) fn identity(&self) -> Option<usize> {
        match self {
            Self::Scalar(_) | Self::Plain { .. } => None,
            Self::List(items) => Some(Rc::as_ptr(items) as usize),
            Self::Map(fields) => Some(Rc::as_ptr(fields) as usize),
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::Scalar(value) => value.clone(),
            Self::Plain { yaml, .. } => Value::String(yaml.clone()),
            Self::List(items) => items.iter().map(Self::to_json).collect(),
            Self::Map(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(name, item)| (name.text().to_owned(), item.to_json()))
                    .collect::<Map<_, _>>(),
            ),
        }
    }
}

impl From<&Value> for Node {
    fn from(value: &Value) -> Self {
        match value {
            Value::Array(items) => Self::list(items.iter().map(Self::from).collect()),
            Value::Object(map) => Self::map(fields(map)),
            scalar => Self::Scalar(scalar.clone()),
        }
    }
}

pub(crate) fn fields(map: &Map<String, Value>) -> Fields {
    map.iter()
        .map(|(name, item)| (name.clone().into(), Node::from(item)))
        .collect()
}

/// `root` after its list or map `old` changed to `new`, wherever it is used.
///
/// Python changes a list or dict in place, which every alias of it sees.
pub(crate) fn replace(root: &Node, old: &Node, new: &Node) -> Node {
    let mut changed = HashMap::new();
    if let Some(id) = old.identity() {
        changed.insert(id, new.clone());
    }
    rebuild(root, &mut changed)
}

/// Whether `rebuild` left `old` as it was.
fn is_same(old: &Node, new: &Node) -> bool {
    old.identity() == new.identity()
}

/// Parts without a change stay the same objects.
fn rebuild(node: &Node, changed: &mut HashMap<usize, Node>) -> Node {
    let Some(id) = node.identity() else {
        return node.clone();
    };
    if let Some(done) = changed.get(&id) {
        return done.clone();
    }
    let rebuilt = match node {
        Node::List(items) => {
            let new: Vec<_> = items.iter().map(|item| rebuild(item, changed)).collect();
            let same = items.iter().zip(&new).all(|(item, new)| is_same(item, new));
            if same { node.clone() } else { Node::list(new) }
        }
        Node::Map(fields) => {
            let new: Vec<_> = fields.values().map(|item| rebuild(item, changed)).collect();
            let same = fields
                .values()
                .zip(&new)
                .all(|(item, new)| is_same(item, new));
            if same {
                node.clone()
            } else {
                Node::map(fields.keys().cloned().zip(new).collect())
            }
        }
        scalar => scalar.clone(),
    };
    changed.insert(id, rebuilt.clone());
    rebuilt
}
