use std::borrow::Cow;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value};

pub mod value;
use value::*;
pub use value::{BoxFut, CVal, Error, Version, json_to_cval};
pub mod cache;
pub mod pycompat;
pub mod store;
pub mod time;

pub use indexmap;

pub mod custom;
pub mod jsonplus;
pub mod memory;
mod messages;
pub use memory::MemorySaver;

// ------------------------------------------------------------------------------ public types

/// A serialized value: `serde.dumps_typed` → `(type, bytes)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Typed {
    pub kind: Cow<'static, str>,
    pub data: Vec<u8>,
}

impl Typed {
    pub fn new(kind: impl Into<Cow<'static, str>>, data: Vec<u8>) -> Self {
        Typed {
            kind: kind.into(),
            data,
        }
    }

    /// The engine's encoding of a JSON value (`("msgpack", …)`).
    pub fn msgpack<T: Serialize + ?Sized>(v: &T) -> Self {
        Typed {
            kind: Cow::Borrowed("msgpack"),
            data: ser(v),
        }
    }

    /// An engine value of `channel`, as upstream's serializer writes it (framework types as
    /// extensions; see [`jsonplus`](crate::serde::jsonplus)).
    pub fn channel(channel: &str, v: &CVal) -> Self {
        Typed {
            kind: Cow::Borrowed("msgpack"),
            data: jsonplus::encode_cval(channel, v),
        }
    }

    /// `("empty", b"")`: a channel that has a version but no value.
    pub fn empty() -> Self {
        Typed {
            kind: Cow::Borrowed("empty"),
            data: Vec::new(),
        }
    }

    pub fn is_empty_marker(&self) -> bool {
        self.kind == "empty"
    }

    /// The value as JSON, for the engine: msgpack and JSON payloads decode; other types are
    /// kept as `{"$typed": kind, "b64": …}`.
    pub fn to_value(&self) -> Value {
        value_of(&self.kind, &self.data)
    }
}

/// [`Typed::to_value`] of a type name and bytes that need not be owned.
pub fn value_of(kind: &str, data: &[u8]) -> Value {
    let opaque = || serde_json::json!({"$typed": kind, "b64": b64(data)});
    match kind {
        "msgpack" => jsonplus::decode(data),
        "bytes" | "bytearray" => serde_json::json!({"$bytes": b64(data)}),
        "json" => serde_json::from_slice(data).unwrap_or_else(|_| opaque()),
        "null" => Value::Null,
        _ => opaque(),
    }
}

pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn unb64(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' | b'-' => 62,
        _ => 63,
    };
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|c| *c != b'=' && !c.is_ascii_whitespace())
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for c in bytes.chunks(4) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, x)| acc | (val(*x) as u32) << (18 - 6 * i));
        for i in 0..c.len().saturating_sub(1) {
            out.push((n >> (16 - 8 * i) & 0xff) as u8);
        }
    }
    out
}

// ------------------------------------------------------------------------------ serde

/// `CipherProtocol`: encrypt serialized bytes, named so the reader picks the same cipher.
pub trait Cipher: Send + Sync {
    fn encrypt(&self, plaintext: &[u8]) -> (String, Vec<u8>);
    fn decrypt(&self, name: &str, ciphertext: &[u8]) -> Result<Vec<u8>, String>;
    /// [`Cipher::encrypt`] of a buffer the caller gives up: a cipher may reuse it for the
    /// output (same bytes as `encrypt`).
    fn encrypt_owned(&self, plaintext: Vec<u8>) -> (String, Vec<u8>) {
        self.encrypt(&plaintext)
    }
    /// [`Cipher::decrypt`] of a buffer the caller gives up: a cipher may decrypt in it (same
    /// bytes as `decrypt`). On failure the buffer comes back unchanged with the error.
    fn decrypt_owned(&self, name: &str, ciphertext: Vec<u8>) -> Result<Vec<u8>, (String, Vec<u8>)> {
        self.decrypt(name, &ciphertext).map_err(|e| (e, ciphertext))
    }
}

/// Checkpoint metadata encryption at rest: the platform's structural JSON encryption of
/// `checkpoint.metadata` (model `"checkpoint"`, field `"metadata"`). The codec sees the
/// metadata the loop assembled (`source`/`step`/`parents` plus the run's extras); the
/// checkpoint's system keys are plaintext so SQL history filters keep working, the extras
/// go through the codec. [`Saver::encrypted`] applies it on the way in and out; the plain savers
/// (the OSS reference server) never encrypt metadata.
pub trait MetaCodec: Send + Sync {
    fn encrypt_meta(&self, meta: &mut Value);
    fn decrypt_meta(&self, meta: &mut Value);
}

/// `EncryptedSerializer.from_pycryptodome_aes`: AES in EAX mode, 16-byte nonce and tag,
/// stored as `nonce + tag + ciphertext` under the name "aes".
pub struct AesEax {
    key: Vec<u8>,
}

impl AesEax {
    /// A 16, 24 or 32 byte key (`QUANTUM_AGENT_AES_KEY`).
    pub fn new(key: &[u8]) -> Result<Self, String> {
        match key.len() {
            16 | 24 | 32 => Ok(AesEax { key: key.to_vec() }),
            _ => Err("QUANTUM_AGENT_AES_KEY must be 16, 24, or 32 bytes long.".into()),
        }
    }

    /// The key from `QUANTUM_AGENT_AES_KEY`.
    pub fn from_env() -> Result<Self, String> {
        let k = std::env::var("QUANTUM_AGENT_AES_KEY")
            .map_err(|_| "QUANTUM_AGENT_AES_KEY environment variable is not set.".to_string())?;
        AesEax::new(k.as_bytes())
    }
}

macro_rules! eax_with {
    ($key:expr, $f:expr) => {
        match $key.len() {
            16 => $f(eax::Eax::<aes::Aes128>::new_from_slice($key).map_err(|e| e.to_string())?),
            24 => $f(eax::Eax::<aes::Aes192>::new_from_slice($key).map_err(|e| e.to_string())?),
            _ => $f(eax::Eax::<aes::Aes256>::new_from_slice($key).map_err(|e| e.to_string())?),
        }
    };
}

impl AesEax {
    /// `nonce + tag + ciphertext` of `buf[32..]`, encrypted in place; `buf[..32]` is
    /// overwritten with the nonce and the tag. One buffer, no copies of the payload.
    fn seal_in_place(&self, buf: &mut [u8]) -> Result<(), String> {
        use eax::aead::{AeadInPlace, KeyInit};
        let nonce: [u8; 16] = uuid::Uuid::new_v4().into_bytes();
        let (head, body) = buf.split_at_mut(32);
        let tag: [u8; 16] = eax_with!(&self.key[..], |cipher: eax::Eax<_>| {
            cipher
                .encrypt_in_place_detached((&nonce).into(), b"", body)
                .map(|t| t.into())
                .map_err(|e| e.to_string())
        })?;
        head[..16].copy_from_slice(&nonce);
        head[16..].copy_from_slice(&tag);
        Ok(())
    }
}

impl Cipher for AesEax {
    fn encrypt(&self, plaintext: &[u8]) -> (String, Vec<u8>) {
        let mut out = Vec::with_capacity(32 + plaintext.len());
        out.extend_from_slice(&[0; 32]);
        out.extend_from_slice(plaintext);
        self.seal_in_place(&mut out).expect("aes-eax encrypt");
        ("aes".into(), out)
    }

    fn encrypt_owned(&self, plaintext: Vec<u8>) -> (String, Vec<u8>) {
        // the payload moves up 32 bytes in its own buffer (spare capacity of the encoder's
        // vector, or one grow) instead of being copied twice into fresh buffers
        let mut buf = plaintext;
        let n = buf.len();
        // exactly 32 more when the vector is full (an encoder that reserved the exact size, as
        // a fully cached history does): `resize` would double it, a 2x-payload block (144 KB for
        // a 100-message history) the heap then keeps as resident pages (SERDE-aes minor faults)
        buf.reserve_exact(32);
        buf.resize(n + 32, 0);
        buf.copy_within(..n, 32);
        self.seal_in_place(&mut buf).expect("aes-eax encrypt");
        ("aes".into(), buf)
    }

    fn decrypt_owned(&self, name: &str, ciphertext: Vec<u8>) -> Result<Vec<u8>, (String, Vec<u8>)> {
        use eax::aead::{AeadInPlace, KeyInit};
        if name != "aes" {
            return Err((format!("Unsupported cipher: {name}"), ciphertext));
        }
        if ciphertext.len() < 32 {
            return Err(("ciphertext too short".into(), ciphertext));
        }
        // the payload decrypts where it lies and moves down over the nonce and tag: no second
        // payload-sized buffer (a read's transient peak; checkpointer minor faults). EAX checks
        // the tag before it decrypts, so a failure leaves the buffer as it was.
        let mut buf = ciphertext;
        let r = {
            let (head, body) = buf.split_at_mut(32);
            let (nonce, tag) = head.split_at(16);
            (|| {
                eax_with!(&self.key[..], |cipher: eax::Eax<_>| {
                    cipher
                        .decrypt_in_place_detached(nonce.into(), b"", body, tag.into())
                        .map_err(|e| e.to_string())
                })
            })()
        };
        match r {
            Ok(()) => {
                buf.copy_within(32.., 0);
                buf.truncate(buf.len() - 32);
                Ok(buf)
            }
            Err(e) => Err((e, buf)),
        }
    }

    fn decrypt(&self, name: &str, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        use eax::aead::{AeadInPlace, KeyInit};
        if name != "aes" {
            return Err(format!("Unsupported cipher: {name}"));
        }
        if ciphertext.len() < 32 {
            return Err("ciphertext too short".into());
        }
        let (nonce, rest) = ciphertext.split_at(16);
        let (tag, body) = rest.split_at(16);
        let mut buf = body.to_vec();
        eax_with!(&self.key[..], |cipher: eax::Eax<_>| {
            cipher
                .decrypt_in_place_detached(nonce.into(), b"", &mut buf, tag.into())
                .map_err(|e| e.to_string())
        })?;
        Ok(buf)
    }
}

/// Key rotation (`aes-encryption` "Rotate AES keys"): the primary `QUANTUM_AGENT_AES_KEY` encrypts
/// new data; `QUANTUM_AGENT_AES_FALLBACK_KEYS` (the configured old keys) and
/// `QUANTUM_AGENT_AES_LEGACY_KEY` (untagged historical ciphertext) decrypt reads, as upstream's key
/// envelopes. Fallback-encrypted values carry an envelope header `k<1-based index>:` before the
/// `nonce+tag+ciphertext` bytes, so the reader picks the key without trying every one; a value
/// without the header is either the primary's (first try) or the legacy key's.
pub struct RotatingCipher {
    /// The current key: encrypts, and decrypts untagged ciphertext first.
    primary: AesEax,
    /// The old keys still configured for reads (`QUANTUM_AGENT_AES_FALLBACK_KEYS`, comma-separated).
    fallback: Vec<AesEax>,
    /// Decrypts untagged historical ciphertext (`QUANTUM_AGENT_AES_LEGACY_KEY`).
    legacy: Option<AesEax>,
}

impl RotatingCipher {
    /// The env contract: `QUANTUM_AGENT_AES_KEY` (required by `QUANTUM_AGENT_AES_FALLBACK_KEYS` /
    /// `QUANTUM_AGENT_AES_LEGACY_KEY` as upstream requires it for `LANGGRAPH_AES_JSON_KEYS`).
    pub fn from_env() -> Result<Self, String> {
        let key = std::env::var("QUANTUM_AGENT_AES_KEY")
            .map_err(|_| "QUANTUM_AGENT_AES_KEY environment variable is not set.".to_string())?;
        let primary = AesEax::new(key.as_bytes())?;
        let mut fallback = Vec::new();
        if let Ok(v) = std::env::var("QUANTUM_AGENT_AES_FALLBACK_KEYS") {
            for k in v.split(',').map(str::trim).filter(|k| !k.is_empty()) {
                fallback.push(
                    AesEax::new(k.as_bytes())
                        .map_err(|e| format!("QUANTUM_AGENT_AES_FALLBACK_KEYS: {e}"))?,
                );
            }
        }
        let legacy = match std::env::var("QUANTUM_AGENT_AES_LEGACY_KEY") {
            Ok(v) if !v.is_empty() => Some(
                AesEax::new(v.as_bytes())
                    .map_err(|e| format!("QUANTUM_AGENT_AES_LEGACY_KEY: {e}"))?,
            ),
            _ => None,
        };
        Ok(RotatingCipher {
            primary,
            fallback,
            legacy,
        })
    }
}

impl Cipher for RotatingCipher {
    fn encrypt(&self, plaintext: &[u8]) -> (String, Vec<u8>) {
        // the primary key encrypts new data (upstream: "Agent Server encrypts new data with
        // LANGGRAPH_AES_KEY"); the primary's own bytes carry no envelope
        self.primary.encrypt(plaintext)
    }

    fn encrypt_owned(&self, plaintext: Vec<u8>) -> (String, Vec<u8>) {
        self.primary.encrypt_owned(plaintext)
    }

    fn decrypt_owned(&self, name: &str, ciphertext: Vec<u8>) -> Result<Vec<u8>, (String, Vec<u8>)> {
        // an envelope (`k<i>:`) takes the copying path; untagged bytes (the primary's, the
        // usual case) decrypt in their own buffer, as `decrypt` tries them: primary, then legacy
        if ciphertext.first() == Some(&b'k') {
            return self.decrypt(name, &ciphertext).map_err(|e| (e, ciphertext));
        }
        match self.primary.decrypt_owned(name, ciphertext) {
            Ok(d) => Ok(d),
            Err((primary_err, buf)) => match &self.legacy {
                Some(l) => l.decrypt_owned(name, buf),
                None => Err((primary_err, buf)),
            },
        }
    }

    fn decrypt(&self, name: &str, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        // an envelope picks the key: `k<i>:` names the fallback (1-based, the order configured)
        let env = ciphertext.strip_prefix(b"k").and_then(|r| {
            r.iter().position(|&b| b == b':').and_then(|p| {
                // p is the ':' position after the 'k'; the payload starts at p + 2 of the full
                // ciphertext ('k' was stripped, the ':' itself is one more)
                std::str::from_utf8(&r[..p]).ok().and_then(|d| {
                    d.parse::<usize>()
                        .ok()
                        .filter(|n| *n >= 1)
                        .map(|n| (n, p + 2))
                })
            })
        });
        if let Some((n, hdr)) = env {
            let Some(f) = self.fallback.get(n - 1) else {
                return Err(format!(
                    "ciphertext names key {n} of QUANTUM_AGENT_AES_FALLBACK_KEYS, which is not configured"
                ));
            };
            return f.decrypt(name, &ciphertext[hdr..]);
        }
        // untagged: the primary's, or historical plaintext under the legacy key
        match self.primary.decrypt(name, ciphertext) {
            Ok(d) => Ok(d),
            Err(primary_err) => match &self.legacy {
                Some(l) => l.decrypt(name, ciphertext),
                None => Err(primary_err),
            },
        }
    }
}

/// The serializer a saver uses (`EncryptedSerializer` when it has a cipher).
#[derive(Clone, Default)]
pub struct Serde {
    pub cipher: Option<Arc<dyn Cipher>>,
}

impl Serde {
    /// Encrypt a typed value (`"{type}+{cipher}"`), when there is a cipher.
    pub fn seal(&self, t: Typed) -> Typed {
        match &self.cipher {
            Some(c) if t.kind != "empty" => {
                let (name, data) = c.encrypt_owned(t.data);
                Typed::new(format!("{}+{name}", t.kind), data)
            }
            _ => t,
        }
    }

    /// [`Serde::open`] of a value the caller gives up: decrypted in its own buffer, passed
    /// through without a copy.
    pub fn open_owned(&self, t: Typed) -> Typed {
        match (t.kind.split_once('+'), &self.cipher) {
            (Some((ty, name)), Some(c)) => {
                let ty = ty.to_string();
                let name = name.to_string();
                match c.decrypt_owned(&name, t.data) {
                    Ok(d) => Typed::new(ty, d),
                    Err((_, data)) => Typed { kind: t.kind, data },
                }
            }
            _ => t,
        }
    }

    /// Decrypt an encrypted typed value; others pass through.
    pub fn open(&self, t: &Typed) -> Typed {
        match (t.kind.split_once('+'), &self.cipher) {
            (Some((ty, name)), Some(c)) => match c.decrypt(name, &t.data) {
                Ok(d) => Typed::new(ty.to_string(), d),
                Err(_) => t.clone(),
            },
            _ => t.clone(),
        }
    }

    /// An engine value of `channel`, serialized (and encrypted).
    pub fn dump(&self, channel: &str, v: &CVal) -> Typed {
        self.seal(Typed::channel(channel, v))
    }

    /// A stored value for the engine.
    pub fn load(&self, t: &Typed) -> Value {
        if self.cipher.is_some() && t.kind.contains('+') {
            self.open(t).to_value()
        } else {
            t.to_value()
        }
    }
}

/// `config["configurable"]` of a saver call: thread, namespace, checkpoint id, and any other
/// configurable keys (merged into metadata on put), plus `config["metadata"]`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckpointConfig {
    pub thread_id: String,
    pub checkpoint_ns: String,
    pub checkpoint_id: Option<String>,
    /// The config names no namespace: `list` covers every namespace of the thread.
    pub any_ns: bool,
    pub extra: Map<String, Value>,
    pub metadata: Map<String, Value>,
}

impl CheckpointConfig {
    pub fn new(thread_id: &str, checkpoint_ns: &str, checkpoint_id: Option<&str>) -> Self {
        CheckpointConfig {
            thread_id: thread_id.into(),
            checkpoint_ns: checkpoint_ns.into(),
            checkpoint_id: checkpoint_id.map(String::from),
            ..Default::default()
        }
    }
}

/// `Checkpoint` (without `channel_values` decoding: values stay serialized).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Checkpoint {
    pub v: i64,
    pub id: String,
    pub ts: String,
    pub channel_values: IndexMap<String, Typed>,
    pub channel_versions: IndexMap<String, Value>,
    pub versions_seen: IndexMap<String, IndexMap<String, Value>>,
    pub updated_channels: Option<Vec<String>>,
    /// Any other keys of the checkpoint dict (`pending_sends`, …), kept as given.
    pub extra: Map<String, Value>,
}

/// `PendingWrite`: (task id, channel, value).
#[derive(Clone, Debug, PartialEq)]
pub struct PendingWrite {
    pub task_id: String,
    pub channel: String,
    pub value: Typed,
}

/// `CheckpointTuple`.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointTuple {
    pub config: CheckpointConfig,
    pub checkpoint: Checkpoint,
    pub metadata: Value,
    pub parent_config: Option<CheckpointConfig>,
    pub pending_writes: Vec<PendingWrite>,
}

/// `DeltaChannelHistory`: a channel's writes since its nearest stored value (`seed`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeltaHistory {
    pub writes: Vec<PendingWrite>,
    pub seed: Option<Typed>,
}

/// `prune(strategy=…)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PruneStrategy {
    /// Keep the latest checkpoint of each namespace.
    KeepLatest,
    /// Remove every checkpoint.
    Delete,
}

/// `EXCLUDED_METADATA_KEYS`.
const EXCLUDED_METADATA_KEYS: [&str; 9] = [
    "thread_id",
    "checkpoint_id",
    "checkpoint_ns",
    "checkpoint_map",
    "langgraph_step",
    "langgraph_node",
    "langgraph_triggers",
    "langgraph_path",
    "langgraph_checkpoint_ns",
];

/// `get_checkpoint_metadata(config, metadata)`: NULs stripped, plus scalar config keys.
pub fn checkpoint_metadata(config: &CheckpointConfig, metadata: &Value) -> Value {
    let strip = |v: &Value| match v {
        Value::String(s) => Value::String(s.replace('\u{0}', "")),
        other => other.clone(),
    };
    let mut out: Map<String, Value> = match metadata {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), strip(v))).collect(),
        _ => Map::new(),
    };
    merge_scalar_metadata(&mut out, &config.metadata);
    merge_scalar_metadata(&mut out, &config.extra);
    Value::Object(out)
}

/// The config loop of upstream's `get_checkpoint_metadata`: scalar values (strings without NUL)
/// under the keys `out` lacks, without `__` keys and `EXCLUDED_METADATA_KEYS`.
pub fn merge_scalar_metadata(out: &mut Map<String, Value>, obj: &Map<String, Value>) {
    for (k, v) in obj {
        if out.contains_key(k)
            || EXCLUDED_METADATA_KEYS.contains(&k.as_str())
            || k.starts_with("__")
        {
            continue;
        }
        match v {
            Value::String(s) => {
                out.insert(k.clone(), Value::String(s.replace('\u{0}', "")));
            }
            Value::Number(_) | Value::Bool(_) => {
                out.insert(k.clone(), v.clone());
            }
            _ => {}
        }
    }
}

/// `get_checkpoint_metadata(config, metadata)` (upstream's exported name).
pub fn get_checkpoint_metadata(config: &CheckpointConfig, metadata: &Value) -> Value {
    checkpoint_metadata(config, metadata)
}

/// `get_serializable_checkpoint_metadata`: [`get_checkpoint_metadata`] without `writes`.
pub fn get_serializable_checkpoint_metadata(config: &CheckpointConfig, metadata: &Value) -> Value {
    let mut m = checkpoint_metadata(config, metadata);
    if let Value::Object(o) = &mut m {
        o.shift_remove("writes");
    }
    m
}

/// `get_checkpoint_id(config)`.
pub fn get_checkpoint_id(config: &CheckpointConfig) -> Option<String> {
    config.checkpoint_id.clone()
}

/// `LATEST_VERSION` of the deprecated helpers below (upstream keeps it at 2 there).
pub const HELPERS_LATEST_VERSION: i64 = 2;

/// `empty_checkpoint()`: `v=2`, an id `uuid6(clock_seq=-2)`, no channels.
pub fn empty_checkpoint() -> Checkpoint {
    let mut extra = Map::new();
    extra.insert("pending_sends".into(), Value::Array(Vec::new()));
    Checkpoint {
        v: HELPERS_LATEST_VERSION,
        id: crate::new_ckpt_id(-2),
        ts: Ts::now().text(),
        channel_values: IndexMap::new(),
        channel_versions: IndexMap::new(),
        versions_seen: IndexMap::new(),
        updated_channels: None,
        extra,
    }
}

/// `copy_checkpoint(checkpoint)`: an independent copy (maps copied, `pending_sends` defaulted).
pub fn copy_checkpoint(c: &Checkpoint) -> Checkpoint {
    let mut out = c.clone();
    out.extra
        .entry("pending_sends")
        .or_insert_with(|| Value::Array(Vec::new()));
    out
}

/// `create_checkpoint(checkpoint, channels, step, id=None)`: the checkpoint's versions and
/// `versions_seen` with these channel values (only channels that have a version; `None`: the
/// checkpoint's own values), a new id `uuid6(clock_seq=step)` unless given, `v=2`.
pub fn create_checkpoint(
    c: &Checkpoint,
    channels: Option<&IndexMap<String, Value>>,
    step: i64,
    id: Option<&str>,
) -> Checkpoint {
    let channel_values = match channels {
        None => c.channel_values.clone(),
        Some(ch) => ch
            .iter()
            .filter(|(k, _)| c.channel_versions.contains_key(*k))
            .map(|(k, v)| (k.clone(), Typed::channel(k, &crate::json_to_cval(v))))
            .collect(),
    };
    let mut extra = Map::new();
    extra.insert(
        "pending_sends".into(),
        c.extra
            .get("pending_sends")
            .cloned()
            .unwrap_or(Value::Array(Vec::new())),
    );
    Checkpoint {
        v: HELPERS_LATEST_VERSION,
        id: id
            .map(String::from)
            .unwrap_or_else(|| crate::new_ckpt_id(step)),
        ts: Ts::now().text(),
        channel_values,
        channel_versions: c.channel_versions.clone(),
        versions_seen: c.versions_seen.clone(),
        updated_channels: None,
        extra,
    }
}

/// The engine's [`Version`] for a stored version (an int `n` is `n`; strings parse).
pub fn version_of(v: &Value) -> Version {
    match v {
        Value::Number(n) => match n.as_u64() {
            Some(i) => (i as u128) << 64,
            None => {
                let f = n.as_f64().unwrap_or(0.0);
                ((f.trunc().max(0.0) as u128) << 64) | ((f.fract() * 1e16) as u128)
            }
        },
        Value::String(s) => version_parse(s),
        _ => 0,
    }
}

/// `WRITES_IDX_MAP`: the fixed slot of a special write.
pub fn special_idx(chan: &str) -> Option<i64> {
    match chan {
        ERROR => Some(-1),
        SCHEDULED => Some(-2),
        INTERRUPT => Some(-3),
        RESUME => Some(-4),
        _ => None,
    }
}

pub fn ser<T: Serialize + ?Sized>(v: &T) -> Vec<u8> {
    rmp_serde::to_vec_named(v).expect("msgpack serialise")
}

// ------------------------------------------------------------------------------ engine types

/// A checkpoint's timestamp: taken now (kept as a number until shown), or as stored.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Ts {
    #[default]
    None,
    Micros(u64),
    Text(String),
}

impl Ts {
    pub fn now() -> Ts {
        Ts::Micros(crate::time::now_micros())
    }

    /// The ISO 8601 form (`ts`).
    pub fn text(&self) -> String {
        match self {
            Ts::None => String::new(),
            Ts::Micros(us) => crate::time::iso_from_micros(*us),
            Ts::Text(s) => s.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Ckpt {
    pub id: String,
    pub ts: Ts,
    pub versions: IndexMap<String, Version>,
    pub seen: IndexMap<String, IndexMap<String, Version>>,
    pub updated: Option<Vec<String>>,
    /// Versions read from storage whose stored form is not this side's (`version_str`):
    /// written back as they were, so a saver that joins on the version text still finds them.
    pub(crate) orig: Option<Arc<std::collections::HashMap<Version, Value>>>,
}

impl Ckpt {
    /// A checkpoint with no channel versions yet.
    #[doc(hidden)]
    pub fn new(id: String, ts: Ts) -> Self {
        Ckpt {
            id,
            ts,
            ..Default::default()
        }
    }

    /// From stored fields (versions as stored: strings, ints).
    #[doc(hidden)]
    pub fn from_stored(
        id: String,
        ts: String,
        versions: Option<&Value>,
        seen: Option<&Value>,
        updated: Option<Vec<String>>,
    ) -> Ckpt {
        let mut orig = std::collections::HashMap::new();
        let mut parse = |v: Option<&Value>| -> IndexMap<String, Version> {
            v.and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .map(|(k, x)| {
                            let ver = version_of(x);
                            if *x != Value::String(version_str(ver)) {
                                orig.insert(ver, x.clone());
                            }
                            (k.clone(), ver)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let versions = parse(versions);
        let seen = seen
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(n, s)| (n.clone(), parse(Some(s)))).collect())
            .unwrap_or_default();
        let ts = if ts.is_empty() {
            Ts::None
        } else {
            Ts::Text(ts)
        };
        Ckpt {
            id,
            ts,
            versions,
            seen,
            updated,
            orig: (!orig.is_empty()).then(|| Arc::new(orig)),
        }
    }

    /// A version as it is stored.
    pub fn ver_json(&self, v: Version) -> Value {
        self.orig
            .as_ref()
            .and_then(|o| o.get(&v).cloned())
            .unwrap_or_else(|| Value::String(version_str(v)))
    }

    /// `channel_versions` as stored.
    pub fn versions_json(&self) -> serde_json::Map<String, Value> {
        self.versions
            .iter()
            .map(|(k, v)| (k.clone(), self.ver_json(*v)))
            .collect()
    }

    /// `versions_seen` as stored.
    pub fn seen_json(&self) -> serde_json::Map<String, Value> {
        self.seen
            .iter()
            .map(|(n, s)| {
                (
                    n.clone(),
                    Value::Object(
                        s.iter()
                            .map(|(k, v)| (k.clone(), self.ver_json(*v)))
                            .collect(),
                    ),
                )
            })
            .collect()
    }
}

pub struct Loaded {
    /// The checkpoint this one was put after (`parent_config`).
    pub parent: Option<String>,
    pub ckpt: Ckpt,
    pub meta: Value,
    pub values: IndexMap<String, Value>,
    pub pending: Vec<(String, String, Value)>,
}

/// `uuid6(clock_seq=step)` (`checkpoint/base/id.py`): 100 ns ticks since 1582, strictly
/// increasing within the process, so ids sort in creation order alongside upstream's.
pub fn new_ckpt_id(clock_seq: i64) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let mut ts = ns / 100 + 0x01B2_1DD2_1381_4000;
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        if ts <= last {
            ts = last + 1;
        }
        match LAST.compare_exchange_weak(last, ts, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(x) => last = x,
        }
    }
    let node = (fast_rand() & 0xFFFF_FFFF_FFFF) as u128;
    let mut u: u128 = (((ts >> 12) & 0xFFFF_FFFF_FFFF) as u128) << 80;
    u |= ((ts & 0x0FFF) as u128) << 64;
    u |= ((clock_seq & 0x3FFF) as u128) << 48;
    u |= node;
    // version 6, RFC 4122 variant
    u &= !(0xC000u128 << 48);
    u |= 0x8000u128 << 48;
    u &= !(0xF000u128 << 64);
    u |= 6u128 << 76;
    uuid::Uuid::from_u128(u).to_string()
}

/// The value of a `{"$delta_snapshot": v}` blob (`_DeltaSnapshot`, msgpack ext 7).
pub fn delta_snapshot_of(v: &Value) -> Option<&Value> {
    match v {
        Value::Object(m) if m.len() == 1 => m.get(DELTA_SNAPSHOT_KEY),
        _ => None,
    }
}

/// The JSON key the engine reads and writes a `_DeltaSnapshot` blob as.
pub const DELTA_SNAPSHOT_KEY: &str = "$delta_snapshot";

// ------------------------------------------------------------------------------ saver

/// A storage error from a saver call, as the run reports it (upstream re-raises the driver's
/// exception when the loop exits).
pub fn saver_error(e: impl std::fmt::Display) -> Error {
    fail("CheckpointSaverError", e.to_string())
}

/// A checkpointer or store failure worth retrying (upstream's worker requeues such runs): the
/// connection was closed or could not be made (a database restart, a network drop), or Postgres
/// reported SQLSTATE class 08 (connection exception), 57P01/57P02/57P03 (shutdown, crash,
/// cannot connect now), 40001 (serialization failure) or 40P01 (deadlock).
pub fn is_transient(f: &Error) -> bool {
    if !matches!(
        f.kind(),
        "CheckpointSaverError" | "OperationalError" | "PgError"
    ) {
        return false;
    }
    let m = f.str_py();
    let transient_code = |code: &str| {
        code.starts_with("08") || matches!(code, "57P01" | "57P02" | "57P03" | "40001" | "40P01")
    };
    // the saver's "… (SQLSTATE XXXXX)[ (connection closed)]": the code decides, not the server's
    // text (it quotes the refused row); the store's `PgError` "XXXXX|message"
    if let Some(i) = m.rfind("(SQLSTATE ") {
        return transient_code(&m[i + 10..m.len().min(i + 15)])
            || m.ends_with("(connection closed)");
    }
    if f.kind() == "PgError" && m.split('|').next().is_some_and(transient_code) {
        return true;
    }
    // tokio-postgres formats a connection dropped mid-query (not closed by the server, no
    // SQLSTATE) as exactly this — the message a restart's connection termination produces for an
    // in-flight save. "timeout waiting for server" is its timeout kind: a connection that could
    // not be had in time (a shared budget's permit or the dial, `pgbudget`) — the database
    // unreachable or saturated for a while, as a refused connection.
    [
        "connection closed",
        "error communicating with the server",
        "error connecting to server",
        "Connection refused",
        "Connection reset",
        "timed out",
        "timeout waiting for server",
        "failed to lookup address",
        "broken pipe",
    ]
    .iter()
    .any(|p| m.to_ascii_lowercase().contains(&p.to_ascii_lowercase()))
}

/// A future a saver or store method returns: it may borrow the receiver and the arguments.
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// The checkpointer contract the engine and the server call through [`Saver`]: the engine's
/// face (`put`, `put_writes`, `get`, `latest`, `list` on [`Ckpt`] and [`CVal`] values) and the
/// public face (`BaseCheckpointSaver`'s methods on serialized [`Typed`] values).
///
/// The built-in savers implement it; a user checkpointer implements the smaller
/// [`custom::BaseCheckpointSaver`] and runs through [`Saver::from_base`].
pub trait CheckpointSaver: std::any::Any + Send + Sync {
    /// Authoritative checkpoint projection, including only the messages channel
    /// and its pending writes. No full-checkpoint fallback for custom savers.
    fn messages_tuple<'a>(
        &'a self,
        _config: &'a CheckpointConfig,
        _channels: &'a [String],
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>> {
        Box::pin(async {
            Err(fail(
                "NotImplementedError",
                "messages-only checkpoint reads are not supported by this saver",
            ))
        })
    }
    /// Store the engine's checkpoint `ck` with `values` for the channels in `new_versions`.
    #[allow(clippy::too_many_arguments)]
    fn put<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        ck: &'a Ckpt,
        meta: &'a Value,
        values: &'a [(String, CVal)],
        new_versions: &'a [(String, Version)],
        parent: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), Error>>;
    /// Store one task's writes for checkpoint `ckpt_id`.
    fn put_writes<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        ckpt_id: &'a str,
        task_id: &'a str,
        writes: &'a [(String, CVal)],
        task_path: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>>;
    /// One checkpoint by id.
    fn get<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>>;
    /// The namespace's latest checkpoint.
    fn latest<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>>;
    /// The namespace's checkpoints, newest first.
    fn list<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        filter: Option<&'a Map<String, Value>>,
        before: Option<&'a str>,
        limit: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<Loaded>, Error>>;
    /// `get_tuple(config)`.
    fn get_tuple<'a>(
        &'a self,
        config: &'a CheckpointConfig,
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>>;
    /// `list(config, filter=…, before=…, limit=…)`.
    fn list_tuples<'a>(
        &'a self,
        config: Option<&'a CheckpointConfig>,
        filter: Option<&'a Map<String, Value>>,
        before: Option<&'a CheckpointConfig>,
        limit: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<CheckpointTuple>, Error>>;
    /// `put(config, checkpoint, metadata, new_versions)`; `meta` is the checkpoint's metadata
    /// as stored ([`checkpoint_metadata`] applied).
    fn put_checkpoint<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        checkpoint: Checkpoint,
        meta: Value,
        new_versions: &'a IndexMap<String, Value>,
    ) -> BoxFuture<'a, Result<CheckpointConfig, Error>>;
    /// `put_writes(config, writes, task_id, task_path)`.
    fn put_writes_typed<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        writes: &'a [(String, Typed)],
        task_id: &'a str,
        task_path: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>>;
    /// `delete_thread(thread_id)`.
    fn delete_thread<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<(), Error>>;
    /// `delete_for_runs(run_ids)`.
    fn delete_for_runs<'a>(&'a self, run_ids: &'a [String]) -> BoxFuture<'a, Result<(), Error>>;
    /// `copy_thread(source, target)`.
    fn copy_thread<'a>(
        &'a self,
        source: &'a str,
        target: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>>;
    /// `prune(thread_ids, strategy=…)`.
    fn prune<'a>(
        &'a self,
        thread_ids: &'a [String],
        strategy: PruneStrategy,
    ) -> BoxFuture<'a, Result<(), Error>>;
    /// `get_delta_channel_history(config, channels)`.
    fn delta_channel_history<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        channels: &'a [String],
    ) -> BoxFuture<'a, Result<IndexMap<String, DeltaHistory>, Error>>;
    /// The serializer of stored values; `None` for a saver that stores nothing.
    fn serde(&self) -> Option<Serde>;
    /// The synchronous engine face, for a saver whose saves finish without waiting (the
    /// in-memory saver): the engine saves inside the step instead of spawning a task.
    fn sync(&self) -> Option<&dyn SyncCheckpointSaver> {
        None
    }
    /// No checkpointer (`checkpointer=False`): nothing is stored or loaded.
    fn is_null(&self) -> bool {
        false
    }
}

/// The engine face of a saver whose saves finish without waiting ([`CheckpointSaver::sync`]).
pub trait SyncCheckpointSaver {
    /// [`CheckpointSaver::put`], done when it returns.
    #[allow(clippy::too_many_arguments)]
    fn put(
        &self,
        thread: &str,
        ns: &str,
        ck: &Ckpt,
        meta: &Value,
        values: &[(String, CVal)],
        new_versions: &[(String, Version)],
        parent: Option<&str>,
    ) -> Result<(), Error>;
    /// [`CheckpointSaver::put_writes`], done when it returns.
    fn put_writes(
        &self,
        thread: &str,
        ns: &str,
        ckpt_id: &str,
        task_id: &str,
        writes: &[(String, CVal)],
        task_path: &str,
    ) -> Result<(), Error>;
}

/// A checkpointer handle: upstream's `InMemorySaver`, a backend crate's saver (`SqliteSaver`,
/// `PgSaver`), a user checkpointer, or none. Cloning shares the saver.
#[derive(Clone)]
pub struct Saver(Arc<dyn CheckpointSaver>);

impl Saver {
    /// Read-only view for the engine's existing authoritative state/delta
    /// reconstruction. It never loads unrelated channel values.
    pub fn messages_view(&self, mut controls: Vec<String>) -> Saver {
        if !controls.iter().any(|channel| channel == "messages") {
            controls.push("messages".into());
        }
        Saver::from_base(Arc::new(messages::MessagesOnly {
            saver: self.clone(),
            channels: controls,
        }))
    }

    /// Verify presence through the projection contract without fetching any
    /// channel values or pending writes. Unsupported stores return an error.
    pub async fn has_checkpoint(&self, config: &CheckpointConfig) -> Result<bool, Error> {
        Ok(self.0.messages_tuple(config, &[]).await?.is_some())
    }

    pub fn new(s: impl CheckpointSaver) -> Self {
        Saver(Arc::new(s))
    }

    /// A saver the caller also holds (to reach its own methods, e.g. a Postgres saver's
    /// connection count).
    pub fn from_arc(s: Arc<dyn CheckpointSaver>) -> Self {
        Saver(s)
    }

    /// A user checkpointer ([`custom::BaseCheckpointSaver`]).
    pub fn from_base(s: Arc<dyn custom::BaseCheckpointSaver>) -> Self {
        Saver::new(custom::BaseSaver(s))
    }

    pub fn memory() -> Self {
        Saver::new(MemorySaver::default())
    }

    /// No checkpointer (`checkpointer=False`).
    pub fn null() -> Self {
        Saver::new(NullSaver)
    }

    /// `inner` with its checkpoint metadata encrypted at rest ([`MetaCodec`]; the platform's
    /// structural JSON encryption of `checkpoint.metadata`). The inner saver stores the codec's
    /// form; reads return the codec's decrypted metadata, so every caller sees metadata as before.
    pub fn encrypted(inner: Saver, codec: Arc<dyn MetaCodec>) -> Self {
        Saver::new(EncryptedSaver { inner, codec })
    }

    pub fn is_null(&self) -> bool {
        self.0.is_null()
    }

    /// The backend, when it is a `T`.
    pub fn downcast_ref<T: CheckpointSaver>(&self) -> Option<&T> {
        (&*self.0 as &dyn std::any::Any).downcast_ref()
    }

    #[doc(hidden)]
    pub fn sync(&self) -> Option<&dyn SyncCheckpointSaver> {
        self.0.sync()
    }

    // ---- engine face

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub async fn put(
        &self,
        thread: &str,
        ns: &str,
        ck: &Ckpt,
        meta: &Value,
        values: &[(String, CVal)],
        new_versions: &[(String, Version)],
        parent: Option<&str>,
    ) -> Result<(), Error> {
        self.0
            .put(thread, ns, ck, meta, values, new_versions, parent)
            .await
    }

    pub async fn put_writes(
        &self,
        thread: &str,
        ns: &str,
        ckpt_id: &str,
        task_id: &str,
        writes: &[(String, CVal)],
        task_path: &str,
    ) -> Result<(), Error> {
        self.0
            .put_writes(thread, ns, ckpt_id, task_id, writes, task_path)
            .await
    }

    /// `get_tuple` for one checkpoint id.
    pub async fn get(&self, thread: &str, ns: &str, id: &str) -> Result<Option<Loaded>, Error> {
        self.0.get(thread, ns, id).await
    }

    /// `list(config, filter=…, before=…, limit=…)` of one namespace: newest first.
    pub async fn list(
        &self,
        thread: &str,
        ns: &str,
        filter: Option<&Map<String, Value>>,
        before: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<Loaded>, Error> {
        self.0.list(thread, ns, filter, before, limit).await
    }

    /// The namespace's latest checkpoint.
    pub async fn latest(&self, thread: &str, ns: &str) -> Result<Option<Loaded>, Error> {
        self.0.latest(thread, ns).await
    }

    // ---- public face (`BaseCheckpointSaver`)

    /// `get_tuple(config)`: the given checkpoint, or the latest of the thread/namespace.
    pub async fn get_tuple(
        &self,
        config: &CheckpointConfig,
    ) -> Result<Option<CheckpointTuple>, Error> {
        self.0.get_tuple(config).await
    }

    /// `list(config, filter=…, before=…, limit=…)`: newest first; `None` lists every thread.
    pub async fn list_tuples(
        &self,
        config: Option<&CheckpointConfig>,
        filter: Option<&Map<String, Value>>,
        before: Option<&CheckpointConfig>,
        limit: Option<usize>,
    ) -> Result<Vec<CheckpointTuple>, Error> {
        self.0.list_tuples(config, filter, before, limit).await
    }

    /// `put(config, checkpoint, metadata, new_versions)`.
    pub async fn put_checkpoint(
        &self,
        config: &CheckpointConfig,
        checkpoint: Checkpoint,
        metadata: &Value,
        new_versions: &IndexMap<String, Value>,
    ) -> Result<CheckpointConfig, Error> {
        self.0
            .put_checkpoint(
                config,
                checkpoint,
                checkpoint_metadata(config, metadata),
                new_versions,
            )
            .await
    }

    /// `put_writes(config, writes, task_id, task_path)`.
    pub async fn put_writes_typed(
        &self,
        config: &CheckpointConfig,
        writes: &[(String, Typed)],
        task_id: &str,
        task_path: &str,
    ) -> Result<(), Error> {
        self.0
            .put_writes_typed(config, writes, task_id, task_path)
            .await
    }

    /// `delete_thread(thread_id)` (a custom saver's `NotImplementedError` included).
    pub async fn delete_thread(&self, thread_id: &str) -> Result<(), Error> {
        self.0.delete_thread(thread_id).await
    }

    /// `delete_for_runs(run_ids)`: checkpoints (and their writes) whose metadata `run_id` is one
    /// of these.
    pub async fn delete_for_runs(&self, run_ids: &[String]) -> Result<(), Error> {
        self.0.delete_for_runs(run_ids).await
    }

    /// `copy_thread(source, target)`: every checkpoint, write and value of a thread.
    pub async fn copy_thread(&self, source: &str, target: &str) -> Result<(), Error> {
        self.0.copy_thread(source, target).await
    }

    /// `prune(thread_ids, strategy=…)`: `NotImplementedError` for a `keep_latest` of a thread
    /// that uses a `DeltaChannel` (Postgres).
    pub async fn prune(&self, thread_ids: &[String], strategy: PruneStrategy) -> Result<(), Error> {
        self.0.prune(thread_ids, strategy).await
    }

    /// `get_delta_channel_history(config, channels)`.
    pub async fn delta_channel_history(
        &self,
        config: &CheckpointConfig,
        channels: &[String],
    ) -> Result<IndexMap<String, DeltaHistory>, Error> {
        self.0.delta_channel_history(config, channels).await
    }

    /// The engine's form of [`Saver::delta_channel_history`] at checkpoint `id`: per channel,
    /// the decoded seed (if any) and the decoded write values, oldest first.
    pub async fn delta_history_values(
        &self,
        thread: &str,
        ns: &str,
        id: &str,
        channels: &[String],
    ) -> Result<IndexMap<String, (Option<Value>, Vec<Value>)>, Error> {
        let Some(serde) = self.0.serde() else {
            return Ok(IndexMap::new());
        };
        Ok(self
            .delta_channel_history(&CheckpointConfig::new(thread, ns, Some(id)), channels)
            .await?
            .into_iter()
            .map(|(k, h)| {
                let seed = h.seed.as_ref().map(|t| serde.load(t));
                let writes = h.writes.iter().map(|w| serde.load(&w.value)).collect();
                (k, (seed, writes))
            })
            .collect())
    }
}

/// `$crate::base::CheckpointSaver` for a backend whose inherent async methods have the trait's names and
/// signatures and which keeps its codec in a `serde` field.
#[doc(hidden)]
#[macro_export]
macro_rules! async_checkpoint_saver {
    ($t:ty) => {
        $crate::async_checkpoint_saver!(@impl $t,);
    };
    ($t:ty, messages_tuple) => {
        $crate::async_checkpoint_saver!(@impl $t,
            fn messages_tuple<'a>(
                &'a self, config: &'a $crate::base::CheckpointConfig, channels: &'a [String],
            ) -> $crate::base::BoxFuture<'a, Result<Option<$crate::base::CheckpointTuple>, $crate::value::Error>> {
                Box::pin(<$t>::messages_tuple(self, config, channels))
            }
        );
    };
    (@impl $t:ty, $($extra:item)*) => {
        impl $crate::base::CheckpointSaver for $t {
            $($extra)*
            fn put<'a>(
                &'a self,
                thread: &'a str,
                ns: &'a str,
                ck: &'a $crate::base::Ckpt,
                meta: &'a ::serde_json::Value,
                values: &'a [(String, $crate::value::CVal)],
                new_versions: &'a [(String, $crate::value::Version)],
                parent: Option<&'a str>,
            ) -> $crate::base::BoxFuture<'a, Result<(), $crate::value::Error>> {
                Box::pin(<$t>::put(
                    self,
                    thread,
                    ns,
                    ck,
                    meta,
                    values,
                    new_versions,
                    parent,
                ))
            }
            fn put_writes<'a>(
                &'a self,
                thread: &'a str,
                ns: &'a str,
                ckpt_id: &'a str,
                task_id: &'a str,
                writes: &'a [(String, $crate::value::CVal)],
                task_path: &'a str,
            ) -> $crate::base::BoxFuture<'a, Result<(), $crate::value::Error>> {
                Box::pin(<$t>::put_writes(
                    self, thread, ns, ckpt_id, task_id, writes, task_path,
                ))
            }
            fn get<'a>(
                &'a self,
                thread: &'a str,
                ns: &'a str,
                id: &'a str,
            ) -> $crate::base::BoxFuture<'a, Result<Option<$crate::base::Loaded>, $crate::value::Error>> {
                Box::pin(<$t>::get(self, thread, ns, id))
            }
            fn latest<'a>(
                &'a self,
                thread: &'a str,
                ns: &'a str,
            ) -> $crate::base::BoxFuture<'a, Result<Option<$crate::base::Loaded>, $crate::value::Error>> {
                Box::pin(<$t>::latest(self, thread, ns))
            }
            fn list<'a>(
                &'a self,
                thread: &'a str,
                ns: &'a str,
                filter: Option<&'a ::serde_json::Map<String, ::serde_json::Value>>,
                before: Option<&'a str>,
                limit: Option<usize>,
            ) -> $crate::base::BoxFuture<'a, Result<Vec<$crate::base::Loaded>, $crate::value::Error>> {
                Box::pin(<$t>::list(self, thread, ns, filter, before, limit))
            }
            fn get_tuple<'a>(
                &'a self,
                config: &'a $crate::base::CheckpointConfig,
            ) -> $crate::base::BoxFuture<'a, Result<Option<$crate::base::CheckpointTuple>, $crate::value::Error>> {
                Box::pin(<$t>::get_tuple(self, config))
            }
            fn list_tuples<'a>(
                &'a self,
                config: Option<&'a $crate::base::CheckpointConfig>,
                filter: Option<&'a ::serde_json::Map<String, ::serde_json::Value>>,
                before: Option<&'a $crate::base::CheckpointConfig>,
                limit: Option<usize>,
            ) -> $crate::base::BoxFuture<'a, Result<Vec<$crate::base::CheckpointTuple>, $crate::value::Error>> {
                Box::pin(<$t>::list_tuples(self, config, filter, before, limit))
            }
            fn put_checkpoint<'a>(
                &'a self,
                config: &'a $crate::base::CheckpointConfig,
                checkpoint: $crate::base::Checkpoint,
                meta: ::serde_json::Value,
                new_versions: &'a $crate::indexmap::IndexMap<String, ::serde_json::Value>,
            ) -> $crate::base::BoxFuture<'a, Result<$crate::base::CheckpointConfig, $crate::value::Error>> {
                Box::pin(<$t>::put_checkpoint(
                    self,
                    config,
                    checkpoint,
                    meta,
                    new_versions,
                ))
            }
            fn put_writes_typed<'a>(
                &'a self,
                config: &'a $crate::base::CheckpointConfig,
                writes: &'a [(String, $crate::serde::Typed)],
                task_id: &'a str,
                task_path: &'a str,
            ) -> $crate::base::BoxFuture<'a, Result<(), $crate::value::Error>> {
                Box::pin(<$t>::put_writes_typed(
                    self, config, writes, task_id, task_path,
                ))
            }
            fn delete_thread<'a>(&'a self, thread_id: &'a str) -> $crate::base::BoxFuture<'a, Result<(), $crate::value::Error>> {
                Box::pin(<$t>::delete_thread(self, thread_id))
            }
            fn delete_for_runs<'a>(
                &'a self,
                run_ids: &'a [String],
            ) -> $crate::base::BoxFuture<'a, Result<(), $crate::value::Error>> {
                Box::pin(<$t>::delete_for_runs(self, run_ids))
            }
            fn copy_thread<'a>(
                &'a self,
                source: &'a str,
                target: &'a str,
            ) -> $crate::base::BoxFuture<'a, Result<(), $crate::value::Error>> {
                Box::pin(<$t>::copy_thread(self, source, target))
            }
            fn prune<'a>(
                &'a self,
                thread_ids: &'a [String],
                strategy: $crate::base::PruneStrategy,
            ) -> $crate::base::BoxFuture<'a, Result<(), $crate::value::Error>> {
                Box::pin(<$t>::prune(self, thread_ids, strategy))
            }
            fn delta_channel_history<'a>(
                &'a self,
                config: &'a $crate::base::CheckpointConfig,
                channels: &'a [String],
            ) -> $crate::base::BoxFuture<'a, Result<$crate::indexmap::IndexMap<String, $crate::base::DeltaHistory>, $crate::value::Error>> {
                Box::pin(<$t>::delta_channel_history(self, config, channels))
            }
            fn serde(&self) -> Option<$crate::serde::Serde> {
                Some(self.serde.clone())
            }
        }
    };
}

struct NullSaver;

impl CheckpointSaver for NullSaver {
    fn put<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a Ckpt,
        _: &'a Value,
        _: &'a [(String, CVal)],
        _: &'a [(String, Version)],
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn put_writes<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: &'a [(String, CVal)],
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn get<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>> {
        Box::pin(async { Ok(None) })
    }
    fn latest<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>> {
        Box::pin(async { Ok(None) })
    }
    fn list<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Option<&'a Map<String, Value>>,
        _: Option<&'a str>,
        _: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<Loaded>, Error>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn get_tuple<'a>(
        &'a self,
        _: &'a CheckpointConfig,
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>> {
        Box::pin(async { Ok(None) })
    }
    fn list_tuples<'a>(
        &'a self,
        _: Option<&'a CheckpointConfig>,
        _: Option<&'a Map<String, Value>>,
        _: Option<&'a CheckpointConfig>,
        _: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<CheckpointTuple>, Error>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn put_checkpoint<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        checkpoint: Checkpoint,
        _: Value,
        _: &'a IndexMap<String, Value>,
    ) -> BoxFuture<'a, Result<CheckpointConfig, Error>> {
        Box::pin(async move {
            Ok(CheckpointConfig::new(
                &config.thread_id,
                &config.checkpoint_ns,
                Some(&checkpoint.id),
            ))
        })
    }
    fn put_writes_typed<'a>(
        &'a self,
        _: &'a CheckpointConfig,
        _: &'a [(String, Typed)],
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_thread<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn delete_for_runs<'a>(&'a self, _: &'a [String]) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn copy_thread<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn prune<'a>(&'a self, _: &'a [String], _: PruneStrategy) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
    fn delta_channel_history<'a>(
        &'a self,
        _: &'a CheckpointConfig,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<IndexMap<String, DeltaHistory>, Error>> {
        Box::pin(async { Ok(IndexMap::new()) })
    }
    fn serde(&self) -> Option<Serde> {
        None
    }
    fn is_null(&self) -> bool {
        true
    }
}

struct EncryptedSaver {
    inner: Saver,
    codec: Arc<dyn MetaCodec>,
}

impl EncryptedSaver {
    fn decrypted(&self, mut l: Loaded) -> Loaded {
        self.codec.decrypt_meta(&mut l.meta);
        l
    }
}

impl CheckpointSaver for EncryptedSaver {
    fn messages_tuple<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        channels: &'a [String],
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>> {
        Box::pin(async move {
            let mut tuple = self.inner.0.messages_tuple(config, channels).await?;
            if let Some(tuple) = &mut tuple {
                self.codec.decrypt_meta(&mut tuple.metadata);
            }
            Ok(tuple)
        })
    }

    fn put<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        ck: &'a Ckpt,
        meta: &'a Value,
        values: &'a [(String, CVal)],
        new_versions: &'a [(String, Version)],
        parent: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let mut m = meta.clone();
            self.codec.encrypt_meta(&mut m);
            self.inner
                .0
                .put(thread, ns, ck, &m, values, new_versions, parent)
                .await
        })
    }
    fn put_writes<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        ckpt_id: &'a str,
        task_id: &'a str,
        writes: &'a [(String, CVal)],
        task_path: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.inner
            .0
            .put_writes(thread, ns, ckpt_id, task_id, writes, task_path)
    }
    fn get<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>> {
        Box::pin(async move {
            Ok(self
                .inner
                .0
                .get(thread, ns, id)
                .await?
                .map(|l| self.decrypted(l)))
        })
    }
    fn latest<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
    ) -> BoxFuture<'a, Result<Option<Loaded>, Error>> {
        Box::pin(async move {
            Ok(self
                .inner
                .0
                .latest(thread, ns)
                .await?
                .map(|l| self.decrypted(l)))
        })
    }
    fn list<'a>(
        &'a self,
        thread: &'a str,
        ns: &'a str,
        filter: Option<&'a Map<String, Value>>,
        before: Option<&'a str>,
        limit: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<Loaded>, Error>> {
        Box::pin(async move {
            Ok(self
                .inner
                .0
                .list(thread, ns, filter, before, limit)
                .await?
                .into_iter()
                .map(|l| self.decrypted(l))
                .collect())
        })
    }
    fn get_tuple<'a>(
        &'a self,
        config: &'a CheckpointConfig,
    ) -> BoxFuture<'a, Result<Option<CheckpointTuple>, Error>> {
        Box::pin(async move {
            Ok(self.inner.0.get_tuple(config).await?.map(|mut t| {
                self.codec.decrypt_meta(&mut t.metadata);
                t
            }))
        })
    }
    fn list_tuples<'a>(
        &'a self,
        config: Option<&'a CheckpointConfig>,
        filter: Option<&'a Map<String, Value>>,
        before: Option<&'a CheckpointConfig>,
        limit: Option<usize>,
    ) -> BoxFuture<'a, Result<Vec<CheckpointTuple>, Error>> {
        Box::pin(async move {
            Ok(self
                .inner
                .0
                .list_tuples(config, filter, before, limit)
                .await?
                .into_iter()
                .map(|mut t| {
                    self.codec.decrypt_meta(&mut t.metadata);
                    t
                })
                .collect())
        })
    }
    fn put_checkpoint<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        checkpoint: Checkpoint,
        mut meta: Value,
        new_versions: &'a IndexMap<String, Value>,
    ) -> BoxFuture<'a, Result<CheckpointConfig, Error>> {
        self.codec.encrypt_meta(&mut meta);
        self.inner
            .0
            .put_checkpoint(config, checkpoint, meta, new_versions)
    }
    fn put_writes_typed<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        writes: &'a [(String, Typed)],
        task_id: &'a str,
        task_path: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.inner
            .0
            .put_writes_typed(config, writes, task_id, task_path)
    }
    fn delete_thread<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        self.inner.0.delete_thread(thread_id)
    }
    fn delete_for_runs<'a>(&'a self, run_ids: &'a [String]) -> BoxFuture<'a, Result<(), Error>> {
        self.inner.0.delete_for_runs(run_ids)
    }
    fn copy_thread<'a>(
        &'a self,
        source: &'a str,
        target: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.inner.0.copy_thread(source, target)
    }
    fn prune<'a>(
        &'a self,
        thread_ids: &'a [String],
        strategy: PruneStrategy,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.inner.0.prune(thread_ids, strategy)
    }
    fn delta_channel_history<'a>(
        &'a self,
        config: &'a CheckpointConfig,
        channels: &'a [String],
    ) -> BoxFuture<'a, Result<IndexMap<String, DeltaHistory>, Error>> {
        self.inner.0.delta_channel_history(config, channels)
    }
    fn serde(&self) -> Option<Serde> {
        self.inner.0.serde()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server's text quotes the row it refused: words in the caller's data do not make a
    /// constraint violation transient.
    #[test]
    fn a_server_error_is_classed_by_its_sqlstate_not_its_text() {
        let m = "db error: ERROR: new row violates check constraint \"c\"\nDETAIL: Failing row contains ({\"note\": \"upstream call timed out\"}). (SQLSTATE 23514)";
        assert!(!is_transient(&fail("CheckpointSaverError", m)));
        assert!(is_transient(&fail(
            "CheckpointSaverError",
            "db error: FATAL: terminating connection (SQLSTATE 57P01)"
        )));
        assert!(is_transient(&fail(
            "CheckpointSaverError",
            "db error: ERROR: x (SQLSTATE 23514) (connection closed)"
        )));
    }

    #[test]
    fn aes_eax_roundtrip_and_tamper() {
        for key in [
            &b"0123456789abcdef"[..],
            &b"0123456789abcdef01234567"[..],
            &b"0123456789abcdef0123456789abcdef"[..],
        ] {
            let c = AesEax::new(key).unwrap();
            let (name, ct) = c.encrypt(b"hello checkpoint");
            assert_eq!(name, "aes");
            assert_eq!(ct.len(), 32 + 16);
            assert_eq!(c.decrypt("aes", &ct).unwrap(), b"hello checkpoint");
            let mut bad = ct.clone();
            bad[40] ^= 1;
            assert!(c.decrypt("aes", &bad).is_err());
        }
        assert!(AesEax::new(b"short").is_err());
        let s = Serde {
            cipher: Some(Arc::new(AesEax::new(b"0123456789abcdef").unwrap())),
        };
        let t = s.dump("x", &CVal::json(serde_json::json!({"a": 1})));
        assert_eq!(t.kind, "msgpack+aes");
        assert_eq!(s.load(&t), serde_json::json!({"a": 1}));
    }

    #[test]
    fn aes_eax_owned_full_buffer_grows_by_the_header_only() {
        // a buffer with no spare capacity (an encoder that reserved the exact size) gains the
        // 32-byte nonce+tag header, not a doubling; the bytes decrypt as encrypt()'s do
        let c = AesEax::new(b"0123456789abcdef").unwrap();
        let payload: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let mut full = Vec::with_capacity(payload.len());
        full.extend_from_slice(&payload);
        assert_eq!(full.capacity(), payload.len());
        let (name, ct) = c.encrypt_owned(full);
        assert_eq!(name, "aes");
        assert_eq!(ct.len(), payload.len() + 32);
        assert_eq!(ct.capacity(), payload.len() + 32);
        assert_eq!(c.decrypt("aes", &ct).unwrap(), payload);
        // spare capacity is used as is
        let mut roomy = Vec::with_capacity(payload.len() + 64);
        roomy.extend_from_slice(&payload);
        let (_, ct) = c.encrypt_owned(roomy);
        assert_eq!(ct.capacity(), payload.len() + 64);
        assert_eq!(c.decrypt("aes", &ct).unwrap(), payload);
    }

    #[test]
    fn decrypt_owned_matches_decrypt_and_hands_back_failures() {
        // decrypted in the caller's buffer: the bytes decrypt() returns, no new allocation;
        // a tampered or foreign ciphertext comes back unchanged with the error
        let c = AesEax::new(b"0123456789abcdef").unwrap();
        let payload: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
        let (_, ct) = c.encrypt(&payload);
        let ptr = ct.as_ptr();
        let pt = c.decrypt_owned("aes", ct.clone()).unwrap();
        assert_eq!(pt, payload);
        let same = c.decrypt_owned("aes", ct).unwrap();
        assert_eq!(same, payload);
        assert_eq!(same.as_ptr(), ptr);
        let (_, mut bad) = c.encrypt(&payload);
        bad[40] ^= 1;
        let (e, back) = c.decrypt_owned("aes", bad.clone()).unwrap_err();
        assert_eq!(e, c.decrypt("aes", &bad).unwrap_err());
        assert_eq!(back, bad);
        assert_eq!(
            c.decrypt_owned("rot13", vec![1, 2, 3]).unwrap_err().1,
            vec![1, 2, 3]
        );
        assert_eq!(
            c.decrypt_owned("aes", vec![0; 31]).unwrap_err().1,
            vec![0; 31]
        );
        // the serializer: open_owned = open, encrypted or not
        let s = Serde {
            cipher: Some(Arc::new(AesEax::new(b"0123456789abcdef").unwrap())),
        };
        let t = s.dump("x", &CVal::json(serde_json::json!({"a": [1, 2, 3]})));
        assert_eq!(s.open_owned(t.clone()), s.open(&t));
        let plain = Typed::msgpack(&serde_json::json!({"b": 2}));
        assert_eq!(s.open_owned(plain.clone()), plain);
        let mut forged = t.clone();
        let last = forged.data.len() - 1;
        forged.data[last] ^= 1;
        assert_eq!(s.open_owned(forged.clone()), forged);
        // the rotating cipher: primary, legacy and enveloped fallback bytes all read
        let legacy = AesEax::new(b"legacy-key-16!!!").unwrap();
        let old = AesEax::new(b"fallback-key-16!").unwrap();
        let (_, cl) = legacy.encrypt(b"historical");
        let (_, co) = old.encrypt(b"one");
        let mut env = b"k1:".to_vec();
        env.extend_from_slice(&co);
        let r = RotatingCipher {
            primary: AesEax::new(b"primary-key-16b!").unwrap(),
            fallback: vec![old],
            legacy: Some(legacy),
        };
        let (_, cp) = r.encrypt(b"fresh");
        assert_eq!(r.decrypt_owned("aes", cp).unwrap(), b"fresh");
        assert_eq!(r.decrypt_owned("aes", cl).unwrap(), b"historical");
        assert_eq!(r.decrypt_owned("aes", env).unwrap(), b"one");
        let junk = b"garbage data that no key opens at all!!".to_vec();
        assert_eq!(r.decrypt_owned("aes", junk.clone()).unwrap_err().1, junk);
    }

    #[test]
    fn rotating_cipher_reads_old_keys() {
        let primary = AesEax::new(b"primary-key-16b!").unwrap();
        let old1 = AesEax::new(b"fallback-key-16!").unwrap();
        let old2 = AesEax::new(b"fallback-key-222").unwrap();
        let legacy = AesEax::new(b"legacy-key-16!!!").unwrap();

        // ciphertext made by the keys before rotation, wrapped in envelopes as the
        // configuration would leave it
        let (n1, c1) = old1.encrypt(b"one");
        let (n2, c2) = old2.encrypt(b"two");
        let (_, cl) = legacy.encrypt(b"historical");
        let (_, cp) = primary.encrypt(b"fresh");
        let mut env1 = format!("k1:").into_bytes();
        env1.extend_from_slice(&c1);
        let mut env2 = format!("k2:").into_bytes();
        env2.extend_from_slice(&c2);

        let r = RotatingCipher {
            primary: AesEax::new(b"primary-key-16b!").unwrap(),
            fallback: vec![old1, old2],
            legacy: Some(legacy),
        };
        // the fallback envelopes name their key
        assert_eq!(r.decrypt(&n1, &env1).unwrap(), b"one");
        assert_eq!(r.decrypt(&n2, &env2).unwrap(), b"two");
        // untagged: the primary's reads directly, the legacy's on the primary's miss
        assert_eq!(r.decrypt(&n2, &cp).unwrap(), b"fresh");
        assert_eq!(r.decrypt(&n2, &cl).unwrap(), b"historical");
        // an untagged value neither key opens still fails, and a missing fallback fails named
        assert!(
            r.decrypt("aes", b"garbage data that no key opens at all!!")
                .is_err()
        );
        let nofb = RotatingCipher {
            primary: AesEax::new(b"primary-key-16b!").unwrap(),
            fallback: vec![],
            legacy: None,
        };
        assert!(nofb.decrypt(&n1, &env1).is_err());
        // encryption always uses the primary, without an envelope
        let (n, ct) = r.encrypt(b"new");
        assert_eq!(n, "aes");
        assert_eq!(r.decrypt(&n, &ct).unwrap(), b"new");
        assert_eq!(nofb.decrypt(&n, &ct).unwrap(), b"new");
    }

    /// Reverses the string value of `secret` (stand-in for a cipher); `run_id` stays plaintext,
    /// as the server codec keeps it (NEVER_ENCRYPT_FIELDS).
    struct Rev;
    impl MetaCodec for Rev {
        fn encrypt_meta(&self, meta: &mut Value) {
            if let Some(Value::String(s)) = meta.get_mut("secret") {
                *s = format!("enc:{}", s.chars().rev().collect::<String>());
            }
        }
        fn decrypt_meta(&self, meta: &mut Value) {
            if let Some(Value::String(s)) = meta.get_mut("secret")
                && let Some(t) = s.strip_prefix("enc:")
            {
                *s = t.chars().rev().collect();
            }
        }
    }

    /// Every saver operation through [`Saver::encrypted`] (2026-11-24: put_writes, delete_thread,
    /// delete_for_runs, copy_thread and prune once panicked on an encrypted saver in the prod
    /// soak).
    #[tokio::test]
    async fn enc_saver_covers_every_operation() {
        let inner = Saver::memory();
        let s = Saver::encrypted(inner.clone(), Arc::new(Rev));
        let meta =
            serde_json::json!({"source": "loop", "step": 0, "run_id": "r1", "secret": "abc"});
        let cfg = s
            .put_checkpoint(
                &CheckpointConfig::new("t1", "", None),
                empty_checkpoint(),
                &meta,
                &IndexMap::new(),
            )
            .await
            .unwrap();
        s.put_writes_typed(
            &cfg,
            &[("ch".into(), Typed::new("json", b"1".to_vec()))],
            "task-1",
            "",
        )
        .await
        .unwrap();

        // stored encrypted, read back decrypted
        let raw = inner.latest("t1", "").await.unwrap().unwrap();
        assert_eq!(raw.meta["secret"], "enc:cba");
        let got = s.latest("t1", "").await.unwrap().unwrap();
        assert_eq!(got.meta["secret"], "abc");
        assert_eq!(got.pending.len(), 1, "the write went to the wrapped saver");
        assert_eq!(
            s.list("t1", "", None, None, None).await.unwrap()[0].meta["secret"],
            "abc"
        );

        s.copy_thread("t1", "t2").await.unwrap();
        assert_eq!(
            s.latest("t2", "").await.unwrap().unwrap().meta["secret"],
            "abc"
        );
        s.prune(&["t2".into()], PruneStrategy::KeepLatest)
            .await
            .unwrap();
        assert!(s.latest("t2", "").await.unwrap().is_some());
        // rollback deletes by the plaintext run_id
        s.delete_for_runs(&["r1".into()]).await.unwrap();
        assert!(s.latest("t1", "").await.unwrap().is_none());
        s.delete_thread("t2").await.unwrap();
        assert!(s.latest("t2", "").await.unwrap().is_none());
        assert!(!s.is_null());
        let _ = s
            .delta_channel_history(&CheckpointConfig::new("t1", "", None), &[])
            .await
            .unwrap();
    }
}
