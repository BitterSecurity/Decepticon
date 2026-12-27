//! The connection to the Workers runtime.

use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::prelude::{JsCast, JsValue, wasm_bindgen};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Headers, Request, Response, ResponseInit, Url};

use crate::gateway::{Body, Reply, body_limit, examine, route, unreadable};
use crate::json::number_text;
use crate::posthog;
use crate::schema::Batch;

type Result<T> = std::result::Result<T, JsValue>;

/// A property that is neither `undefined` nor `null`.
fn property(object: &JsValue, name: &str) -> Result<Option<JsValue>> {
    let value = Reflect::get(object, &name.into())?;
    Ok(Some(value).filter(|value| !value.is_undefined() && !value.is_null()))
}

fn call(object: &JsValue, method: &str, arguments: &Array) -> Result<JsValue> {
    let function: Function = Reflect::get(object, &method.into())?.dyn_into()?;
    function.apply(object, arguments)
}

/// Waits for `value` when it is a promise.
async fn settled(value: JsValue) -> Result<JsValue> {
    JsFuture::from(Promise::resolve(&value)).await
}

fn object(entries: &[(&str, &JsValue)]) -> Result<Object> {
    let object = Object::new();
    for (name, value) in entries {
        Reflect::set(&object, &(*name).into(), value)?;
    }
    Ok(object)
}

fn json_headers() -> Result<Object> {
    object(&[("content-type", &"application/json".into())])
}

fn respond(reply: &Reply) -> Result<Response> {
    let init = ResponseInit::new();
    init.set_status(reply.status);
    init.set_headers(&json_headers()?.into());
    Response::new_with_opt_str_and_init(Some(&reply.body), &init)
}

/// Gives up the rest of a body without waiting for it. The answer is already
/// decided, so a failure here changes nothing.
fn cancel(stream: &JsValue) {
    if let Ok(cancelled) = call(stream, "cancel", &Array::new()) {
        spawn_local(async move {
            drop(settled(cancelled).await);
        });
    }
}

async fn read_all(reader: &JsValue, limit: f64) -> std::result::Result<String, Reply> {
    let mut body = Body::default();
    loop {
        let read = call(reader, "read", &Array::new()).map_err(|_| unreadable())?;
        let read = settled(read).await.map_err(|_| unreadable())?;
        let done = Reflect::get(&read, &"done".into()).map_err(|_| unreadable())?;
        if done.is_truthy() {
            return body.finish();
        }
        let chunk = Reflect::get(&read, &"value".into()).map_err(|_| unreadable())?;
        let chunk: Uint8Array = chunk.dyn_into().map_err(|_| unreadable())?;
        if !body.has_room(chunk.length(), limit) {
            return Err(Reply::error(413, "payload_too_large"));
        }
        body.push(&chunk.to_vec())?;
    }
}

async fn read_body(request: &Request, limit: f64) -> std::result::Result<String, Reply> {
    let Some(stream) = request.body() else {
        return Ok(String::new());
    };
    let reader = call(&stream, "getReader", &Array::new()).map_err(|_| unreadable())?;
    let result = read_all(&reader, limit).await;
    if result.is_err() {
        cancel(&reader);
    }
    call(&reader, "releaseLock", &Array::new()).map_err(|_| unreadable())?;
    result
}

/// Whether the optional rate limiter lets the install send now. The client
/// address is part of the key only, and is never stored or forwarded.
async fn within_rate(env: &JsValue, headers: &Headers, batch: &Batch) -> Result<bool> {
    let limiter = property(env, "RATE_LIMITER")?;
    let Some(limiter) = limiter.filter(JsValue::is_truthy) else {
        return Ok(true);
    };
    let address = headers.get("cf-connecting-ip")?;
    let address = address.as_deref().unwrap_or("noip");
    let key = format!("{}:{address}", batch.install_id());
    let options = object(&[("key", &key.into())])?;
    let outcome = settled(call(&limiter, "limit", &Array::of1(&options))?).await?;
    Ok(Reflect::get(&outcome, &"success".into())?.is_truthy())
}

/// Sends the batch and gives PostHog's status when it is not a success.
async fn forward(env: &JsValue, batch: &Batch) -> Result<Option<u16>> {
    let text = |value: Option<JsValue>| value.and_then(|value| value.as_string());
    let host = text(property(env, "POSTHOG_HOST")?);
    let key = text(property(env, "POSTHOG_KEY")?);
    let body = posthog::body(batch, key.as_deref()).map_err(|_| "invalid event time")?;
    let init = object(&[
        ("method", &"POST".into()),
        ("headers", &json_headers()?.into()),
        ("body", &body.into()),
    ])?;
    let url = posthog::endpoint(host.as_deref());
    let arguments = Array::of2(&url.into(), &init);
    let response = settled(call(&js_sys::global(), "fetch", &arguments)?).await?;
    let response: Response = response.unchecked_into();
    Ok((!response.ok()).then(|| response.status()))
}

/// A setting as text. It may also be a number in the configuration file.
fn setting_text(value: &JsValue) -> String {
    let number = value.as_f64().filter(|number| number.is_finite());
    let text = value.as_string().or_else(|| number.map(number_text));
    text.unwrap_or_default()
}

async fn answer(request: &Request, env: &JsValue) -> Result<Reply> {
    let headers = request.headers();
    let url = Url::new(&request.url())?;
    let path = property(env, "TELEMETRY_PATH")?.and_then(|path| path.as_string());
    let kind = headers.get("content-type")?;
    let routed = route(
        &request.method(),
        &url.pathname(),
        path.as_deref(),
        kind.as_deref(),
    );
    if let Some(reply) = routed {
        return Ok(reply);
    }
    let configured = Reflect::get(env, &"MAX_BODY_BYTES".into())?;
    let configured = (!configured.is_undefined()).then(|| setting_text(&configured));
    let declared = headers.get("content-length")?;
    let limit = match body_limit(configured.as_deref(), declared.as_deref()) {
        Ok(limit) => limit,
        Err(reply) => {
            if let Some(body) = request.body() {
                cancel(&body);
            }
            return Ok(reply);
        }
    };
    let body = match read_body(request, limit).await {
        Ok(body) => body,
        Err(reply) => return Ok(reply),
    };
    let batch = match examine(&body) {
        Ok(batch) => batch,
        Err(reply) => return Ok(reply),
    };
    if !within_rate(env, &headers, &batch).await? {
        return Ok(Reply::error(429, "rate_limited"));
    }
    Ok(match forward(env, &batch).await {
        Ok(None) => Reply::accepted(&batch),
        Ok(Some(status)) => Reply::upstream_error(status),
        Err(_) => Reply::error(502, "upstream_unavailable"),
    })
}

/// Answers one request.
#[wasm_bindgen]
pub async fn fetch(request: Request, env: JsValue) -> Result<Response> {
    respond(&answer(&request, &env).await?)
}
