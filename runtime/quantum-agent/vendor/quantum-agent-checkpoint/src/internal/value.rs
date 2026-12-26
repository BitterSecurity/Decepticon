//! Values a checkpointer stores and the errors backends return: channel values ([`CVal`]),
//! versions, the special channel names of stored writes, [`Error`].

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Serialize;
use serde::ser::{SerializeSeq, Serializer};
use serde_json::Value;

use crate::pycompat::py_str_repr;

pub type V = Arc<Value>;
/// A channel version: the step counter in the high 64 bits, a random tie-breaker in the low 64
/// (upstream's `"{n:032}.{random}"`): two branches forked from one checkpoint never reuse a
/// version, so their stored values never collide. Ordering is by counter first.
pub type Version = u128;

/// The counter part of a version (what upstream compares and the trace reports).
pub fn version_n(v: Version) -> u64 {
    (v >> 64) as u64
}

/// `get_next_version(max)`: counter + 1, fresh tie-breaker.
pub fn next_version(max: Version) -> Version {
    let rand = (fast_rand() % 10_000_000_000_000_000) as u128;
    ((((max >> 64) as u64 + 1) as u128) << 64) | rand
}

/// A cheap per-thread random number (xorshift64*, seeded once from the OS).
pub fn fast_rand() -> u64 {
    use std::cell::Cell;
    thread_local! {
        static S: Cell<u64> = Cell::new((uuid::Uuid::new_v4().as_u128() as u64) | 1);
    }
    S.with(|s| {
        let mut x = s.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        s.set(x);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    })
}

/// The stored form of a version, as upstream writes it.
pub fn version_str(v: Version) -> String {
    format!("{:032}.0.{:016}", version_n(v), v as u64)
}

/// Parse a stored version (`"n.0.frac"`, or a bare integer from older data).
pub fn version_parse(s: &str) -> Version {
    let mut it = s.split('.');
    let n: u64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let f: u64 = it.skip(1).last().and_then(|x| x.parse().ok()).unwrap_or(0);
    ((n as u128) << 64) | f as u128
}

/// Special channels of stored writes (`langgraph.checkpoint.serde.types`).
pub const TASKS: &str = "__pregel_tasks";
pub const INTERRUPT: &str = "__interrupt__";
pub const RESUME: &str = "__resume__";
pub const ERROR: &str = "__error__";
pub const SCHEDULED: &str = "__scheduled__";

/// A channel value. Lists written by list reducers are kept as shared elements so a
/// reducer step copies pointers, not message bodies (as Python's `list.copy()`).
#[derive(Clone, Debug)]
pub enum CVal {
    One(V),
    Seq(Arc<Vec<V>>),
}

impl CVal {
    pub fn json(v: Value) -> Self {
        CVal::One(Arc::new(v))
    }
    pub fn to_value(&self) -> Value {
        match self {
            CVal::One(v) => (**v).clone(),
            CVal::Seq(s) => Value::Array(s.iter().map(|x| (**x).clone()).collect()),
        }
    }
    #[doc(hidden)]
    pub fn as_one(&self) -> Option<&Value> {
        match self {
            CVal::One(v) => Some(v),
            CVal::Seq(_) => None,
        }
    }
    /// Elements of a list value (a written list, or a list reducer's value).
    pub fn elements(&self) -> Option<Vec<V>> {
        match self {
            CVal::Seq(s) => Some((**s).clone()),
            CVal::One(v) => match &**v {
                Value::Array(a) => Some(a.iter().map(|x| Arc::new(x.clone())).collect()),
                _ => None,
            },
        }
    }
}

impl Serialize for CVal {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            CVal::One(v) => v.serialize(s),
            CVal::Seq(xs) => {
                let mut q = s.serialize_seq(Some(xs.len()))?;
                for x in xs.iter() {
                    q.serialize_element(&**x)?;
                }
                q.end()
            }
        }
    }
}

/// A JSON value as a channel value: a list keeps its elements shared ([`CVal::Seq`]).
pub fn json_to_cval(v: &Value) -> CVal {
    match v {
        Value::Array(a) => CVal::Seq(Arc::new(a.iter().map(|e| Arc::new(e.clone())).collect())),
        other => CVal::json(other.clone()),
    }
}


pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

// ------------------------------------------------------------------------------ errors

/// An error from a checkpointer, store, cache or embedder: a Python exception kind and its
/// message. The engine reports it as `Fail::Py(kind, message)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    kind: &'static str,
    message: String,
}

impl Error {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Error {
            kind,
            message: message.into(),
        }
    }

    /// The exception class name (`OperationalError`, `NotImplementedError`, …).
    pub fn kind(&self) -> &'static str {
        self.kind
    }

    /// `str(exception)`: the message.
    pub fn str_py(&self) -> &str {
        &self.message
    }

    /// `repr(exception)`.
    pub fn repr(&self) -> String {
        format!("{}({})", self.kind, py_str_repr(&self.message))
    }

    pub fn into_parts(self) -> (&'static str, String) {
        (self.kind, self.message)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for Error {}

pub fn fail(kind: &'static str, msg: impl Into<String>) -> Error {
    Error::new(kind, msg)
}
