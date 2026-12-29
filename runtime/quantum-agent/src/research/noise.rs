//! Per-host request pacing. Tools return wait or deny decisions and send no traffic.

use std::cell::Cell;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use regex::Regex;
use serde_json::{Map, Value, json};
use unicode_general_category::{GeneralCategory, get_general_category};
use uuid::Uuid;

const UNBOUND: &str = "no engagement workspace is bound to this tool call; the run state carries workspace_path and EngagementContextMiddleware binds it per call";

static SAFE_HOST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._:\[\]-]{1,255}$").expect("safe host regex"));
static IPV_FUTURE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^v[a-fA-F0-9]+\..+$").expect("ipvfuture regex"));
static STATE_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static NOW_OVERRIDE: Cell<Option<f64>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
struct NoiseProfile {
    name: &'static str,
    rate_per_second: f64,
    burst: f64,
    max_in_flight: i64,
    jitter_min_ms: i64,
    jitter_max_ms: i64,
    backoff_base_ms: i64,
    backoff_max_ms: i64,
    nmap: &'static str,
    nuclei: &'static str,
    ffuf: &'static str,
    sqlmap: &'static str,
}

const QUIET: NoiseProfile = NoiseProfile {
    name: "quiet",
    rate_per_second: 0.25,
    burst: 1.0,
    max_in_flight: 1,
    jitter_min_ms: 750,
    jitter_max_ms: 2500,
    backoff_base_ms: 5000,
    backoff_max_ms: 300000,
    nmap: "-T2 --max-rate 20 --max-retries 2",
    nuclei: "-rl 5 -c 1 -bs 1",
    ffuf: "-rate 5 -t 1 -p 0.5-1.5",
    sqlmap: "--delay=2 --threads=1 --timeout=30",
};

const BALANCED: NoiseProfile = NoiseProfile {
    name: "balanced",
    rate_per_second: 2.0,
    burst: 4.0,
    max_in_flight: 4,
    jitter_min_ms: 50,
    jitter_max_ms: 400,
    backoff_base_ms: 1000,
    backoff_max_ms: 60000,
    nmap: "-T3 --max-rate 200",
    nuclei: "-rl 50 -c 10",
    ffuf: "-rate 50 -t 10",
    sqlmap: "--delay=0 --threads=4",
};

const AGGRESSIVE: NoiseProfile = NoiseProfile {
    name: "aggressive",
    rate_per_second: 10.0,
    burst: 20.0,
    max_in_flight: 16,
    jitter_min_ms: 0,
    jitter_max_ms: 75,
    backoff_base_ms: 250,
    backoff_max_ms: 15000,
    nmap: "-T4 --min-rate 500",
    nuclei: "-rl 300 -c 50",
    ffuf: "-rate 300 -t 40",
    sqlmap: "--threads=10",
};

fn json_text(value: &Value) -> String {
    serde_json::to_string_pretty(value)
        .unwrap_or_else(|_| "{\"error\":\"noise json failed\"}".into())
}

fn error_json(message: impl AsRef<str>) -> String {
    json_text(&json!({"error": message.as_ref()}))
}

fn python_isspace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001C}'..='\u{001F}')
}

fn python_strip(value: &str) -> &str {
    value.trim_matches(python_isspace)
}

fn python_isprintable(ch: char) -> bool {
    if ch == ' ' {
        return true;
    }
    !matches!(
        get_general_category(ch),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::Surrogate
            | GeneralCategory::PrivateUse
            | GeneralCategory::Unassigned
            | GeneralCategory::SpaceSeparator
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
    )
}

fn python_repr(value: &str) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for ch in value.chars() {
        if ch == '\\' || ch == quote {
            out.push('\\');
            out.push(ch);
        } else if ch == '\t' {
            out.push_str("\\t");
        } else if ch == '\n' {
            out.push_str("\\n");
        } else if ch == '\r' {
            out.push_str("\\r");
        } else if !python_isprintable(ch) {
            let code = ch as u32;
            if code < 0x100 {
                out.push_str(&format!("\\x{code:02x}"));
            } else if code < 0x10000 {
                out.push_str(&format!("\\u{code:04x}"));
            } else {
                out.push_str(&format!("\\U{code:08x}"));
            }
        } else {
            out.push(ch);
        }
    }
    out.push(quote);
    out
}

fn workspace_root(workspace: Option<&Path>) -> Result<&Path, String> {
    match workspace {
        Some(path) if !path.as_os_str().is_empty() => Ok(path),
        _ => Err(UNBOUND.into()),
    }
}

fn now_seconds() -> f64 {
    if let Some(now) = NOW_OVERRIDE.with(Cell::get) {
        return now;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn profile_path(workspace: &Path) -> PathBuf {
    workspace.join("noise").join("profile.json")
}

fn state_path(workspace: &Path) -> PathBuf {
    workspace.join("noise").join("state.json")
}

fn profile_by_name(name: &str) -> Result<NoiseProfile, String> {
    let key = python_strip(name).to_lowercase();
    let key = match key.as_str() {
        "low-and-slow" | "low_and_slow" => "quiet",
        "fast" => "aggressive",
        "" => "balanced",
        other => other,
    };
    match key {
        "quiet" => Ok(QUIET),
        "balanced" => Ok(BALANCED),
        "aggressive" => Ok(AGGRESSIVE),
        _ => Err(format!(
            "unknown noise profile: {} (valid: quiet, balanced, aggressive)",
            python_repr(name)
        )),
    }
}

fn config_value(profile: NoiseProfile) -> Value {
    json!({
        "profile": profile.name,
        "rate_per_second": profile.rate_per_second,
        "burst": profile.burst,
        "max_in_flight": profile.max_in_flight,
        "jitter_ms": [profile.jitter_min_ms, profile.jitter_max_ms],
        "backoff_ms": [profile.backoff_base_ms, profile.backoff_max_ms],
        "retry_on_status": [429, 503],
        "scanner_flags": {
            "nmap": profile.nmap,
            "nuclei": profile.nuclei,
            "ffuf": profile.ffuf,
            "sqlmap": profile.sqlmap,
        },
    })
}

fn sorted_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().cloned().collect();
            keys.sort();
            let mut ordered = Map::new();
            for key in keys {
                ordered.insert(key.clone(), sorted_value(&map[&key]));
            }
            Value::Object(ordered)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_value).collect()),
        other => other.clone(),
    }
}

fn read_json(path: &Path) -> Result<Option<Map<String, Value>>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        fs::read_to_string(path).map_err(|error| format!("noise state is unreadable: {error}"))?;
    let loaded: Value = serde_json::from_str(&text)
        .map_err(|error| format!("noise state is unreadable: {error}"))?;
    match loaded {
        Value::Object(map) => Ok(Some(map)),
        _ => Err("noise state is malformed".into()),
    }
}

fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("noise.json"),
        Uuid::new_v4().simple()
    ));
    let encoded =
        serde_json::to_string_pretty(&sorted_value(value)).map_err(|error| error.to_string())?;
    fs::write(&tmp, encoded).map_err(|error| error.to_string())?;
    fs::rename(&tmp, path).map_err(|error| error.to_string())?;
    Ok(())
}

fn active_profile(workspace: &Path) -> Result<NoiseProfile, String> {
    let saved = read_json(&profile_path(workspace))?;
    let name = saved
        .as_ref()
        .and_then(|map| map.get("profile"))
        .and_then(Value::as_str)
        .unwrap_or("balanced");
    profile_by_name(name)
}

fn split_netloc(url: &str, start: usize) -> (&str, &str) {
    let mut delim = url.len();
    for marker in ['/', '?', '#'] {
        if let Some(found) = url[start..].find(marker) {
            delim = delim.min(start + found);
        }
    }
    (&url[start..delim], &url[delim..])
}

fn scheme_chars(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')
}

fn urlsplit_netloc(url: &str) -> Result<String, String> {
    let mut rest = url.trim_start_matches(|ch: char| ch.is_ascii() && (ch as u32) <= 0x20);
    rest = rest.trim_matches(|ch| matches!(ch, '\t' | '\r' | '\n'));
    let bytes_removed = rest.replace(['\t', '\r', '\n'], "");
    let mut parsed = bytes_removed.as_str();
    if let Some(colon) = parsed.find(':')
        && colon > 0
        && parsed.as_bytes()[0].is_ascii_alphabetic()
        && parsed[..colon].chars().all(scheme_chars)
    {
        parsed = &parsed[colon + 1..];
    }
    let mut netloc = "";
    if parsed.starts_with("//") {
        let (found, _) = split_netloc(parsed, 2);
        netloc = found;
        let has_open = netloc.contains('[');
        let has_close = netloc.contains(']');
        if has_open != has_close {
            return Err("Invalid IPv6 URL".into());
        }
        if has_open && has_close {
            check_bracketed_netloc(netloc)?;
        }
    }
    Ok(netloc.to_string())
}

fn check_bracketed_host(hostname: &str) -> Result<(), String> {
    if hostname.starts_with('v') {
        if IPV_FUTURE.is_match(hostname) {
            return Ok(());
        }
        return Err("IPvFuture address is invalid".into());
    }
    let address = hostname.split('%').next().unwrap_or(hostname);
    if address.parse::<Ipv4Addr>().is_ok() {
        return Err("An IPv4 address cannot be in brackets".into());
    }
    if address.parse::<Ipv6Addr>().is_ok() {
        return Ok(());
    }
    Err(format!(
        "'{hostname}' does not appear to be an IPv4 or IPv6 address"
    ))
}

fn check_bracketed_netloc(netloc: &str) -> Result<(), String> {
    let hostinfo = netloc
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(netloc);
    let hostname = if let Some((_, bracketed)) = hostinfo.split_once('[') {
        let (hostname, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
        if !hostinfo[..hostinfo.find('[').unwrap_or(0)].is_empty() {
            return Err("Invalid IPv6 URL".into());
        }
        if !after.is_empty() && !after.starts_with(':') {
            return Err("Invalid IPv6 URL".into());
        }
        hostname
    } else {
        hostinfo
            .split_once(':')
            .map(|(host, _)| host)
            .unwrap_or(hostinfo)
    };
    check_bracketed_host(hostname)
}

fn hostinfo(netloc: &str) -> (&str, Option<&str>) {
    let hostinfo = netloc
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(netloc);
    let (hostname, port) = if let Some((_, bracketed)) = hostinfo.split_once('[') {
        let (hostname, rest) = bracketed.split_once(']').unwrap_or((bracketed, ""));
        let port = rest.split_once(':').map(|(_, port)| port).unwrap_or("");
        (hostname, port)
    } else {
        match hostinfo.split_once(':') {
            Some((hostname, port)) => (hostname, port),
            None => (hostinfo, ""),
        }
    };
    let port = if port.is_empty() { None } else { Some(port) };
    (hostname, port)
}

fn parse_port(port: &str) -> Result<u16, String> {
    if port.chars().all(|ch| ch.is_ascii_digit()) && !port.is_empty() {
        let value: u32 = port.parse().map_err(|_| {
            format!(
                "Port could not be cast to integer value as {}",
                python_repr(port)
            )
        })?;
        if value > 65535 {
            return Err("Port out of range 0-65535".into());
        }
        Ok(value as u16)
    } else {
        Err(format!(
            "Port could not be cast to integer value as {}",
            python_repr(port)
        ))
    }
}

fn lowercase_hostname(hostname: &str) -> String {
    let (head, percent, zone) = match hostname.split_once('%') {
        Some((head, zone)) => (head, "%", zone),
        None => (hostname, "", ""),
    };
    format!("{}{percent}{zone}", head.to_lowercase())
}

fn host_key(raw: &str) -> Result<String, String> {
    let raw = python_strip(raw);
    if raw.is_empty() {
        return Err("host or url is required".into());
    }
    let candidate = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    };
    let netloc = urlsplit_netloc(&candidate)?;
    let (hostname, port) = hostinfo(&netloc);
    if hostname.is_empty() {
        return Err("host or url is invalid".into());
    }
    let hostname = lowercase_hostname(hostname);
    let key = match port {
        Some(port) => format!("{hostname}:{}", parse_port(port)?),
        None => hostname,
    };
    if !SAFE_HOST.is_match(&key) {
        return Err("host contains unsupported characters".into());
    }
    Ok(key)
}

fn json_f64(value: Option<&Value>, default: f64) -> Result<f64, String> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(number)) => number
            .as_f64()
            .ok_or_else(|| "noise state is malformed".into()),
        Some(Value::Bool(flag)) => Ok(if *flag { 1.0 } else { 0.0 }),
        Some(Value::String(text)) => text
            .parse()
            .map_err(|_| format!("could not convert string to float: {}", python_repr(text))),
        Some(_) => Err("noise state is malformed".into()),
    }
}

fn json_i64(value: Option<&Value>, default: i64) -> Result<i64, String> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(number)) => {
            if let Some(int) = number.as_i64() {
                Ok(int)
            } else if let Some(float) = number.as_f64() {
                Ok(float.trunc() as i64)
            } else {
                Err("noise state is malformed".into())
            }
        }
        Some(Value::Bool(flag)) => Ok(i64::from(*flag)),
        Some(Value::String(text)) => text.parse().map_err(|_| {
            format!(
                "invalid literal for int() with base 10: {}",
                python_repr(text)
            )
        }),
        Some(_) => Err("noise state is malformed".into()),
    }
}

fn hosts_map(state: &mut Map<String, Value>) -> Result<&mut Map<String, Value>, String> {
    let hosts = state
        .entry("hosts".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    hosts
        .as_object_mut()
        .ok_or_else(|| "noise host state is malformed".into())
}

fn host_entry<'a>(
    hosts: &'a mut Map<String, Value>,
    host: &str,
    profile: NoiseProfile,
    now: f64,
) -> Result<&'a mut Map<String, Value>, String> {
    if !hosts.get(host).is_some_and(Value::is_object) {
        hosts.insert(
            host.to_string(),
            json!({
                "tokens": profile.burst,
                "updated_at": now,
                "in_flight": 0,
                "consecutive_failures": 0,
                "blocked_until": 0.0,
            }),
        );
    }
    let entry = hosts
        .get_mut(host)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "noise host state is malformed".to_string())?;
    let updated_at = json_f64(entry.get("updated_at"), now)?;
    let elapsed = (now - updated_at).max(0.0);
    let tokens = json_f64(entry.get("tokens"), profile.burst)?;
    entry.insert(
        "tokens".into(),
        json!((tokens + elapsed * profile.rate_per_second).min(profile.burst)),
    );
    entry.insert("updated_at".into(), json!(now));
    Ok(entry)
}

fn jitter_ms(profile: NoiseProfile) -> i64 {
    if profile.jitter_max_ms == 0 {
        return 0;
    }
    let span = (profile.jitter_max_ms - profile.jitter_min_ms + 1) as u64;
    let bytes = Uuid::new_v4().into_bytes();
    let sample = u64::from_le_bytes(bytes[0..8].try_into().expect("uuid prefix"));
    profile.jitter_min_ms + (sample % span) as i64
}

fn lock_state() -> std::sync::MutexGuard<'static, ()> {
    STATE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn set_noise_profile_inner(workspace: Option<&Path>, profile: &str) -> Result<Value, String> {
    let selected = profile_by_name(profile)?;
    let workspace = workspace_root(workspace)?;
    let mut config = config_value(selected);
    config
        .as_object_mut()
        .expect("config object")
        .insert("updated_at".into(), json!(now_seconds()));
    write_json(&profile_path(workspace), &config)?;
    Ok(config)
}

fn acquire_request_slot_inner(
    workspace: Option<&Path>,
    host: &str,
    profile: &str,
) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let host_key = host_key(host)?;
    let selected = if python_strip(profile).is_empty() {
        active_profile(workspace)?
    } else {
        profile_by_name(profile)?
    };
    let now = now_seconds();
    let decision = {
        let _guard = lock_state();
        let mut state = read_json(&state_path(workspace))?.unwrap_or_else(|| {
            let mut map = Map::new();
            map.insert("hosts".into(), Value::Object(Map::new()));
            map
        });
        let hosts = hosts_map(&mut state)?;
        let entry = host_entry(hosts, &host_key, selected, now)?;
        let blocked_until = json_f64(entry.get("blocked_until"), 0.0)?;
        if blocked_until > now {
            write_json(&state_path(workspace), &Value::Object(state))?;
            return Ok(json!({
                "allowed": false,
                "host": host_key,
                "profile": selected.name,
                "wait_seconds": (blocked_until - now).ceil() as i64,
                "jitter_ms": 0,
                "reason": "backing off after 429/503 responses",
            }));
        }
        let in_flight = json_i64(entry.get("in_flight"), 0)?;
        if in_flight >= selected.max_in_flight {
            return Ok(json!({
                "allowed": false,
                "host": host_key,
                "profile": selected.name,
                "wait_seconds": 1,
                "jitter_ms": 0,
                "reason": "per-host in-flight limit reached",
            }));
        }
        let tokens = json_f64(entry.get("tokens"), 0.0)?;
        if tokens < 1.0 {
            write_json(&state_path(workspace), &Value::Object(state))?;
            let wait = ((1.0 - tokens) / selected.rate_per_second).ceil() as i64;
            return Ok(json!({
                "allowed": false,
                "host": host_key,
                "profile": selected.name,
                "wait_seconds": wait.max(1),
                "jitter_ms": 0,
                "reason": "per-host rate limit",
            }));
        }
        entry.insert("tokens".into(), json!(tokens - 1.0));
        entry.insert("in_flight".into(), json!(in_flight + 1));
        write_json(&state_path(workspace), &Value::Object(state))?;
        json!({
            "allowed": true,
            "host": host_key,
            "profile": selected.name,
            "wait_seconds": 0,
            "jitter_ms": 0,
            "reason": "slot acquired",
        })
    };
    let mut allowed = decision;
    allowed
        .as_object_mut()
        .expect("acquire object")
        .insert("jitter_ms".into(), json!(jitter_ms(selected)));
    Ok(allowed)
}

fn release_request_slot_inner(
    workspace: Option<&Path>,
    host: &str,
    status: i64,
    profile: &str,
) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let host_key = host_key(host)?;
    let selected = profile_by_name(profile)?;
    let now = now_seconds();
    let _guard = lock_state();
    let mut state = read_json(&state_path(workspace))?.unwrap_or_else(|| {
        let mut map = Map::new();
        map.insert("hosts".into(), Value::Object(Map::new()));
        map
    });
    let hosts = hosts_map(&mut state)?;
    let entry = hosts
        .get_mut(&host_key)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("no host state for {host_key}"))?;
    let in_flight = json_i64(entry.get("in_flight"), 0)?;
    entry.insert(
        "in_flight".into(),
        json!(in_flight.saturating_sub(1).max(0)),
    );
    let mut backoff_seconds = 0.0;
    if status == 429 || status == 503 {
        let failures = json_i64(entry.get("consecutive_failures"), 0)? + 1;
        entry.insert("consecutive_failures".into(), json!(failures));
        let shift = (failures - 1).clamp(0, 62) as u32;
        let delay_ms = selected
            .backoff_base_ms
            .saturating_mul(1_i64 << shift)
            .min(selected.backoff_max_ms);
        backoff_seconds = delay_ms as f64 / 1000.0;
        entry.insert("blocked_until".into(), json!(now + backoff_seconds));
    } else {
        entry.insert("consecutive_failures".into(), json!(0));
        entry.insert("blocked_until".into(), json!(0.0));
    }
    write_json(&state_path(workspace), &Value::Object(state))?;
    Ok(json!({
        "released": true,
        "host": host_key,
        "profile": selected.name,
        "backoff_seconds": backoff_seconds,
    }))
}

fn noise_status_inner(workspace: Option<&Path>) -> Result<Value, String> {
    let workspace = workspace_root(workspace)?;
    let selected = active_profile(workspace)?;
    let state = read_json(&state_path(workspace))?;
    let hosts = state
        .as_ref()
        .and_then(|map| map.get("hosts"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    Ok(json!({
        "profile": selected.name,
        "config": config_value(selected),
        "hosts": hosts,
    }))
}

pub fn set_noise_profile(workspace: Option<&Path>, profile: &str) -> String {
    match set_noise_profile_inner(workspace, profile) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

pub fn acquire_request_slot(workspace: Option<&Path>, host: &str, profile: &str) -> String {
    match acquire_request_slot_inner(workspace, host, profile) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

pub fn release_request_slot(
    workspace: Option<&Path>,
    host: &str,
    status: i64,
    profile: &str,
) -> String {
    match release_request_slot_inner(workspace, host, status, profile) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

pub fn noise_status(workspace: Option<&Path>) -> String {
    match noise_status_inner(workspace) {
        Ok(value) => json_text(&value),
        Err(error) => error_json(error),
    }
}

fn arg_str<'a>(args: &'a Map<String, Value>, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

fn arg_i64(args: &Map<String, Value>, key: &str, default: i64) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or(default)
}

fn bound_workspace(state: &Value) -> Option<&Path> {
    state
        .get("workspace_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

fn set_noise_profile_tool() -> ToolRef {
    tool_fn(
        "set_noise_profile",
        "Set the engagement target-noise profile and return scanner-safe flags.",
        json!({
            "type": "object",
            "properties": {
                "profile": {"type": "string", "default": "balanced"}
            }
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(set_noise_profile(
                bound_workspace(&runtime.state),
                arg_str(&args, "profile", "balanced"),
            )))
        },
    )
    .into_ref()
}

fn acquire_request_slot_tool() -> ToolRef {
    tool_fn(
        "acquire_request_slot",
        "Ask the target-noise governor for a per-host request slot.\n\nHonors per-host token rate, in-flight limit, jitter, and 429/503 backoff.\nA denied result includes ``wait_seconds``; wait before retrying.",
        json!({
            "type": "object",
            "properties": {
                "host": {"type": "string"},
                "profile": {"type": "string", "default": ""}
            },
            "required": ["host"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(acquire_request_slot(
                bound_workspace(&runtime.state),
                arg_str(&args, "host", ""),
                arg_str(&args, "profile", ""),
            )))
        },
    )
    .into_ref()
}

fn release_request_slot_tool() -> ToolRef {
    tool_fn(
        "release_request_slot",
        "Release a per-host slot and record response status for 429/503 backoff.",
        json!({
            "type": "object",
            "properties": {
                "host": {"type": "string"},
                "status": {"type": "integer", "default": 0},
                "profile": {"type": "string", "default": "balanced"}
            },
            "required": ["host"]
        }),
        |args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(release_request_slot(
                bound_workspace(&runtime.state),
                arg_str(&args, "host", ""),
                arg_i64(&args, "status", 0),
                arg_str(&args, "profile", "balanced"),
            )))
        },
    )
    .into_ref()
}

fn noise_status_tool() -> ToolRef {
    tool_fn(
        "noise_status",
        "Read the active noise profile and per-host pacing state.",
        json!({"type": "object", "properties": {}}),
        |_args, runtime: ToolRuntime| async move {
            Ok::<_, Fail>(Value::String(noise_status(bound_workspace(&runtime.state))))
        },
    )
    .into_ref()
}

pub fn tools() -> Vec<ToolRef> {
    vec![
        set_noise_profile_tool(),
        acquire_request_slot_tool(),
        release_request_slot_tool(),
        noise_status_tool(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};
    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use std::sync::Arc;

    fn parse(raw: &str) -> Value {
        serde_json::from_str(raw).expect("noise json")
    }

    fn set_now(now: f64) {
        NOW_OVERRIDE.with(|cell| cell.set(Some(now)));
    }

    fn clear_now() {
        NOW_OVERRIDE.with(|cell| cell.set(None));
    }

    struct ClockGuard;
    impl Drop for ClockGuard {
        fn drop(&mut self) {
            clear_now();
        }
    }

    fn with_clock(now: f64) -> ClockGuard {
        set_now(now);
        ClockGuard
    }

    #[test]
    fn tools_export_four_noise_names() {
        let names: Vec<_> = tools().iter().map(|tool| tool.name().to_string()).collect();
        assert_eq!(
            names,
            [
                "set_noise_profile",
                "acquire_request_slot",
                "release_request_slot",
                "noise_status"
            ]
        );
    }

    #[test]
    fn profile_defaults_aliases_and_unknown() {
        let workspace = tempfile::tempdir().unwrap();
        let _clock = with_clock(100.0);
        for (input, expected, in_flight) in [
            ("quiet", "quiet", 1),
            ("balanced", "balanced", 4),
            ("aggressive", "aggressive", 16),
            ("low-and-slow", "quiet", 1),
            ("low_and_slow", "quiet", 1),
            ("fast", "aggressive", 16),
            ("", "balanced", 4),
            ("  ", "balanced", 4),
            ("Quiet", "quiet", 1),
        ] {
            let config = parse(&set_noise_profile(Some(workspace.path()), input));
            assert_eq!(config["profile"], expected, "{input}");
            assert_eq!(config["max_in_flight"], in_flight, "{input}");
            assert!(
                config["scanner_flags"]["nmap"]
                    .as_str()
                    .unwrap()
                    .contains("-T")
            );
            assert_eq!(config["updated_at"], 100.0);
        }
        let bad = parse(&set_noise_profile(Some(workspace.path()), "turbo"));
        assert_eq!(
            bad["error"],
            "unknown noise profile: 'turbo' (valid: quiet, balanced, aggressive)"
        );
        let spaced = parse(&set_noise_profile(Some(workspace.path()), " turbo"));
        assert_eq!(
            spaced["error"],
            "unknown noise profile: ' turbo' (valid: quiet, balanced, aggressive)"
        );
        for (input, expected) in [
            (
                "foo\\bar",
                "unknown noise profile: 'foo\\\\bar' (valid: quiet, balanced, aggressive)",
            ),
            (
                "foo\nbar",
                "unknown noise profile: 'foo\\nbar' (valid: quiet, balanced, aggressive)",
            ),
            (
                "foo\tbar",
                "unknown noise profile: 'foo\\tbar' (valid: quiet, balanced, aggressive)",
            ),
            (
                "foo\rbar",
                "unknown noise profile: 'foo\\rbar' (valid: quiet, balanced, aggressive)",
            ),
            (
                "nul\0x",
                "unknown noise profile: 'nul\\x00x' (valid: quiet, balanced, aggressive)",
            ),
        ] {
            let bad = parse(&set_noise_profile(Some(workspace.path()), input));
            assert_eq!(bad["error"], expected, "{input:?}");
        }
    }

    #[test]
    fn status_defaults_to_balanced_then_reads_saved_profile() {
        let workspace = tempfile::tempdir().unwrap();
        let status = parse(&noise_status(Some(workspace.path())));
        assert_eq!(status["profile"], "balanced");
        assert_eq!(status["hosts"], json!({}));
        assert!(status["config"].get("updated_at").is_none());
        parse(&set_noise_profile(Some(workspace.path()), "quiet"));
        let status = parse(&noise_status(Some(workspace.path())));
        assert_eq!(status["profile"], "quiet");
        assert_eq!(status["config"]["max_in_flight"], 1);
        assert!(status["config"]["scanner_flags"]["nmap"].is_string());
    }

    #[test]
    fn host_key_parsing_matches_python_urlsplit() {
        assert_eq!(
            host_key("https://api.example.com:8443/x").unwrap(),
            "api.example.com:8443"
        );
        assert_eq!(
            host_key("api.example.com:8443").unwrap(),
            "api.example.com:8443"
        );
        assert_eq!(host_key("API.Example.COM").unwrap(), "api.example.com");
        assert_eq!(host_key("http://127.0.0.1:80").unwrap(), "127.0.0.1:80");
        assert_eq!(host_key("[::1]").unwrap(), "::1");
        assert_eq!(host_key("http://[::1]:80").unwrap(), "::1:80");
        assert_eq!(host_key(" HTTP://Example.COM ").unwrap(), "example.com");
        assert_eq!(host_key("").unwrap_err(), "host or url is required");
        assert_eq!(host_key("   ").unwrap_err(), "host or url is required");
        assert_eq!(host_key("::1").unwrap_err(), "host or url is invalid");
        assert_eq!(
            host_key("file:///etc/passwd").unwrap_err(),
            "host or url is invalid"
        );
        assert_eq!(
            host_key("example.com:abc").unwrap_err(),
            "Port could not be cast to integer value as 'abc'"
        );
        assert_eq!(
            host_key("http://example.com:99999").unwrap_err(),
            "Port out of range 0-65535"
        );
        assert_eq!(
            host_key("ex ample.com").unwrap_err(),
            "host contains unsupported characters"
        );
        assert_eq!(
            host_key("http://exämple.com").unwrap_err(),
            "host contains unsupported characters"
        );
        assert_eq!(host_key("http://[::1").unwrap_err(), "Invalid IPv6 URL");
        assert_eq!(
            host_key("http://example.com:65536").unwrap_err(),
            "Port out of range 0-65535"
        );
        assert_eq!(
            host_key("javascript:alert(1)").unwrap_err(),
            "Port could not be cast to integer value as 'alert(1)'"
        );
        assert_eq!(
            host_key("http://[]/").unwrap_err(),
            "'' does not appear to be an IPv4 or IPv6 address"
        );
    }

    #[test]
    fn acquire_release_in_flight_and_rate_refill() {
        let workspace = tempfile::tempdir().unwrap();
        let clock = with_clock(100.0);
        parse(&set_noise_profile(Some(workspace.path()), "quiet"));
        let first = parse(&acquire_request_slot(
            Some(workspace.path()),
            "https://api.example.com:8443/x",
            "",
        ));
        assert_eq!(first["allowed"], true);
        assert_eq!(first["host"], "api.example.com:8443");
        let jitter = first["jitter_ms"].as_i64().unwrap();
        assert!((750..=2500).contains(&jitter), "{jitter}");
        let blocked = parse(&acquire_request_slot(
            Some(workspace.path()),
            "api.example.com:8443",
            "",
        ));
        assert_eq!(blocked["allowed"], false);
        assert!(blocked["reason"].as_str().unwrap().contains("in-flight"));
        let released = parse(&release_request_slot(
            Some(workspace.path()),
            "api.example.com:8443",
            200,
            "quiet",
        ));
        assert_eq!(released["released"], true);
        let rate_limited = parse(&acquire_request_slot(
            Some(workspace.path()),
            "api.example.com:8443",
            "",
        ));
        assert_eq!(rate_limited["allowed"], false);
        assert_eq!(rate_limited["reason"], "per-host rate limit");
        drop(clock);
        let _clock = with_clock(105.0);
        let retried = parse(&acquire_request_slot(
            Some(workspace.path()),
            "api.example.com:8443",
            "",
        ));
        assert_eq!(retried["allowed"], true);
    }

    #[test]
    fn acquire_uses_saved_profile_and_release_defaults_to_balanced() {
        let workspace = tempfile::tempdir().unwrap();
        let _clock = with_clock(100.0);
        parse(&set_noise_profile(Some(workspace.path()), "quiet"));
        let acquired = parse(&acquire_request_slot(
            Some(workspace.path()),
            "a.example.com",
            "",
        ));
        assert_eq!(acquired["profile"], "quiet");
        parse(&release_request_slot(
            Some(workspace.path()),
            "a.example.com",
            200,
            "quiet",
        ));
        parse(&set_noise_profile(Some(workspace.path()), "quiet"));
        let acquired = parse(&acquire_request_slot(
            Some(workspace.path()),
            "b.example.com",
            "aggressive",
        ));
        assert_eq!(acquired["profile"], "aggressive");
        parse(&release_request_slot(
            Some(workspace.path()),
            "b.example.com",
            200,
            "aggressive",
        ));
        parse(&acquire_request_slot(
            Some(workspace.path()),
            "c.example.com",
            "",
        ));
        let released = parse(&release_request_slot(
            Some(workspace.path()),
            "c.example.com",
            429,
            "balanced",
        ));
        assert_eq!(released["profile"], "balanced");
        assert_eq!(released["backoff_seconds"], 1.0);
    }

    #[test]
    fn backoff_is_per_host_for_429_and_503() {
        let workspace = tempfile::tempdir().unwrap();
        let clock = with_clock(100.0);
        parse(&set_noise_profile(Some(workspace.path()), "aggressive"));
        parse(&acquire_request_slot(
            Some(workspace.path()),
            "a.example.com",
            "",
        ));
        let released = parse(&release_request_slot(
            Some(workspace.path()),
            "a.example.com",
            429,
            "aggressive",
        ));
        assert_eq!(released["backoff_seconds"], 0.25);
        let denied = parse(&acquire_request_slot(
            Some(workspace.path()),
            "a.example.com",
            "",
        ));
        assert_eq!(denied["allowed"], false);
        assert!(denied["reason"].as_str().unwrap().contains("backing off"));
        let other = parse(&acquire_request_slot(
            Some(workspace.path()),
            "b.example.com",
            "",
        ));
        assert_eq!(other["allowed"], true);
        drop(clock);
        let _clock = with_clock(100.3);
        let retried = parse(&acquire_request_slot(
            Some(workspace.path()),
            "a.example.com",
            "",
        ));
        assert_eq!(retried["allowed"], true);

        parse(&acquire_request_slot(
            Some(workspace.path()),
            "c.example.com",
            "aggressive",
        ));
        let released = parse(&release_request_slot(
            Some(workspace.path()),
            "c.example.com",
            503,
            "aggressive",
        ));
        assert_eq!(released["backoff_seconds"], 0.25);
    }

    #[test]
    fn deny_write_behavior_matches_python() {
        let workspace = tempfile::tempdir().unwrap();
        let _clock = with_clock(100.0);
        parse(&set_noise_profile(Some(workspace.path()), "quiet"));
        parse(&acquire_request_slot(
            Some(workspace.path()),
            "deny.example.com",
            "",
        ));
        let before = fs::read(workspace.path().join("noise/state.json")).unwrap();
        let denied = parse(&acquire_request_slot(
            Some(workspace.path()),
            "deny.example.com",
            "",
        ));
        assert_eq!(denied["reason"], "per-host in-flight limit reached");
        let after = fs::read(workspace.path().join("noise/state.json")).unwrap();
        assert_eq!(before, after);
        parse(&release_request_slot(
            Some(workspace.path()),
            "deny.example.com",
            200,
            "quiet",
        ));
        let rate = parse(&acquire_request_slot(
            Some(workspace.path()),
            "deny.example.com",
            "",
        ));
        assert_eq!(rate["reason"], "per-host rate limit");
        parse(&acquire_request_slot(
            Some(workspace.path()),
            "back.example.com",
            "aggressive",
        ));
        parse(&release_request_slot(
            Some(workspace.path()),
            "back.example.com",
            429,
            "aggressive",
        ));
        let blocked = parse(&acquire_request_slot(
            Some(workspace.path()),
            "back.example.com",
            "aggressive",
        ));
        assert!(blocked["reason"].as_str().unwrap().contains("backing off"));
        let state: Value = serde_json::from_str(
            &fs::read_to_string(workspace.path().join("noise/state.json")).unwrap(),
        )
        .unwrap();
        assert!(
            state["hosts"]["back.example.com"]["blocked_until"]
                .as_f64()
                .unwrap()
                > 100.0
        );
    }

    #[test]
    fn invalid_profile_and_host_return_json_errors() {
        let workspace = tempfile::tempdir().unwrap();
        let acquire = parse(&acquire_request_slot(
            Some(workspace.path()),
            "ok.example.com",
            "turbo",
        ));
        assert!(
            acquire["error"]
                .as_str()
                .unwrap()
                .contains("unknown noise profile")
        );
        let host = parse(&acquire_request_slot(
            Some(workspace.path()),
            "ex ample.com",
            "",
        ));
        assert_eq!(host["error"], "host contains unsupported characters");
        let empty = parse(&acquire_request_slot(Some(workspace.path()), "", ""));
        assert_eq!(empty["error"], "host or url is required");
        let missing = parse(&release_request_slot(
            Some(workspace.path()),
            "missing.example.com",
            200,
            "balanced",
        ));
        assert_eq!(missing["error"], "no host state for missing.example.com");
        assert!(!workspace.path().join("noise/state.json").exists());
        let port = parse(&acquire_request_slot(
            Some(workspace.path()),
            "http://example.com:65536",
            "",
        ));
        assert_eq!(port["error"], "Port out of range 0-65535");
        fs::create_dir_all(workspace.path().join("noise")).unwrap();
        fs::write(workspace.path().join("noise/profile.json"), "{not json").unwrap();
        let broken_profile = parse(&noise_status(Some(workspace.path())));
        assert!(
            broken_profile["error"]
                .as_str()
                .unwrap()
                .starts_with("noise state is unreadable:")
        );
        fs::write(workspace.path().join("noise/profile.json"), "[]").unwrap();
        let malformed_profile = parse(&noise_status(Some(workspace.path())));
        assert_eq!(malformed_profile["error"], "noise state is malformed");
        parse(&set_noise_profile(Some(workspace.path()), "quiet"));
        fs::write(workspace.path().join("noise/state.json"), "{").unwrap();
        let broken_state = parse(&acquire_request_slot(
            Some(workspace.path()),
            "ok.example.com",
            "",
        ));
        assert!(
            broken_state["error"]
                .as_str()
                .unwrap()
                .starts_with("noise state is unreadable:")
        );
    }

    #[test]
    fn unbound_workspace_returns_json_error() {
        for raw in [
            set_noise_profile(None, "quiet"),
            acquire_request_slot(None, "example.com", ""),
            release_request_slot(None, "example.com", 200, "balanced"),
            noise_status(None),
            set_noise_profile(Some(Path::new("")), "quiet"),
        ] {
            assert_eq!(parse(&raw)["error"], UNBOUND);
        }
    }

    #[test]
    fn tools_attach_on_recon_and_exploit_live_roles() {
        let backend: BackendRef = Arc::new(StateBackend);
        for role in ["analyst", "recon", "exploit"] {
            let names: Vec<_> = roles::standard_tools(role, &[], &[], &[], &backend)
                .iter()
                .map(|tool| tool.name().to_string())
                .collect();
            for name in [
                "set_noise_profile",
                "acquire_request_slot",
                "release_request_slot",
                "noise_status",
            ] {
                assert_eq!(
                    names.iter().any(|attached| attached == name),
                    matches!(role, "recon" | "exploit"),
                    "{role} {name} attachment"
                );
            }
        }
    }

    fn tool_json(text: &str) -> Value {
        let trimmed = text.trim();
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            return value;
        }
        let start = trimmed.find('{').expect("noise tool json");
        let end = trimmed.rfind('}').expect("noise tool json");
        serde_json::from_str(&trimmed[start..=end]).expect("noise tool json")
    }

    async fn invoke_noise_text(name: &str, args: Value, workspace: Option<&str>) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai("", None, &[messages::ToolCall::new(name, args, "noise-1")]),
                json!("Paced."),
            ])),
            role: "analyst".into(),
            system_prompt: "Use NOISE tools as data.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: tools(),
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .expect("graph");
        let mut state = json!({"messages":[{"role":"user","content":"Pace the next request"}]});
        if let Some(workspace) = workspace {
            state["workspace_path"] = json!(workspace);
        }
        let output = Arc::new(graph).invoke(state).await.expect("invoke").value;
        let message = output["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some("noise-1"))
            .unwrap();
        messages::content_text(message)
    }

    async fn invoke_noise(name: &str, args: Value, workspace: Option<&str>) -> Value {
        tool_json(&invoke_noise_text(name, args, workspace).await)
    }

    #[tokio::test]
    async fn tool_refs_bind_workspace_and_reject_missing_host() {
        let workspace = tempfile::tempdir().unwrap();
        let set = invoke_noise(
            "set_noise_profile",
            json!({"profile": "quiet"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(set["profile"], "quiet");
        assert!(workspace.path().join("noise/profile.json").is_file());
        let acquired = invoke_noise(
            "acquire_request_slot",
            json!({"host": "https://api.example.com:8443/x"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(acquired["allowed"], true);
        assert_eq!(acquired["host"], "api.example.com:8443");
        let status = invoke_noise(
            "noise_status",
            json!({}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(status["profile"], "quiet");
        let released = invoke_noise(
            "release_request_slot",
            json!({"host": "api.example.com:8443", "status": 200, "profile": "quiet"}),
            Some(workspace.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(released["released"], true);
        let unbound = invoke_noise("noise_status", json!({}), None).await;
        assert_eq!(unbound["error"], UNBOUND);
        let unused = tempfile::tempdir().unwrap();
        let missing = invoke_noise_text(
            "acquire_request_slot",
            json!({}),
            Some(unused.path().to_str().unwrap()),
        )
        .await;
        assert!(
            missing.contains("Error invoking tool 'acquire_request_slot'")
                && missing.contains("host")
                && missing.to_lowercase().contains("required"),
            "{missing}"
        );
        assert!(!unused.path().join("noise").exists());
    }
}
