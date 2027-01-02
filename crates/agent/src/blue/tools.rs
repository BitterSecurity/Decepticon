use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use reqwest::redirect::Policy;
use serde_json::{Value, json};

const DEFAULT_SENSOR: &str = "http://127.0.0.1:18081";
const DEFAULT_MONITOR: &str = "http://127.0.0.1:18085";

#[derive(Clone, Debug)]
pub struct SensorEndpoints {
    pub sensor: String,
    pub monitor: String,
}

impl SensorEndpoints {
    pub fn from_env() -> Result<Self, String> {
        Ok(Self {
            sensor: http_url("BLUE_SENSOR_URL", DEFAULT_SENSOR)?,
            monitor: http_url("BLUE_MONITOR_URL", DEFAULT_MONITOR)?,
        })
    }
}

fn http_url(name: &str, default: &str) -> Result<String, String> {
    let raw = std::env::var(name).unwrap_or_else(|_| default.to_owned());
    parse_http_url(&raw).map_err(|error| format!("{name} {error}"))
}

pub fn parse_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(trimmed).map_err(|_| "must be an HTTP URL".to_owned())?;
    if url.scheme() != "http" {
        return Err("must use HTTP".into());
    }
    if url.host_str().is_none() {
        return Err("must be an HTTP URL".into());
    }
    Ok(trimmed.to_owned())
}

fn client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|error| error.to_string())
}

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{\"error\":\"encode failed\"}".into())
}

fn error_json(error: impl AsRef<str>, extra: Value) -> String {
    let mut body = extra;
    if let Some(object) = body.as_object_mut() {
        object.insert("error".into(), json!(error.as_ref()));
    }
    compact(&body)
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    response.json().await.map_err(|error| error.to_string())
}

pub async fn scan(limit: i64, endpoints: &SensorEndpoints) -> String {
    if !(1..=100).contains(&limit) {
        return compact(&json!({"error": "limit must be between 1 and 100"}));
    }
    match scan_inner(limit, endpoints).await {
        Ok(body) => body,
        Err(error) => error_json(
            error,
            json!({"sensor_url": endpoints.sensor, "monitor_url": endpoints.monitor}),
        ),
    }
}

async fn scan_inner(limit: i64, endpoints: &SensorEndpoints) -> Result<String, String> {
    let client = client(10)?;
    let metrics = get_json(&client, &format!("{}/metrics", endpoints.sensor)).await?;
    let latest = metrics
        .get("latest_seq")
        .and_then(Value::as_i64)
        .ok_or_else(|| "latest_seq".to_owned())?;
    let events = get_json(
        &client,
        &format!(
            "{}/events?after={}&limit={limit}",
            endpoints.sensor,
            (latest - limit).max(0)
        ),
    )
    .await?;
    let incidents = get_json(
        &client,
        &format!("{}/incidents?limit={limit}", endpoints.monitor),
    )
    .await?;
    let source_limit = limit.min(20);
    let source_response = client
        .get(format!("{}/sources?limit={source_limit}", endpoints.sensor))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let (sources, sources_available) = if source_response.status().as_u16() == 404 {
        (json!([]), false)
    } else if source_response.status().is_success() {
        let body: Value = source_response
            .json()
            .await
            .map_err(|error| error.to_string())?;
        (
            body.get("sources").cloned().unwrap_or_else(|| json!([])),
            true,
        )
    } else {
        return Err(format!("HTTP {}", source_response.status().as_u16()));
    };
    Ok(compact(&json!({
        "sensor_metrics": metrics,
        "sources": sources,
        "sources_available": sources_available,
        "events": events.get("events").cloned().unwrap_or_else(|| json!([])),
        "incidents": incidents.get("incidents").cloned().unwrap_or_else(|| json!([])),
    })))
}

pub async fn events(after: i64, limit: i64, endpoints: &SensorEndpoints) -> String {
    if after < 0 || !(1..=100).contains(&limit) {
        return compact(&json!({"error": "after must be nonnegative and limit 1-100"}));
    }
    let client = match client(10) {
        Ok(client) => client,
        Err(error) => return error_json(error, json!({"sensor_url": endpoints.sensor})),
    };
    match get_json(
        &client,
        &format!("{}/events?after={after}&limit={limit}", endpoints.sensor),
    )
    .await
    {
        Ok(body) => compact(&body),
        Err(error) => error_json(error, json!({"sensor_url": endpoints.sensor})),
    }
}

pub async fn search(
    field: &str,
    value: &str,
    limit: i64,
    before: Option<i64>,
    endpoints: &SensorEndpoints,
) -> String {
    if !matches!(field, "request_id" | "trace_id" | "source") || !(1..=256).contains(&value.len()) {
        return compact(&json!({
            "error": "field must be request_id, trace_id, or source; value 1-256 chars"
        }));
    }
    if !(1..=100).contains(&limit) || before.is_some_and(|seq| seq < 1) {
        return compact(&json!({"error": "limit must be 1-100 and before a positive sequence"}));
    }
    let mut url = format!(
        "{}/search?field={}&value={}&limit={limit}",
        endpoints.sensor,
        urlencoding(field),
        urlencoding(value)
    );
    if let Some(before) = before {
        url.push_str(&format!("&before={before}"));
    }
    let client = match client(10) {
        Ok(client) => client,
        Err(error) => return error_json(error, json!({"sensor_url": endpoints.sensor})),
    };
    match get_json(&client, &url).await {
        Ok(body) => compact(&body),
        Err(error) => error_json(error, json!({"sensor_url": endpoints.sensor})),
    }
}

pub async fn timeline(
    start_at: &str,
    end_at: &str,
    source: Option<&str>,
    limit: i64,
    before: Option<i64>,
    endpoints: &SensorEndpoints,
) -> String {
    let window = match parse_window(start_at, end_at) {
        Ok(window) => window,
        Err(()) => {
            return compact(&json!({
                "error": "start_at and end_at need a timezone and a window of at most one hour"
            }));
        }
    };
    if source.is_some_and(|value| !(1..=256).contains(&value.len())) {
        return compact(&json!({"error": "source must be 1-256 characters"}));
    }
    if !(1..=100).contains(&limit) || before.is_some_and(|seq| seq < 1) {
        return compact(&json!({"error": "limit must be 1-100 and before a positive sequence"}));
    }
    let mut url = format!(
        "{}/timeline?start_at={}&end_at={}&limit={limit}",
        endpoints.sensor,
        urlencoding(&window.0),
        urlencoding(&window.1)
    );
    if let Some(source) = source {
        url.push_str("&source=");
        url.push_str(&urlencoding(source));
    }
    if let Some(before) = before {
        url.push_str(&format!("&before={before}"));
    }
    let client = match client(10) {
        Ok(client) => client,
        Err(error) => return error_json(error, json!({"sensor_url": endpoints.sensor})),
    };
    match get_json(&client, &url).await {
        Ok(body) => compact(&body),
        Err(error) => error_json(error, json!({"sensor_url": endpoints.sensor})),
    }
}

fn parse_window(start_at: &str, end_at: &str) -> Result<(String, String), ()> {
    let start = parse_aware(start_at)?;
    let end = parse_aware(end_at)?;
    let seconds = (end - start).num_milliseconds() as f64 / 1000.0;
    if !(seconds > 0.0 && seconds <= 3600.0) {
        return Err(());
    }
    Ok((
        start.to_rfc3339_opts(SecondsFormat::Secs, false),
        end.to_rfc3339_opts(SecondsFormat::Secs, false),
    ))
}

fn parse_aware(raw: &str) -> Result<DateTime<Utc>, ()> {
    let normalized = raw.replace('Z', "+00:00");
    DateTime::parse_from_rfc3339(&normalized)
        .or_else(|_| DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .map(|value| value.with_timezone(&Utc))
        .map_err(|_| ())
}

pub async fn body(reference: &str, max_bytes: i64, endpoints: &SensorEndpoints) -> String {
    if !is_body_ref(reference) {
        return compact(&json!({"error": "invalid body reference"}));
    }
    if !(1..=262144).contains(&max_bytes) {
        return compact(&json!({"error": "max_bytes must be between 1 and 262144"}));
    }
    match body_inner(reference, max_bytes as usize, endpoints).await {
        Ok(body) => body,
        Err(error) => error_json(error, json!({"ref": reference})),
    }
}

fn is_body_ref(reference: &str) -> bool {
    reference.len() == 32
        && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
        && reference.bytes().all(|byte| !byte.is_ascii_uppercase())
}

async fn body_inner(
    reference: &str,
    max_bytes: usize,
    endpoints: &SensorEndpoints,
) -> Result<String, String> {
    let client = client(30)?;
    let response = client
        .get(format!("{}/bodies/{reference}", endpoints.sensor))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let total = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    let preview = &bytes[..bytes.len().min(max_bytes)];
    Ok(compact(&json!({
        "ref": reference,
        "total_bytes": total,
        "preview_bytes": preview.len(),
        "preview_utf8": String::from_utf8_lossy(preview),
        "preview_limited": total > preview.len(),
    })))
}

fn urlencoding(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn arg_i64(args: &serde_json::Map<String, Value>, key: &str, default: i64) -> i64 {
    args.get(key)
        .and_then(|value| value.as_i64().or_else(|| value.as_u64().map(|n| n as i64)))
        .unwrap_or(default)
}

fn arg_text<'a>(args: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

fn endpoints_or_error() -> Result<SensorEndpoints, String> {
    SensorEndpoints::from_env()
}

pub fn tools() -> Vec<ToolRef> {
    let scan_tool = tool_fn(
        "blue_sensor_scan",
        "Read real local target events and automatic Blue Cell incidents.",
        json!({"type":"object","properties":{"limit":{"type":"integer","default":50}}}),
        |args, _runtime| async move {
            let endpoints = match endpoints_or_error() {
                Ok(endpoints) => endpoints,
                Err(error) => {
                    return Ok::<_, Fail>(json!(compact(&json!({"error": error}))));
                }
            };
            Ok(json!(scan(arg_i64(&args, "limit", 50), &endpoints).await))
        },
    )
    .into_ref();
    let events_tool = tool_fn(
        "blue_sensor_events",
        "Read target telemetry after an exact receiver sequence for incident correlation.",
        json!({"type":"object","properties":{"after":{"type":"integer"},"limit":{"type":"integer","default":20}},"required":["after"]}),
        |args, _runtime| async move {
            let endpoints = match endpoints_or_error() {
                Ok(endpoints) => endpoints,
                Err(error) => {
                    return Ok::<_, Fail>(json!(compact(&json!({"error": error}))));
                }
            };
            Ok(json!(
                events(
                    arg_i64(&args, "after", -1),
                    arg_i64(&args, "limit", 20),
                    &endpoints
                )
                .await
            ))
        },
    )
    .into_ref();
    let search_tool = tool_fn(
        "blue_sensor_search",
        "Find target evidence by exact request_id, trace_id, or trusted source.",
        json!({"type":"object","properties":{"field":{"type":"string"},"value":{"type":"string"},"limit":{"type":"integer","default":20},"before":{"type":"integer"}},"required":["field","value"]}),
        |args, _runtime| async move {
            let endpoints = match endpoints_or_error() {
                Ok(endpoints) => endpoints,
                Err(error) => {
                    return Ok::<_, Fail>(json!(compact(&json!({"error": error}))));
                }
            };
            let before = args.get("before").and_then(Value::as_i64);
            Ok(json!(
                search(
                    arg_text(&args, "field"),
                    arg_text(&args, "value"),
                    arg_i64(&args, "limit", 20),
                    before,
                    &endpoints
                )
                .await
            ))
        },
    )
    .into_ref();
    let timeline_tool = tool_fn(
        "blue_sensor_timeline",
        "Read target events in a bounded receiver-time window for incident correlation.",
        json!({"type":"object","properties":{"start_at":{"type":"string"},"end_at":{"type":"string"},"source":{"type":"string"},"limit":{"type":"integer","default":50},"before":{"type":"integer"}},"required":["start_at","end_at"]}),
        |args, _runtime| async move {
            let endpoints = match endpoints_or_error() {
                Ok(endpoints) => endpoints,
                Err(error) => {
                    return Ok::<_, Fail>(json!(compact(&json!({"error": error}))));
                }
            };
            let source = args.get("source").and_then(Value::as_str);
            let before = args.get("before").and_then(Value::as_i64);
            Ok(json!(
                timeline(
                    arg_text(&args, "start_at"),
                    arg_text(&args, "end_at"),
                    source,
                    arg_i64(&args, "limit", 50),
                    before,
                    &endpoints
                )
                .await
            ))
        },
    )
    .into_ref();
    let body_tool = tool_fn(
        "blue_sensor_body",
        "Inspect a bounded preview of a request body captured by the local target sensor.",
        json!({"type":"object","properties":{"ref":{"type":"string"},"max_bytes":{"type":"integer","default":65536}},"required":["ref"]}),
        |args, _runtime| async move {
            let endpoints = match endpoints_or_error() {
                Ok(endpoints) => endpoints,
                Err(error) => {
                    return Ok::<_, Fail>(json!(compact(&json!({"error": error}))));
                }
            };
            Ok(json!(
                body(
                    arg_text(&args, "ref"),
                    arg_i64(&args, "max_bytes", 65536),
                    &endpoints
                )
                .await
            ))
        },
    )
    .into_ref();
    vec![
        scan_tool,
        events_tool,
        search_tool,
        timeline_tool,
        body_tool,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{Path, Query},
        http::StatusCode,
        routing::get,
    };
    use serde::Deserialize;
    use tokio::net::TcpListener;

    #[derive(Deserialize)]
    struct Page {
        after: Option<i64>,
        limit: Option<i64>,
        field: Option<String>,
        value: Option<String>,
        before: Option<i64>,
        start_at: Option<String>,
        end_at: Option<String>,
        source: Option<String>,
    }

    async fn spawn_fixture() -> (SensorEndpoints, tokio::task::JoinHandle<()>) {
        let sensor = Router::new()
            .route(
                "/metrics",
                get(|| async { Json(json!({"latest_seq": 12, "ok": true})) }),
            )
            .route(
                "/events",
                get(|Query(page): Query<Page>| async move {
                    Json(json!({
                        "events": [{"seq": page.after.unwrap_or(0) + 1, "limit": page.limit}],
                        "has_more": false
                    }))
                }),
            )
            .route(
                "/sources",
                get(|| async { (StatusCode::NOT_FOUND, "missing") }),
            )
            .route(
                "/search",
                get(|Query(page): Query<Page>| async move {
                    Json(json!({
                        "events": [{"field": page.field, "value": page.value, "before": page.before}],
                    }))
                }),
            )
            .route(
                "/timeline",
                get(|Query(page): Query<Page>| async move {
                    Json(json!({
                        "events": [{
                            "start_at": page.start_at,
                            "end_at": page.end_at,
                            "source": page.source
                        }]
                    }))
                }),
            )
            .route(
                "/bodies/{reference}",
                get(|Path(reference): Path<String>| async move {
                    format!("hello-{reference:.4}xxxx")
                }),
            );
        let monitor = Router::new().route(
            "/incidents",
            get(|| async { Json(json!({"incidents": [{"id": "inc-1"}]})) }),
        );
        let sensor_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let monitor_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sensor_addr = sensor_listener.local_addr().unwrap();
        let monitor_addr = monitor_listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let sensor_serve = axum::serve(sensor_listener, sensor);
            let monitor_serve = axum::serve(monitor_listener, monitor);
            tokio::select! {
                _ = sensor_serve => {}
                _ = monitor_serve => {}
            }
        });
        (
            SensorEndpoints {
                sensor: format!("http://{sensor_addr}"),
                monitor: format!("http://{monitor_addr}"),
            },
            handle,
        )
    }

    fn parse(body: &str) -> Value {
        serde_json::from_str(body).expect(body)
    }

    #[test]
    fn http_only_urls_and_loopback_defaults() {
        assert_eq!(
            parse_http_url("http://127.0.0.1:18081/").unwrap(),
            "http://127.0.0.1:18081"
        );
        assert!(parse_http_url("https://127.0.0.1:18081").is_err());
        assert_eq!(DEFAULT_SENSOR, "http://127.0.0.1:18081");
        assert_eq!(DEFAULT_MONITOR, "http://127.0.0.1:18085");
    }

    #[tokio::test]
    async fn tools_read_fixture_sensor_and_monitor_and_keep_pin_error_shapes() {
        let (endpoints, server) = spawn_fixture().await;
        let scanned = parse(&scan(5, &endpoints).await);
        assert_eq!(scanned["sensor_metrics"]["latest_seq"], 12);
        assert_eq!(scanned["sources_available"], false);
        assert_eq!(scanned["events"][0]["seq"], 8);
        assert_eq!(scanned["incidents"][0]["id"], "inc-1");

        let page = parse(&events(3, 2, &endpoints).await);
        assert_eq!(page["events"][0]["seq"], 4);

        let found = parse(&search("request_id", "abc", 5, Some(9), &endpoints).await);
        assert_eq!(found["events"][0]["value"], "abc");
        assert_eq!(found["events"][0]["before"], 9);

        let timed = parse(
            &timeline(
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:30:00Z",
                Some("proxy"),
                10,
                None,
                &endpoints,
            )
            .await,
        );
        assert_eq!(timed["events"][0]["source"], "proxy");

        let preview = parse(&body("0123456789abcdef0123456789abcdef", 4, &endpoints).await);
        assert_eq!(preview["preview_bytes"], 4);
        assert_eq!(preview["preview_limited"], true);

        assert_eq!(
            parse(&scan(0, &endpoints).await)["error"],
            "limit must be between 1 and 100"
        );
        assert_eq!(
            parse(&events(-1, 2, &endpoints).await)["error"],
            "after must be nonnegative and limit 1-100"
        );
        assert_eq!(
            parse(&search("host", "abc", 5, None, &endpoints).await)["error"],
            "field must be request_id, trace_id, or source; value 1-256 chars"
        );
        assert_eq!(
            parse(
                &timeline(
                    "2026-01-01T00:00:00",
                    "2026-01-01T00:30:00Z",
                    None,
                    10,
                    None,
                    &endpoints
                )
                .await
            )["error"],
            "start_at and end_at need a timezone and a window of at most one hour"
        );
        assert_eq!(
            parse(&body("not-a-ref", 16, &endpoints).await)["error"],
            "invalid body reference"
        );
        server.abort();
    }
}
