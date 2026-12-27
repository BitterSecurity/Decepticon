use std::collections::BTreeMap;

use super::Node;
use crate::internal::platform::go::Error;

/// A Go type that a JSON value can be decoded into.
pub trait GoValue: Default {
    /// The type as Go's `reflect` prints it in error messages.
    fn go_type() -> String;

    /// Decodes over the present value: a repeated key adds to the first one.
    fn merge(&mut self, node: &Node, path: &str) -> Result<(), Error>;
}

/// `json.RawMessage`: the undecoded value, `None` when the key is absent.
#[derive(Debug, Default)]
pub struct RawMessage(pub Option<Node>);

pub fn mismatch<T: GoValue>(node: &Node, path: &str) -> Error {
    let kind = match node {
        Node::Null => "null",
        Node::Bool(_) => "bool",
        Node::Number(_) => "number",
        Node::String(_) => "string",
        Node::Array(_) => "array",
        Node::Object(_) => "object",
    };
    mismatched_value::<T>(kind, path)
}

fn mismatched_value<T: GoValue>(value: &str, path: &str) -> Error {
    let last = path.rsplit('.').next().unwrap_or_default();
    let target = if !path.contains('.') {
        "Go value".to_owned()
    } else if last.bytes().all(|c| c.is_ascii_digit()) {
        path.to_owned()
    } else {
        format!("Go struct field {path}")
    };
    let wanted = T::go_type();
    Error::new(format!(
        "json: cannot unmarshal {value} into {target} of type {wanted}"
    ))
}

impl GoValue for RawMessage {
    fn go_type() -> String {
        "jsontext.Value".to_owned()
    }

    fn merge(&mut self, node: &Node, _path: &str) -> Result<(), Error> {
        self.0 = Some(node.clone());
        Ok(())
    }
}

impl GoValue for String {
    fn go_type() -> String {
        "string".to_owned()
    }

    fn merge(&mut self, node: &Node, path: &str) -> Result<(), Error> {
        match node {
            Node::Null => {}
            Node::String(text) => self.clone_from(text),
            _ => return Err(mismatch::<Self>(node, path)),
        }
        Ok(())
    }
}

impl GoValue for bool {
    fn go_type() -> String {
        "bool".to_owned()
    }

    fn merge(&mut self, node: &Node, path: &str) -> Result<(), Error> {
        match node {
            Node::Null => {}
            Node::Bool(value) => *self = *value,
            _ => return Err(mismatch::<Self>(node, path)),
        }
        Ok(())
    }
}

macro_rules! go_integer {
    ($($rust:ty = $go:literal),*) => {
        $(impl GoValue for $rust {
            fn go_type() -> String {
                $go.to_owned()
            }

            fn merge(&mut self, node: &Node, path: &str) -> Result<(), Error> {
                match node {
                    Node::Null => {}
                    Node::Number(text) => {
                        *self = text
                            .parse()
                            .map_err(|_| mismatched_value::<Self>(&format!("number {text}"), path))?;
                    }
                    _ => return Err(mismatch::<Self>(node, path)),
                }
                Ok(())
            }
        })*
    };
}

go_integer!(i64 = "int", u32 = "uint32", u64 = "uint64");

impl<T: GoValue> GoValue for Vec<T> {
    fn go_type() -> String {
        format!("[]{}", T::go_type())
    }

    fn merge(&mut self, node: &Node, path: &str) -> Result<(), Error> {
        match node {
            Node::Null => self.clear(),
            Node::Array(items) => {
                self.resize_with(items.len(), T::default);
                for (index, (value, item)) in self.iter_mut().zip(items).enumerate() {
                    value.merge(item, &format!("{path}.{index}"))?;
                }
            }
            _ => return Err(mismatch::<Self>(node, path)),
        }
        Ok(())
    }
}

/// A map: a repeated key replaces the first value, unlike in a struct.
impl<T: GoValue> GoValue for BTreeMap<String, T> {
    fn go_type() -> String {
        format!("map[string]{}", T::go_type())
    }

    fn merge(&mut self, node: &Node, path: &str) -> Result<(), Error> {
        match node {
            Node::Null => self.clear(),
            Node::Object(members) => {
                for (key, item) in members {
                    let mut value = T::default();
                    value.merge(item, &format!("{path}.{key}"))?;
                    self.insert(key.clone(), value);
                }
            }
            _ => return Err(mismatch::<Self>(node, path)),
        }
        Ok(())
    }
}

/// A pointer: `null` clears it.
impl<T: GoValue> GoValue for Option<T> {
    fn go_type() -> String {
        T::go_type()
    }

    fn merge(&mut self, node: &Node, path: &str) -> Result<(), Error> {
        if *node == Node::Null {
            *self = None;
            return Ok(());
        }
        self.get_or_insert_default().merge(node, path)
    }
}

/// Go also folds the two characters whose simple case folding is ASCII.
pub fn same_key(key: &str, name: &str) -> bool {
    let fold = |c: char| match c {
        '\u{17f}' => 's',
        '\u{212a}' => 'k',
        c => c.to_ascii_lowercase(),
    };
    key.chars().map(fold).eq(name.chars().map(fold))
}

/// Declares a struct with a Go field name and JSON key for each field. Without a
/// Go type name it prints as an anonymous struct.
macro_rules! go_struct {
    ($(#[$meta:meta])* $vis:vis struct $name:ident $(= $go:literal)? {
        $($field_vis:vis $field:ident: $type:ty = $go_field:literal, $key:literal;)*
    }) => {
        $(#[$meta])*
        #[derive(Debug, Default)]
        $vis struct $name {
            $($field_vis $field: $type,)*
        }

        impl $crate::internal::platform::gojson::GoValue for $name {
            fn go_type() -> String {
                let named: Option<&str> = None$(.or(Some($go)))?;
                if let Some(name) = named {
                    return name.to_owned();
                }
                let fields = [$(format!(
                    "{} {} \"json:\\\"{}\\\"\"",
                    $go_field,
                    <$type as $crate::internal::platform::gojson::GoValue>::go_type(),
                    $key
                )),*];
                format!("struct {{ {} }}", fields.join("; "))
            }

            fn merge(
                &mut self,
                node: &$crate::internal::platform::gojson::Node,
                path: &str,
            ) -> ::std::result::Result<(), $crate::internal::platform::go::Error> {
                use $crate::internal::platform::gojson::{Node, mismatch, same_key};
                let members = match node {
                    Node::Null => return Ok(()),
                    Node::Object(members) => members,
                    _ => return Err(mismatch::<Self>(node, path)),
                };
                for (key, value) in members {
                    $(if same_key(key, $key) {
                        let path = format!("{path}.{}", $key);
                        $crate::internal::platform::gojson::GoValue::merge(
                            &mut self.$field, value, &path,
                        )?;
                        continue;
                    })*
                }
                Ok(())
            }
        }
    };
}
pub(crate) use go_struct;
