//! What pydantic does for a `BaseModel`: defaults, lenient reading and dumping.
//!
//! [`model!`] declares a struct whose fields are read the way pydantic reads
//! them in its default (lax) mode: `"3"` is an `int`, `"yes"` is a `bool`, a
//! number is not a `str`, and unknown fields are ignored. The structs dump
//! through `serde` with their fields in the declared order.

mod time;

use indexmap::IndexMap;
use quantum_agent_harness::prelude::Fail;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

pub use time::Timestamp;

use crate::python_tool::python_error;

/// A type that a model field can have.
pub trait Field: Sized {
    /// Reads the value, or tells what is wrong with it.
    fn read(value: &Value) -> Result<Self, String>;
}

/// Python `Model.model_validate(value)`.
///
/// The error names the first bad field only, where pydantic lists all of them.
pub fn validate<T: Field>(value: &Value) -> Result<T, Fail> {
    T::read(value).map_err(|error| python_error("ValidationError", error))
}

/// The fields of a model given as an object.
pub(crate) fn fields(value: &Value) -> Result<&Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| "Input should be a valid dictionary".into())
}

/// One field of a model, or its default when the field is absent.
pub(crate) fn field<T: Field>(
    fields: &Map<String, Value>,
    name: &str,
    default: Option<fn() -> T>,
) -> Result<T, String> {
    let name = name.trim_start_matches("r#");
    match (fields.get(name), default) {
        (Some(value), _) => T::read(value).map_err(|error| located(name, &error)),
        (None, Some(default)) => Ok(default()),
        (None, None) => Err(format!("{name}: Field required")),
    }
}

/// Puts a field name or list index in front of an error.
fn located(place: impl std::fmt::Display, error: &str) -> String {
    match error.split_once(": ") {
        Some(_) => format!("{place}.{error}"),
        None => format!("{place}: {error}"),
    }
}

/// Declares models. A field without a default is required.
macro_rules! model {
    ($($(#[$meta:meta])* $name:ident {
        $($(#[$field_meta:meta])* $field:ident: $kind:ty $(= $default:expr)?,)*
    })*) => {$(
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, serde::Serialize)]
        pub struct $name {
            $($(#[$field_meta])* pub $field: $kind,)*
        }

        impl $crate::pydantic::Field for $name {
            fn read(value: &serde_json::Value) -> Result<Self, String> {
                let fields = $crate::pydantic::fields(value)?;
                Ok(Self {
                    $($field: $crate::pydantic::field(
                        fields,
                        stringify!($field),
                        $crate::pydantic::model!(@default $kind $(, $default)?),
                    )?,)*
                })
            }
        }
    )*};
    (@default $kind:ty) => { None };
    (@default $kind:ty, $default:expr) => {{
        let default: fn() -> $kind = || $default;
        Some(default)
    }};
}

/// Lets fields have the given string enums.
macro_rules! choices {
    ($($name:ty),* $(,)?) => {$(
        impl $crate::pydantic::Field for $name {
            fn read(value: &serde_json::Value) -> Result<Self, String> {
                $crate::pydantic::choice(value)
            }
        }
    )*};
}

pub(crate) use {choices, model};

/// A member of a string enum.
pub(crate) fn choice<T: DeserializeOwned>(value: &Value) -> Result<T, String> {
    let refused = "Input should be one of the allowed values";
    if !value.is_string() {
        return Err(refused.into());
    }
    T::deserialize(value).map_err(|_| refused.into())
}

impl Field for String {
    fn read(value: &Value) -> Result<Self, String> {
        let text = value.as_str().ok_or("Input should be a valid string")?;
        Ok(text.to_owned())
    }
}

impl Field for bool {
    fn read(value: &Value) -> Result<Self, String> {
        let read = match value {
            Value::Bool(value) => Some(*value),
            Value::Number(number) => match number.as_f64() {
                Some(0.0) => Some(false),
                Some(1.0) => Some(true),
                _ => None,
            },
            Value::String(text) => match text.to_ascii_lowercase().as_str() {
                "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
                "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
                _ => None,
            },
            _ => None,
        };
        read.ok_or_else(|| "Input should be a valid boolean".into())
    }
}

/// Removes the `_` between digits, or gives `None` when one stands elsewhere.
fn without_separators(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let digit = |at: Option<usize>| {
        at.and_then(|at| bytes.get(at))
            .is_some_and(u8::is_ascii_digit)
    };
    let placed = |at: usize| digit(at.checked_sub(1)) && digit(Some(at + 1));
    text.match_indices('_')
        .all(|(at, _)| placed(at))
        .then(|| text.replace('_', ""))
}

fn int_text(text: &str) -> Option<i64> {
    let text = text.trim();
    let whole = match text.split_once('.') {
        Some((whole, zeros)) if !zeros.is_empty() && zeros.bytes().all(|byte| byte == b'0') => {
            whole
        }
        Some(_) => return None,
        None => text,
    };
    without_separators(whole)?.parse().ok()
}

impl Field for i64 {
    fn read(value: &Value) -> Result<Self, String> {
        let read = match value {
            Value::Bool(value) => Some(i64::from(*value)),
            Value::Number(number) => number.as_i64().or_else(|| {
                let number = number.as_f64()?;
                let whole = number.fract() == 0.0 && number.abs() < 9.2e18;
                whole.then_some(number as i64)
            }),
            Value::String(text) => int_text(text),
            _ => None,
        };
        read.ok_or_else(|| "Input should be a valid integer".into())
    }
}

/// An `int` with `ge=0`.
impl Field for u64 {
    fn read(value: &Value) -> Result<Self, String> {
        let refused = "Input should be greater than or equal to 0";
        u64::try_from(i64::read(value)?).map_err(|_| refused.into())
    }
}

/// An `int` with `ge=1`.
impl Field for std::num::NonZeroU64 {
    fn read(value: &Value) -> Result<Self, String> {
        let refused = "Input should be greater than or equal to 1";
        let read = u64::try_from(i64::read(value)?).ok();
        read.and_then(Self::new).ok_or_else(|| refused.into())
    }
}

/// Only finite numbers: JSON has no form for the others, which pydantic takes.
impl Field for f64 {
    fn read(value: &Value) -> Result<Self, String> {
        let read = match value {
            Value::Bool(value) => Some(f64::from(u8::from(*value))),
            Value::Number(number) => number.as_f64(),
            Value::String(text) => {
                without_separators(text.trim()).and_then(|text| text.parse().ok())
            }
            _ => None,
        };
        read.filter(|number| number.is_finite())
            .ok_or_else(|| "Input should be a valid number".into())
    }
}

impl<T: Field> Field for Option<T> {
    fn read(value: &Value) -> Result<Self, String> {
        match value {
            Value::Null => Ok(None),
            value => T::read(value).map(Some),
        }
    }
}

impl<T: Field> Field for Vec<T> {
    fn read(value: &Value) -> Result<Self, String> {
        let items = value.as_array().ok_or("Input should be a valid list")?;
        let read = |(index, item)| T::read(item).map_err(|error| located(index, &error));
        items.iter().enumerate().map(read).collect()
    }
}

impl<T: Field> Field for IndexMap<String, T> {
    fn read(value: &Value) -> Result<Self, String> {
        let read = |(name, item): (&String, _)| match T::read(item) {
            Ok(item) => Ok((name.clone(), item)),
            Err(error) => Err(located(name, &error)),
        };
        fields(value)?.iter().map(read).collect()
    }
}

/// Python `dict[str, Any]`.
impl Field for Map<String, Value> {
    fn read(value: &Value) -> Result<Self, String> {
        fields(value).cloned()
    }
}

#[cfg(test)]
mod tests;
