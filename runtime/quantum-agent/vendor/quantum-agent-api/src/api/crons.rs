//! `/runs/crons*` and `/threads/{id}/runs/crons`: scheduled runs.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use bytes::Bytes;
use chrono::Timelike;
use serde_json::{Map, Value, json};

use super::{as_answer, body_valid, field, field_i64, field_obj, field_str, json_with, no_content, ok, str_list, validate_uuid};
use crate::crons::{next_run_date, parse_tz};
use crate::error::{ApiError, ApiResult};
use crate::meta::During;
use crate::model::{Cron, contains, new_id, now, select_fields};
use crate::auth::passes;
use crate::state::{App, ReqAuth};

const CRON_FIELDS: [&str; 14] = [
    "cron_id", "assistant_id", "thread_id", "user_id", "end_time", "schedule", "timezone", "payload", "next_run_date", "metadata",
    "on_run_completed", "enabled", "created_at", "updated_at",
];

/// `Crons.put`: validate and store a new cron (`thread_id` for a thread cron).
async fn put(app: &App, who: &ReqAuth, thread_id: Option<String>, mut b: Map<String, Value>) -> ApiResult<Response> {
    if app.http_cfg.disable_webhooks {
        b.remove("webhook");
    }
    let tz = field_str(&b, "timezone").map(String::from);
    parse_tz(tz.as_deref()).map_err(ApiError::unprocessable)?;
    // custom auth: `crons.create` (may change the payload and the cron's metadata: the
    // reference's in-memory runtime adds `metadata` to the `CronsCreate` value and stores what the
    // handler left there), `assistants.read`, `threads.read` for a thread cron
    let value = json!({
        "payload": b, "schedule": field(&b, "schedule"), "cron_id": null, "thread_id": thread_id,
        "user_id": who.identity(), "end_time": field(&b, "end_time"), "metadata": field_obj(&b, "metadata"),
    });
    let (_, value) = app.authorize(who, "crons", "create", value).await?;
    if let Some(Value::Object(p)) = value.get("payload") {
        b = p.clone();
    }
    let metadata = value.get("metadata").and_then(Value::as_object).cloned().unwrap_or_else(|| field_obj(&b, "metadata"));
    // the reference's value carries the request's metadata object itself, so a handler's change
    // shows in the stored payload too
    if b.get("metadata").is_some_and(Value::is_object) {
        b.insert("metadata".into(), Value::Object(metadata.clone()));
    }
    if let Some(url) = field_str(&b, "webhook").filter(|u| !u.is_empty()) {
        crate::webhook::validate(url, &app.settings.webhooks).await?;
    }
    let schedule = field_str(&b, "schedule").unwrap_or_default().to_string();
    let cron_id = new_id();
    // the stored payload: the request without nulls, its configurable stamped with the cron id
    let mut payload: Map<String, Value> = b.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect();
    let config = payload.entry("config").or_insert_with(|| json!({}));
    if let Value::Object(c) = config {
        let configurable = c.entry("configurable").or_insert_with(|| json!({}));
        if let Value::Object(cc) = configurable {
            cc.insert("cron_id".into(), json!(cron_id));
        }
    }
    let next = next_run_date(&schedule, tz.as_deref()).map_err(ApiError::unprocessable)?;
    let aid_raw = field_str(&b, "assistant_id").unwrap_or_default();
    let Some(assistant) = app.assistant(aid_raw).await? else {
        if uuid::Uuid::parse_str(&app.assistant_id(aid_raw)).is_err() {
            return Err(ApiError::unprocessable(format!("Invalid assistant: '{aid_raw}'")));
        }
        return Err(app.worded(ApiError::not_found(format!("Assistant '{aid_raw}' not found")), || MISSING_CRON_TARGET.into()));
    };
    payload.insert("assistant_id".into(), json!(assistant.assistant_id));
    if app.auth.is_some() && assistant.metadata.get("created_by").and_then(Value::as_str) != Some("system") {
        let (af, _) = app.authorize(who, "assistants", "read", json!({"assistant_id": assistant.assistant_id})).await?;
        if !passes(&assistant.metadata, af.as_ref()) {
            return Err(app.worded(ApiError::not_found(format!("Assistant '{aid_raw}' not found")), || MISSING_CRON_TARGET.into()));
        }
    }
    if let Some(t) = &thread_id {
        let (tf, _) = app.authorize(who, "threads", "read", json!({"thread_id": t, "metadata": metadata})).await?;
        if !app.meta.thread_get(t).await?.is_some_and(|th| passes(&th.metadata, tf.as_ref())) {
            return Err(app.worded(
                ApiError::not_found(format!("Thread with ID '{t}' not found. Please verify the ID is correct and the thread hasn't been deleted or expired.")),
                || MISSING_CRON_TARGET.into(),
            ));
        }
    }
    let on_run_completed = match &thread_id {
        Some(_) => None,
        None => Some(field_str(&b, "on_run_completed").unwrap_or("delete").to_string()),
    };
    let t = now();
    let cron = Cron {
        cron_id,
        assistant_id: assistant.assistant_id,
        thread_id,
        user_id: who.identity().unwrap_or_default().to_string(),
        end_time: field_str(&b, "end_time").map(|t| stored_time(app, t)),
        schedule,
        timezone: tz,
        payload,
        next_run_date: next,
        metadata,
        on_run_completed,
        enabled: field(&b, "enabled").and_then(Value::as_bool).unwrap_or(true),
        created_at: t.clone(),
        updated_at: t,
    };
    app.meta.cron_put(cron.clone()).await.during(|| format!("failed to insert cron into database: {}", cron.cron_id))?;
    tracing::info!(cron_id = %cron.cron_id, schedule = %cron.schedule, "cron created");
    Ok(ok(as_answer(app, cron.to_json())))
}

/// Upstream's Postgres runtime stores the time in UTC, to the millisecond, and reads a time without
/// an offset (or a bare date) as UTC; `quantum-agent dev` keeps the request's offset.
fn stored_time(app: &App, t: &str) -> String {
    if !app.meta.is_postgres_runtime() {
        return chrono::DateTime::parse_from_rfc3339(t).map_or_else(|_| t.to_string(), |d| crate::crons::isoformat(&d));
    }
    let utc = chrono::DateTime::parse_from_rfc3339(t)
        .or_else(|_| chrono::DateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .map(|d| d.to_utc())
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S%.f").map(|d| d.and_utc()))
        .or_else(|_| chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d").map(|d| d.and_time(chrono::NaiveTime::MIN).and_utc()));
    match utc {
        Ok(d) => crate::crons::iso(d.with_nanosecond(d.nanosecond() / 1_000_000 * 1_000_000).unwrap_or(d)),
        Err(_) => t.to_string(),
    }
}

pub async fn create(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    put(&app, &who, None, body_valid(&body, "CronCreate")?).await
}

pub async fn create_for_thread(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, body: Bytes) -> ApiResult<Response> {
    validate_uuid(&id, "thread")?;
    put(&app, &who, Some(id), body_valid(&body, "ThreadCronCreate")?).await
}

/// The cron if the request may `action` it (custom auth filter on its metadata).
async fn authorized(app: &App, who: &ReqAuth, id: &str, action: &str) -> ApiResult<Option<Cron>> {
    let (filter, _) = app.authorize(who, "crons", action, json!({"cron_id": id})).await?;
    Ok(app.meta.cron_get(id).await?.filter(|c| passes(&c.metadata, filter.as_ref())))
}

/// Upstream's core quotes the id only when a new schedule or timezone makes it read the stored cron.
fn patch_missing(app: &App, id: &str, b: &Map<String, Value>) -> ApiError {
    let quoted = b.contains_key("schedule") || b.contains_key("timezone");
    app.worded(ApiError::not_found(format!("Cron '{id}' not found")), || if quoted { format!("cron '{id}' not found") } else { format!("cron {id} not found") })
}

const MISSING_CRON_TARGET: &str = "assistant or thread not found";

fn cron_missing(app: &App, id: &str, dev_error: ApiError) -> ApiError {
    app.worded(dev_error, || format!("cron {id} not found"))
}

pub async fn get_one(State(app): State<App>, who: ReqAuth, Path(id): Path<String>) -> ApiResult<Response> {
    validate_uuid(&id, "cron")?;
    let c = authorized(&app, &who, &id, "read").await?.ok_or_else(|| cron_missing(&app, &id, ApiError::not_found_generic()))?;
    Ok(ok(as_answer(&app, c.to_json())))
}

pub async fn delete(State(app): State<App>, who: ReqAuth, Path(id): Path<String>) -> ApiResult<Response> {
    validate_uuid(&id, "cron")?;
    let failed = || format!("failed to delete cron from database: {id}");
    if authorized(&app, &who, &id, "delete").await.map_err(|e| e.as_failure_of(failed))?.is_none() || !app.meta.cron_delete(&id).await.during(failed)? {
        return Err(cron_missing(&app, &id, ApiError::not_found_generic()));
    }
    Ok(no_content())
}

/// `PATCH /runs/crons/{id}`: schedule/timezone (next run recomputed), end time (`null` clears),
/// enabled, on_run_completed, metadata (merged); the patch is also merged into the payload.
pub async fn update(State(app): State<App>, who: ReqAuth, Path(id): Path<String>, body: Bytes) -> ApiResult<Response> {
    validate_uuid(&id, "cron")?;
    let mut b = body_valid(&body, "CronPatch")?;
    if b.is_empty() {
        return Err(ApiError::bad_request("Request body cannot be empty"));
    }
    if app.http_cfg.disable_webhooks {
        b.remove("webhook");
    }
    if authorized(&app, &who, &id, "update").await?.is_none() && app.meta.cron_get(&id).await?.is_some() {
        return Err(patch_missing(&app, &id, &b));
    }
    let tz = field_str(&b, "timezone").map(String::from);
    parse_tz(tz.as_deref()).map_err(ApiError::unprocessable)?;
    if let Some(url) = field_str(&b, "webhook").filter(|u| !u.is_empty()) {
        crate::webhook::validate(url, &app.settings.webhooks).await?;
    }
    // an explicit `end_time: null` clears it; an absent key leaves it
    let clear_end = b.get("end_time").is_some_and(Value::is_null);
    let existing = app.meta.cron_get(&id).await?.ok_or_else(|| patch_missing(&app, &id, &b))?;
    let schedule = field_str(&b, "schedule").map(String::from);
    let next = match (&schedule, &tz) {
        (Some(s), _) => Some(next_run_date(s, tz.as_deref().or(existing.timezone.as_deref())).map_err(ApiError::unprocessable)?),
        (None, Some(z)) => Some(next_run_date(&existing.schedule, Some(z)).map_err(ApiError::unprocessable)?),
        (None, None) => None,
    };
    let t = now();
    let updated = app
        .meta
        .cron_modify(&id, &mut |c: &mut Cron| {
            if let Some(z) = &tz {
                c.timezone = Some(z.clone());
            }
            if let Some(s) = &schedule {
                c.schedule = s.clone();
            }
            if let Some(n) = &next {
                c.next_run_date = n.clone();
            }
            if clear_end {
                c.end_time = None;
            } else if let Some(e) = field_str(&b, "end_time") {
                c.end_time = Some(stored_time(&app, e));
            }
            if let Some(e) = field(&b, "enabled").and_then(Value::as_bool) {
                c.enabled = e;
            }
            if let Some(o) = field_str(&b, "on_run_completed") {
                c.on_run_completed = Some(o.into());
            }
            if let Some(Value::Object(m)) = field(&b, "metadata") {
                c.metadata.extend(m.clone());
            }
            // the payload takes the patch, keeping its assistant and cron id
            let assistant_id = c.payload.get("assistant_id").cloned();
            c.payload.extend(b.clone());
            if let Some(a) = assistant_id {
                c.payload.insert("assistant_id".into(), a);
            }
            let config = c.payload.entry("config").or_insert_with(|| json!({}));
            if !config.is_object() {
                *config = json!({});
            }
            if let Value::Object(cfg) = config {
                let configurable = cfg.entry("configurable").or_insert_with(|| json!({}));
                if !configurable.is_object() {
                    *configurable = json!({});
                }
                if let Value::Object(cc) = configurable {
                    cc.insert("cron_id".into(), json!(id));
                }
            }
            c.updated_at = t.clone();
        })
        .await
        .during(|| format!("failed to patch cron in database: {id}"))?
        .ok_or_else(|| patch_missing(&app, &id, &b))?;
    Ok(ok(as_answer(&app, updated.to_json())))
}

/// Crons matching a search/count body (and the custom-auth filters: the cron's own, and its
/// thread's for thread crons).
async fn filtered(app: &App, who: &ReqAuth, b: &Map<String, Value>) -> ApiResult<Vec<Cron>> {
    let value = json!({"assistant_id": field(b, "assistant_id"), "thread_id": field(b, "thread_id"), "limit": field_i64(b, "limit", 10), "offset": field_i64(b, "offset", 0)});
    let (cf, _) = app.authorize(who, "crons", "search", value).await?;
    let tid_q = field_str(b, "thread_id");
    let (tf, _) = match tid_q {
        Some(t) => app.authorize(who, "threads", "read", json!({"thread_id": t})).await?,
        None => app.authorize(who, "threads", "search", json!({})).await?,
    };
    let rows = filtered_plain(app, b).await?;
    let mut out = Vec::new();
    for c in rows {
        if !passes(&c.metadata, cf.as_ref()) {
            continue;
        }
        if let (Some(f), Some(t)) = (&tf, &c.thread_id)
            && !app.meta.thread_get(t).await?.is_some_and(|th| crate::auth::filter_matches(&th.metadata, f))
        {
            continue;
        }
        out.push(c);
    }
    Ok(out)
}

async fn filtered_plain(app: &App, b: &Map<String, Value>) -> ApiResult<Vec<Cron>> {
    let aid = field_str(b, "assistant_id");
    let tid = field_str(b, "thread_id");
    if let Some(a) = aid {
        validate_uuid(a, "assistant")?;
    }
    if let Some(t) = tid {
        validate_uuid(t, "thread")?;
    }
    let enabled = field(b, "enabled").and_then(Value::as_bool);
    let md = field(b, "metadata").filter(|m| m.as_object().is_some_and(|m| !m.is_empty())).cloned();
    Ok(app
        .meta
        .cron_list()
        .await?
        .into_iter()
        .filter(|c| aid.is_none_or(|a| c.assistant_id == a))
        .filter(|c| tid.is_none_or(|t| c.thread_id.as_deref() == Some(t)))
        .filter(|c| enabled.is_none_or(|e| c.enabled == e))
        .filter(|c| md.as_ref().is_none_or(|m| contains(&Value::Object(c.metadata.clone()), m)))
        .collect())
}

pub async fn search(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "CronSearch")?;
    let select = str_list(field(&b, "select")).filter(|s| !s.is_empty());
    if let Some(bad) = select.iter().flatten().find(|f| !CRON_FIELDS.contains(&f.as_str())) {
        return Err(ApiError::unprocessable(format!("Invalid select field: {bad}")));
    }
    let mut rows = filtered(&app, &who, &b).await.map_err(|e| e.as_failure_of(|| "failed to search crons from database".into()))?;
    let asc = field_str(&b, "sort_order") == Some("asc");
    match field_str(&b, "sort_by") {
        None => rows.sort_by(|a, b| b.created_at.cmp(&a.created_at)),
        Some(k) => {
            let key = |c: &Cron| -> String {
                match k {
                    "cron_id" => c.cron_id.to_lowercase(),
                    "assistant_id" => c.assistant_id.to_lowercase(),
                    "thread_id" => c.thread_id.clone().unwrap_or_default().to_lowercase(),
                    "next_run_date" => c.next_run_date.clone(),
                    "end_time" => c.end_time.clone().unwrap_or_default(),
                    "created_at" => c.created_at.clone(),
                    _ => c.updated_at.clone(),
                }
            };
            rows.sort_by_key(key);
            if !asc {
                rows.reverse();
            }
        }
    }
    let (limit, offset) = (field_i64(&b, "limit", 10).max(0) as usize, field_i64(&b, "offset", 0).max(0) as usize);
    let total = rows.len();
    let page: Vec<Value> = rows.iter().skip(offset).take(limit).map(|c| select_fields(as_answer(&app, c.to_json()), select.as_deref())).collect();
    let mut headers = Vec::new();
    if offset + limit < total {
        headers.push(("x-pagination-next", (offset + limit).to_string()));
    }
    Ok(json_with(StatusCode::OK, Value::Array(page), &headers))
}

pub async fn count(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let mut b = body_valid(&body, "CronCountRequest")?;
    b.remove("enabled");
    Ok(ok(json!(filtered(&app, &who, &b).await.map_err(|e| e.as_failure_of(|| "failed to count crons from database".into()))?.len())))
}
