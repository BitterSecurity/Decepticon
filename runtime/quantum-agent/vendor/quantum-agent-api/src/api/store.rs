//! `/store/*`: the long-term store shared by every run.

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::response::Response;
use bytes::Bytes;
use quantum_agent::store::base::{IndexSpec, Item};
use serde_json::{Value, json};

use super::{body_valid, field, field_i64, field_str, no_content, ok, str_list};
use crate::error::{ApiError, ApiResult};
use crate::state::{App, ReqAuth};

/// An item as the API answers it (its value decrypted when encryption is on).
fn item_json(app: &App, i: &Item) -> ApiResult<Value> {
    let value = match &app.encryption {
        Some(e) if !app.store_codec => e.decrypt_store_value(i.value.clone()).map_err(ApiError::internal)?,
        _ => i.value.clone(),
    };
    Ok(json!({"namespace": i.namespace, "key": i.key, "value": value, "created_at": i.created_at, "updated_at": i.updated_at}))
}

fn store_error(e: quantum_agent::checkpoint::value::Error) -> ApiError {
    match e.kind() {
        // the database failing (unreachable, restarted, a query error): the reference's unhandled
        // driver exception, a 500 (503 with no connection in time)
        "OperationalError" | "PgError" | "StoreError" => crate::meta::DbError::from(e).into(),
        _ => ApiError::unprocessable(e.str_py()),
    }
}

/// After a store handler: the namespace it left (`Namespace must be a list of labels` /
/// `Namespace label 'x' must be a non-empty string without periods`, 422).
fn handler_namespace(v: &Value, key: &str) -> ApiResult<Vec<String>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|l| match l.as_str() {
                Some(s) if !s.is_empty() && !s.contains('.') => Ok(s.to_string()),
                _ => Err(ApiError::unprocessable(format!("Namespace label '{}' must be a non-empty string without periods", l.as_str().map(String::from).unwrap_or_else(|| l.to_string())))),
            })
            .collect(),
        Some(_) => Err(ApiError::unprocessable("Namespace must be a list of labels")),
    }
}

pub async fn put_item(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let mut b = body_valid(&body, "StorePutRequest")?;
    if app.auth.is_some() {
        let v = json!({"namespace": field(&b, "namespace"), "key": field(&b, "key"), "value": field(&b, "value"), "index": field(&b, "index")});
        let (_, v) = app.authorize(&who, "store", "put", v).await?;
        b.insert("namespace".into(), json!(handler_namespace(&v, "namespace")?));
        for k in ["key", "value", "index"] {
            if let Some(x) = v.get(k) {
                b.insert(k.into(), x.clone());
            }
        }
    }
    let ns = str_list(field(&b, "namespace")).unwrap_or_default();
    let key = field_str(&b, "key").unwrap_or_default();
    let value = field(&b, "value").and_then(Value::as_object).cloned().unwrap_or_default();
    let index = match field(&b, "index") {
        Some(Value::Bool(false)) => IndexSpec::Off,
        Some(Value::Array(a)) => IndexSpec::Fields(a.iter().filter_map(|v| v.as_str().map(String::from)).collect()),
        _ => IndexSpec::Default,
    };
    let ttl = field(&b, "ttl").and_then(Value::as_f64);
    let value = match &app.encryption {
        Some(e) if !app.store_codec => e.encrypt_store_value(value).map_err(ApiError::internal)?,
        _ => value,
    };
    app.store.put(&ns, key, value, index, ttl).await.map_err(store_error)?;
    Ok(no_content())
}

pub async fn get_item(State(app): State<App>, who: ReqAuth, Query(q): Query<HashMap<String, String>>) -> ApiResult<Response> {
    let mut ns: Vec<String> = q.get("namespace").map(|s| s.split('.').map(String::from).collect()).unwrap_or_default();
    let mut key = q.get("key").cloned().unwrap_or_default();
    if app.auth.is_some() {
        let (_, v) = app.authorize(&who, "store", "get", json!({"namespace": ns, "key": key})).await?;
        ns = handler_namespace(&v, "namespace")?;
        key = v.get("key").and_then(Value::as_str).map(String::from).unwrap_or(key);
    }
    let item = app.store.get(&ns, &key).await.map_err(store_error)?;
    Ok(ok(match &item {
        Some(i) => item_json(&app, i)?,
        None => Value::Null,
    }))
}

pub async fn delete_item(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "StoreDeleteRequest")?;
    let mut ns = str_list(field(&b, "namespace")).unwrap_or_default();
    let mut key = field_str(&b, "key").unwrap_or_default().to_string();
    if app.auth.is_some() {
        let (_, v) = app.authorize(&who, "store", "delete", json!({"namespace": ns, "key": key})).await?;
        ns = handler_namespace(&v, "namespace")?;
        key = v.get("key").and_then(Value::as_str).map(String::from).unwrap_or(key);
    }
    let key = key.as_str();
    app.store.delete(&ns, key).await.map_err(store_error)?;
    Ok(no_content())
}

pub async fn search(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "StoreSearchRequest")?;
    let mut prefix = str_list(field(&b, "namespace_prefix")).unwrap_or_default();
    let mut filter = field(&b, "filter").and_then(Value::as_object).cloned();
    let (mut limit, mut offset) = (field_i64(&b, "limit", 10), field_i64(&b, "offset", 0));
    let mut query = field_str(&b, "query").map(String::from);
    if app.auth.is_some() {
        let v = json!({"namespace": prefix, "filter": filter, "limit": limit, "offset": offset, "query": query});
        let (auth_filter, v) = app.authorize(&who, "store", "search", v).await?;
        prefix = handler_namespace(&v, "namespace")?;
        filter = v.get("filter").and_then(Value::as_object).cloned();
        limit = v.get("limit").and_then(Value::as_i64).unwrap_or(limit);
        offset = v.get("offset").and_then(Value::as_i64).unwrap_or(offset);
        query = v.get("query").and_then(Value::as_str).map(String::from);
        // the handler's filter is ANDed with the request's
        if let Some(af) = auth_filter {
            let mut f = filter.unwrap_or_default();
            for (k, val) in af {
                if f.get(&k).is_some_and(|x| x != &val) {
                    return Ok(ok(json!({"items": []})));
                }
                f.insert(k, val);
            }
            filter = Some(f);
        }
    }
    let items = app.store.search(&prefix, query.as_deref(), filter, limit, offset).await.map_err(store_error)?;
    let mut rows: Vec<Value> = Vec::with_capacity(items.len());
    for s in &items {
        let mut v = item_json(&app, &s.item)?;
        v["score"] = json!(s.score);
        rows.push(v);
    }
    Ok(ok(json!({ "items": rows })))
}

pub async fn namespaces(State(app): State<App>, who: ReqAuth, body: Bytes) -> ApiResult<Response> {
    let b = body_valid(&body, "StoreListNamespacesRequest")?;
    let mut max_depth = field(&b, "max_depth").and_then(Value::as_u64).map(|d| d as usize);
    let (mut prefix, mut suffix) = (str_list(field(&b, "prefix")), str_list(field(&b, "suffix")));
    let (mut limit, mut offset) = (field_i64(&b, "limit", 100), field_i64(&b, "offset", 0));
    if app.auth.is_some() {
        let v = json!({"namespace": prefix, "suffix": suffix, "max_depth": max_depth, "limit": limit, "offset": offset});
        let (_, v) = app.authorize(&who, "store", "list_namespaces", v).await?;
        prefix = if v.get("namespace").is_some_and(|n| !n.is_null()) { Some(handler_namespace(&v, "namespace")?) } else { None };
        suffix = if v.get("suffix").is_some_and(|n| !n.is_null()) { Some(handler_namespace(&v, "suffix")?) } else { None };
        max_depth = v.get("max_depth").and_then(Value::as_u64).map(|d| d as usize);
        limit = v.get("limit").and_then(Value::as_i64).unwrap_or(limit);
        offset = v.get("offset").and_then(Value::as_i64).unwrap_or(offset);
    }
    let ns = app.store.list_namespaces(prefix, suffix, max_depth, limit, offset).await.map_err(store_error)?;
    Ok(ok(json!({ "namespaces": ns })))
}
