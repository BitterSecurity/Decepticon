//! `JsonPlusSerializer`'s msgpack format (`checkpoint/serde/jsonplus.py`), on JSON values.
//!
//! Reading follows upstream's JSON view of extension types (`_msgpack_ext_hook_to_json`): a
//! constructor/method/pydantic payload becomes its argument (`UUID` its dashed form), with two
//! framework types mapped to the engine's forms — `Interrupt` → `{"value", "id"}`, `Send` →
//! `{"send", "arg"}`. Unknown extension types become `{"$ext": code, "b64": payload}` and are
//! written back byte for byte.
//!
//! Writing puts those types back as upstream's extensions, so Python reads its own objects:
//! interrupt writes as `Interrupt`, `TASKS` values as `Send`, and message dicts (`type` +
//! `content`) as LangChain message models.

use serde_json::{Map, Number, Value};

use crate::value::{INTERRUPT, TASKS};

const EXT_CONSTRUCTOR_SINGLE_ARG: i8 = 0;
const EXT_CONSTRUCTOR_POS_ARGS: i8 = 1;
const EXT_CONSTRUCTOR_KW_ARGS: i8 = 2;
const EXT_METHOD_SINGLE_ARG: i8 = 3;
const EXT_PYDANTIC_V1: i8 = 4;
const EXT_PYDANTIC_V2: i8 = 5;
/// `_DeltaSnapshot(value)`.
pub const EXT_DELTA_SNAPSHOT: i8 = 7;

/// LangChain message classes by their `type` field.
fn message_class(t: &str) -> Option<(&'static str, &'static str)> {
    Some(match t {
        "human" => ("langchain_core.messages.human", "HumanMessage"),
        "ai" => ("langchain_core.messages.ai", "AIMessage"),
        "system" => ("langchain_core.messages.system", "SystemMessage"),
        "tool" => ("langchain_core.messages.tool", "ToolMessage"),
        "function" => ("langchain_core.messages.function", "FunctionMessage"),
        "chat" => ("langchain_core.messages.chat", "ChatMessage"),
        "remove" => ("langchain_core.messages.modifier", "RemoveMessage"),
        "AIMessageChunk" => ("langchain_core.messages.ai", "AIMessageChunk"),
        "HumanMessageChunk" => ("langchain_core.messages.human", "HumanMessageChunk"),
        "SystemMessageChunk" => ("langchain_core.messages.system", "SystemMessageChunk"),
        "ToolMessageChunk" => ("langchain_core.messages.tool", "ToolMessageChunk"),
        "ChatMessageChunk" => ("langchain_core.messages.chat", "ChatMessageChunk"),
        "FunctionMessageChunk" => ("langchain_core.messages.function", "FunctionMessageChunk"),
        _ => return None,
    })
}

// ------------------------------------------------------------------------------ decode

/// msgpack bytes → JSON, read straight into the JSON tree (no intermediate msgpack tree;
/// extension payloads are moved out, not cloned). Malformed input reads as null.
pub fn decode(bytes: &[u8]) -> Value {
    let mut r = Reader { b: bytes, i: 0 };
    r.value().unwrap_or(Value::Null)
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.i..self.i.checked_add(n)?)?;
        self.i += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }
    fn be<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N).map(|s| s.try_into().unwrap())
    }
    fn len(&mut self, n: usize) -> Option<usize> {
        Some(match n {
            1 => self.u8()? as usize,
            2 => u16::from_be_bytes(self.be()?) as usize,
            _ => u32::from_be_bytes(self.be()?) as usize,
        })
    }
    fn str(&mut self, n: usize) -> Option<Value> {
        let s = self.take(n)?;
        Some(Value::String(match std::str::from_utf8(s) {
            Ok(t) => t.to_string(),
            Err(_) => String::new(),
        }))
    }
    fn array(&mut self, n: usize) -> Option<Value> {
        let mut v = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            v.push(self.value()?);
        }
        Some(Value::Array(v))
    }
    fn map(&mut self, n: usize) -> Option<Value> {
        let mut m = Map::with_capacity(n.min(4096));
        for _ in 0..n {
            let key = match self.value()? {
                Value::String(s) => s,
                x => x.to_string(),
            };
            let v = self.value()?;
            m.insert(key, v);
        }
        Some(Value::Object(m))
    }
    fn ext(&mut self, n: usize) -> Option<Value> {
        let code = self.u8()? as i8;
        let data = self.take(n)?;
        Some(ext_to_json(code, data))
    }
    fn value(&mut self) -> Option<Value> {
        let m = self.u8()?;
        Some(match m {
            0x00..=0x7f => Value::from(m as i64),
            0x80..=0x8f => return self.map((m & 0x0f) as usize),
            0x90..=0x9f => return self.array((m & 0x0f) as usize),
            0xa0..=0xbf => return self.str((m & 0x1f) as usize),
            0xc0 => Value::Null,
            0xc2 => Value::Bool(false),
            0xc3 => Value::Bool(true),
            0xc4..=0xc6 => {
                let n = self.len(1 << (m - 0xc4))?;
                serde_json::json!({"$bytes": super::b64(self.take(n)?)})
            }
            0xc7..=0xc9 => {
                let n = self.len(1 << (m - 0xc7))?;
                return self.ext(n);
            }
            0xca => Number::from_f64(f32::from_be_bytes(self.be()?) as f64).map_or(Value::Null, Value::Number),
            0xcb => Number::from_f64(f64::from_be_bytes(self.be()?)).map_or(Value::Null, Value::Number),
            0xcc => Value::from(self.u8()? as u64),
            0xcd => Value::from(u16::from_be_bytes(self.be()?) as u64),
            0xce => Value::from(u32::from_be_bytes(self.be()?) as u64),
            0xcf => Value::from(u64::from_be_bytes(self.be()?)),
            0xd0 => Value::from(self.u8()? as i8 as i64),
            0xd1 => Value::from(i16::from_be_bytes(self.be()?) as i64),
            0xd2 => Value::from(i32::from_be_bytes(self.be()?) as i64),
            0xd3 => Value::from(i64::from_be_bytes(self.be()?)),
            0xd4..=0xd8 => return self.ext(1 << (m - 0xd4)),
            0xd9..=0xdb => {
                let n = self.len(1 << (m - 0xd9))?;
                return self.str(n);
            }
            0xdc | 0xdd => {
                let n = self.len(if m == 0xdc { 2 } else { 4 })?;
                return self.array(n);
            }
            0xde | 0xdf => {
                let n = self.len(if m == 0xde { 2 } else { 4 })?;
                return self.map(n);
            }
            0xe0..=0xff => Value::from(m as i8 as i64),
            0xc1 => return None,
        })
    }
}

/// `_msgpack_ext_hook_to_json`, with `Interrupt` and `Send` in the engine's forms.
fn ext_to_json(code: i8, data: &[u8]) -> Value {
    let opaque = || serde_json::json!({"$ext": code, "b64": super::b64(data)});
    if code == EXT_DELTA_SNAPSHOT {
        return serde_json::json!({"$delta_snapshot": decode(data)});
    }
    if !(EXT_CONSTRUCTOR_SINGLE_ARG..=EXT_PYDANTIC_V2).contains(&code) {
        return opaque();
    }
    let mut tup = match decode(data) {
        Value::Array(t) if t.len() >= 3 => t,
        _ => return opaque(),
    };
    let arg = tup.swap_remove(2);
    let (module, name) = (tup[0].as_str().unwrap_or_default(), tup[1].as_str().unwrap_or_default());
    match (code, module, name) {
        (EXT_CONSTRUCTOR_SINGLE_ARG, "uuid", "UUID") => match arg.as_str() {
            Some(h) if h.len() == 32 => Value::String(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])),
            _ => arg,
        },
        (EXT_CONSTRUCTOR_POS_ARGS, "langgraph.types", "Send") => {
            let mut args = match arg {
                Value::Array(a) => a.into_iter(),
                _ => Vec::new().into_iter(),
            };
            let mut m = Map::new();
            m.insert("send".into(), args.next().unwrap_or(Value::Null));
            m.insert("arg".into(), args.next().unwrap_or(Value::Null));
            if let Some(t) = args.next() {
                m.insert("timeout".into(), t);
            }
            Value::Object(m)
        }
        (EXT_CONSTRUCTOR_KW_ARGS, "langgraph.types", "Interrupt") => {
            let mut kw = match arg {
                Value::Object(o) => o,
                _ => Map::new(),
            };
            let mut i = serde_json::json!({"value": kw.remove("value").unwrap_or(Value::Null), "id": kw.remove("id").unwrap_or(Value::Null)});
            if let Some(s) = kw.remove("response_schema").filter(|s| !s.is_null()) {
                i["response_schema"] = s;
            }
            i
        }
        (EXT_CONSTRUCTOR_SINGLE_ARG | EXT_CONSTRUCTOR_POS_ARGS | EXT_CONSTRUCTOR_KW_ARGS | EXT_METHOD_SINGLE_ARG, _, _)
        | (EXT_PYDANTIC_V1 | EXT_PYDANTIC_V2, _, _) => arg,
        _ => opaque(),
    }
}

// ------------------------------------------------------------------------------ encode

/// What a value is, for its extension types.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hint {
    Plain,
    /// A list of interrupts (an `INTERRUPT` write).
    Interrupts,
    /// A `Send` (a `TASKS` write) or a list of them (the `TASKS` channel).
    Sends,
    /// A barrier's seen names (a `set`), or `[seen, finished]`.
    Barrier,
}

fn hint_of(channel: &str) -> Hint {
    match channel {
        INTERRUPT => Hint::Interrupts,
        TASKS => Hint::Sends,
        c if c.starts_with("join:") => Hint::Barrier,
        _ => Hint::Plain,
    }
}

/// `set(names)`: `("builtins", "set", tuple)`.
fn write_set(out: &mut Vec<u8>, names: &[Value]) {
    ext_with(out, EXT_CONSTRUCTOR_SINGLE_ARG, |p| {
        rmp::encode::write_array_len(p, 3).expect("array");
        rmp::encode::write_str(p, "builtins").expect("str");
        rmp::encode::write_str(p, "set").expect("str");
        rmp::encode::write_array_len(p, names.len() as u32).expect("array");
        for n in names {
            write(p, n, Hint::Plain);
        }
    });
}

/// Encode a channel's value or write as upstream would.
pub fn encode_channel(channel: &str, v: &Value) -> Vec<u8> {
    let hint = hint_of(channel);
    let mut out = Vec::new();
    write(&mut out, v, hint);
    out
}

/// Encode an engine value for `channel` (a sequence value is a msgpack list).
pub fn encode_cval(channel: &str, v: &crate::value::CVal) -> Vec<u8> {
    let mut out = Vec::new();
    encode_cval_into(&mut out, channel, v);
    out
}

/// [`encode_cval`] appended to `out` (a saver's document buffer: no per-value buffer to copy).
pub fn encode_cval_into(out: &mut Vec<u8>, channel: &str, v: &crate::value::CVal) {
    use crate::value::CVal;
    let hint = hint_of(channel);
    let out = &mut *out;
    match v {
        CVal::One(x) => write(out, x, hint),
        CVal::Seq(items) if hint == Hint::Sends => {
            rmp::encode::write_array_len(out, items.len() as u32).expect("array");
            for x in items.iter() {
                write(out, x, Hint::Sends);
            }
        }
        // short lists encode faster than the cache lookups, and are not worth the cache memory
        CVal::Seq(items) if items.len() < 8 => {
            rmp::encode::write_array_len(out, items.len() as u32).expect("array");
            for x in items.iter() {
                write(out, x, Hint::Plain);
            }
        }
        CVal::Seq(items) => {
            rmp::encode::write_array_len(out, items.len() as u32).expect("array");
            write_cached(out, items, std::sync::Arc::strong_count(items) > 1);
        }
    }
}

/// Encoded bytes of list elements, keyed by the element's address (the `Weak` keeps the address
/// from being reused while the entry exists). A reducer list (e.g. a message history) shares its
/// elements between versions, so each checkpoint re-encodes only what is new.
type EncCache = (rustc_hash::FxHashMap<usize, (std::sync::Weak<Value>, std::sync::Arc<[u8]>)>, usize);
/// Entries the cache may hold before dead ones (elements no list holds any more) are swept: twice
/// the live entries of the last sweep, at least this many. The floor bounds the garbage of lists
/// that are encoded once and dropped (each dead entry keeps its encoded bytes, ~0.5 KB for a
/// message): 1024 kept ~0.8 MB of it, a peak the process then held as resident pages.
const ENC_CACHE_FLOOR: usize = 256;
static ENC_CACHE: std::sync::LazyLock<std::sync::Mutex<EncCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new((rustc_hash::FxHashMap::default(), ENC_CACHE_FLOOR)));

/// Elements [`write_cached`] encodes before it sizes its buffer for the rest of the list.
const SIZE_PROBE: usize = 8;

/// `shared`: another owner holds the list itself (a channel and the checkpoint that snapshots
/// it). A new element is cached only when the list or the element is shared: an element only
/// this unshared list holds dies with it and no later list version can meet it again, so its
/// entry would be garbage (bytes held until the next sweep: SERDE minor faults).
fn write_cached(out: &mut Vec<u8>, items: &[crate::value::V], shared: bool) {
    use std::sync::Arc;
    // dicts only (messages and other records); scalars encode faster than a lookup
    let mut parts: Vec<Option<Arc<[u8]>>> = Vec::with_capacity(items.len());
    {
        let g = ENC_CACHE.lock().unwrap();
        for x in items {
            let hit = x.is_object().then(|| g.0.get(&(Arc::as_ptr(x) as usize))).flatten();
            parts.push(hit.filter(|(w, _)| w.upgrade().is_some_and(|a| Arc::ptr_eq(&a, x))).map(|(_, b)| b.clone()));
        }
    }
    // a string's size is known (header + bytes); other misses are guessed
    let guess = |x: &Value| match x {
        Value::String(s) => s.len() + 5,
        _ => 64,
    };
    let sizes: Vec<usize> = items.iter().zip(&parts).map(|(x, p)| p.as_ref().map_or_else(|| guess(x), |b| b.len())).collect();
    out.reserve(sizes.iter().sum());
    let start = out.len();
    let mut fresh: Vec<(usize, std::sync::Weak<Value>, Arc<[u8]>)> = Vec::new();
    for (i, (x, p)) in items.iter().zip(parts).enumerate() {
        // the first elements show how far the guesses are off: the rest is sized from them once
        // (a list of new records otherwise grew by doubling, each step copying the buffer)
        if i == SIZE_PROBE {
            let (guessed, written) = (sizes[..i].iter().sum::<usize>(), out.len() - start);
            if written > guessed {
                let rest = sizes[i..].iter().sum::<usize>() * written / guessed.max(1);
                out.reserve(rest + rest / 8 + 32);
            }
        }
        match p {
            Some(b) => out.extend_from_slice(&b),
            None if x.is_object() => {
                // written in place; the cache gets its own exact-size copy (no growing
                // per-element buffer copied twice)
                let at = out.len();
                write(out, x, Hint::Plain);
                if shared || Arc::strong_count(x) > 1 {
                    fresh.push((Arc::as_ptr(x) as usize, Arc::downgrade(x), Arc::from(&out[at..])));
                }
            }
            None => write(out, x, Hint::Plain),
        }
    }
    if !fresh.is_empty() {
        let mut g = ENC_CACHE.lock().unwrap();
        for (k, w, b) in fresh {
            g.0.insert(k, (w, b));
        }
        if g.0.len() > g.1 {
            g.0.retain(|_, (w, _)| w.strong_count() > 0);
            g.1 = (g.0.len() * 2).max(ENC_CACHE_FLOOR);
        }
    }
}

/// Encode a plain value (messages still become message models).
pub fn encode(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write(&mut out, v, Hint::Plain);
    out
}

fn ext(out: &mut Vec<u8>, code: i8, payload: &[u8]) {
    rmp::encode::write_ext_meta(out, payload.len() as u32, code).expect("ext");
    out.extend_from_slice(payload);
}

/// An extension whose payload `body` writes straight into `out`: room for the largest header
/// first, then the header shrunk to the minimal form (as `write_ext_meta` picks it) and the
/// payload moved up. No payload buffer of its own.
fn ext_with(out: &mut Vec<u8>, code: i8, body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend_from_slice(&[0; 6]);
    body(out);
    let len = out.len() - start - 6;
    let mut h: Vec<u8> = Vec::with_capacity(6);
    rmp::encode::write_ext_meta(&mut h, len as u32, code).expect("ext");
    let shift = 6 - h.len();
    out[start..start + h.len()].copy_from_slice(&h);
    if shift > 0 {
        out.copy_within(start + 6.., start + h.len());
        out.truncate(out.len() - shift);
    }
}

/// `(module, name, arg)` as a constructor extension payload, written into `out`.
fn tuple3_into(out: &mut Vec<u8>, module: &str, name: &str, arg: &Value) {
    rmp::encode::write_array_len(out, 3).expect("array");
    rmp::encode::write_str(out, module).expect("str");
    rmp::encode::write_str(out, name).expect("str");
    write(out, arg, Hint::Plain);
}


fn write(out: &mut Vec<u8>, v: &Value, hint: Hint) {
    match v {
        Value::Null => rmp::encode::write_nil(out).expect("nil"),
        Value::Bool(b) => rmp::encode::write_bool(out, *b).expect("bool"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                rmp::encode::write_sint(out, i).expect("int");
            } else if let Some(u) = n.as_u64() {
                rmp::encode::write_uint(out, u).expect("uint");
            } else {
                rmp::encode::write_f64(out, n.as_f64().unwrap_or(0.0)).expect("float");
            }
        }
        Value::String(s) => rmp::encode::write_str(out, s).expect("str"),
        Value::Array(a) => match hint {
            Hint::Barrier if a.iter().all(Value::is_string) => write_set(out, a),
            Hint::Barrier => {
                // `(seen, finished)`
                rmp::encode::write_array_len(out, a.len() as u32).expect("array");
                for x in a {
                    match x {
                        Value::Array(names) => write_set(out, names),
                        other => write(out, other, Hint::Plain),
                    }
                }
            }
            Hint::Interrupts => {
                rmp::encode::write_array_len(out, a.len() as u32).expect("array");
                for x in a {
                    write_interrupt(out, x);
                }
            }
            _ => {
                rmp::encode::write_array_len(out, a.len() as u32).expect("array");
                for x in a {
                    write(out, x, if hint == Hint::Sends { Hint::Sends } else { Hint::Plain });
                }
            }
        },
        Value::Object(m) => {
            // the marker keys only on maps of their size: one or two lookups for a plain map
            match m.len() {
                2 => {
                    if let (Some(Value::Number(code)), Some(Value::String(b))) = (m.get("$ext"), m.get("b64")) {
                        ext(out, code.as_i64().unwrap_or(0) as i8, &super::unb64(b));
                        return;
                    }
                }
                1 => {
                    if let Some(Value::String(b)) = m.get("$bytes") {
                        rmp::encode::write_bin(out, &super::unb64(b)).expect("bin");
                        return;
                    }
                    if let Some(x) = m.get("$delta_snapshot") {
                        ext_with(out, EXT_DELTA_SNAPSHOT, |p| write(p, x, Hint::Plain));
                        return;
                    }
                }
                _ => {}
            }
            if hint == Hint::Interrupts {
                return write_interrupt(out, v);
            }
            if hint == Hint::Sends
                && let Some(node) = m.get("send")
            {
                let mut args = vec![node.clone(), m.get("arg").cloned().unwrap_or(Value::Null)];
                if let Some(t) = m.get("timeout").filter(|t| !t.is_null()) {
                    args.push(t.clone());
                }
                ext_with(out, EXT_CONSTRUCTOR_POS_ARGS, |p| tuple3_into(p, "langgraph.types", "Send", &Value::Array(args)));
                return;
            }
            // only message objects (`BaseMessage`: a dump has `response_metadata`, or a
            // `RemoveMessage`); a plain dict of the same shape stays a dict, as upstream stores it
            if let Some((module, name)) = m.get("type").and_then(Value::as_str).and_then(message_class)
                && m.contains_key("content")
                && (m.contains_key("response_metadata") || name == "RemoveMessage")
            {
                ext_with(out, EXT_PYDANTIC_V2, |p| {
                    rmp::encode::write_array_len(p, 4).expect("array");
                    rmp::encode::write_str(p, module).expect("str");
                    rmp::encode::write_str(p, name).expect("str");
                    write_map(p, m);
                    rmp::encode::write_str(p, "model_validate_json").expect("str");
                });
                return;
            }
            write_map(out, m);
        }
    }
}

/// A map as is (its values still get their extension types).
fn write_map(out: &mut Vec<u8>, m: &Map<String, Value>) {
    rmp::encode::write_map_len(out, m.len() as u32).expect("map");
    for (k, x) in m {
        rmp::encode::write_str(out, k).expect("key");
        write(out, x, Hint::Plain);
    }
}

/// `Interrupt(value=…, id=…)` from the engine's `{"value", "id"}`.
fn write_interrupt(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Object(m) if m.contains_key("value") && m.contains_key("id") => {
            let mut kw = serde_json::json!({"value": m["value"], "id": m["id"]});
            if let Some(s) = m.get("response_schema") {
                kw["response_schema"] = s.clone();
            }
            ext_with(out, EXT_CONSTRUCTOR_KW_ARGS, |p| tuple3_into(p, "langgraph.types", "Interrupt", &kw));
        }
        other => write(out, other, Hint::Plain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_framework_types() {
        let ints = json!([{"value": {"q": 1}, "id": "abc"}]);
        assert_eq!(decode(&encode_channel(INTERRUPT, &ints)), ints);
        let send = json!({"send": "w", "arg": {"i": 2}});
        assert_eq!(decode(&encode_channel(TASKS, &send)), send);
        let msgs = json!([{"type": "ai", "content": "hi", "id": "m1"}]);
        assert_eq!(decode(&encode(&msgs)), msgs);
        let opaque = json!({"$ext": 3, "b64": "kqZkYXRldGltZQ=="});
        assert_eq!(decode(&encode(&opaque)), opaque);
        let plain = json!({"a": [1, 2.5, "x", null, true], "b": {"value": 1, "id": 2}});
        assert_eq!(decode(&encode(&plain)), plain);
    }
}
