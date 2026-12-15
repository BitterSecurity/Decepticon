use std::sync::Arc;

use axum::{Json, Router, extract::Query, http::StatusCode, routing::get};
use chrono::DateTime;
use data_encoding::HEXLOWER;
use hmac::{Hmac, Mac};
use quantum_agent_api::{Auth, AuthError, AuthUser, MetaStore, meta::ThreadQuery};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct OwnedScope {
    pub engagement: String,
    pub workspace_path: String,
}

impl OwnedScope {
    pub fn new(engagement: String, workspace_path: String) -> Result<Self, String> {
        let valid = !engagement.is_empty()
            && engagement.len() <= 64
            && engagement.as_bytes()[0].is_ascii_alphanumeric()
            && engagement
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        if !valid
            || (workspace_path != "/workspace"
                && workspace_path != format!("/workspace/{engagement}"))
        {
            return Err("Invalid owned desktop engagement or workspace.".into());
        }
        Ok(Self {
            engagement,
            workspace_path,
        })
    }
}

#[derive(Clone)]
pub struct OwnedKeys {
    auth_token: String,
    page_key: [u8; 32],
    generation: String,
}

fn derive(master: &[u8; 32], label: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(master).expect("HMAC key length");
    mac.update(label);
    mac.finalize().into_bytes().into()
}

impl OwnedKeys {
    pub fn new(master: [u8; 32]) -> Self {
        Self {
            auth_token: HEXLOWER.encode(&derive(&master, b"decepticon-desktop-api-v1")),
            page_key: derive(&master, b"decepticon-desktop-page-v1"),
            generation: Uuid::new_v4().to_string(),
        }
    }

    pub fn auth(&self) -> Auth {
        let expected = self.auth_token.clone();
        Auth::new().authenticate(move |request| {
            let allowed = request
                .header("x-decepticon-desktop-auth")
                .is_some_and(|given| given.as_bytes().ct_eq(expected.as_bytes()).into());
            async move {
                if allowed {
                    Ok(AuthUser::new("decepticon-desktop"))
                } else {
                    Err(AuthError::unauthorized())
                }
            }
        })
    }
}

#[derive(Deserialize)]
struct PageQuery {
    nonce: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    20
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedSessionRow {
    thread_id: String,
    assistant_id: String,
    updated_at: String,
    status: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedSessionPage {
    schema_version: u32,
    nonce: String,
    generation: String,
    engagement: String,
    workspace_path: String,
    offset: usize,
    rows: Vec<OwnedSessionRow>,
    next_offset: Option<usize>,
}

#[derive(Serialize)]
pub struct SignedSessionPage {
    page: OwnedSessionPage,
    mac: String,
}

fn mac_page(page: &OwnedSessionPage, key: &[u8; 32]) -> Result<String, String> {
    let bytes = serde_json::to_vec(page).map_err(|_| "Could not serialize owned session page.")?;
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC key length");
    mac.update(&bytes);
    Ok(HEXLOWER.encode(&mac.finalize().into_bytes()))
}

async fn session_page(
    meta: &dyn MetaStore,
    scope: &OwnedScope,
    keys: &OwnedKeys,
    query: PageQuery,
) -> Result<SignedSessionPage, String> {
    if Uuid::parse_str(&query.nonce).is_err()
        || query.limit == 0
        || query.limit > 20
        || query.offset > 10_000
    {
        return Err("Invalid owned session request.".into());
    }
    let (threads, more) = meta.thread_search(&ThreadQuery {
        metadata: Some(json!({ "engagement_name": scope.engagement, "workspace_path": scope.workspace_path })),
        sort_by: "updated_at".into(), desc: true, limit: query.limit, offset: query.offset,
        ..Default::default()
    }).await.map_err(|_| "Could not read owned sessions.")?;
    let mut rows = Vec::with_capacity(threads.len());
    for thread in threads {
        if Uuid::parse_str(&thread.thread_id).is_err()
            || DateTime::parse_from_rfc3339(&thread.updated_at).is_err()
        {
            return Err("The session store returned an invalid identity or time.".into());
        }
        if thread
            .metadata
            .get("engagement_name")
            .and_then(serde_json::Value::as_str)
            != Some(&scope.engagement)
            || thread
                .metadata
                .get("workspace_path")
                .and_then(serde_json::Value::as_str)
                != Some(&scope.workspace_path)
        {
            return Err("The session store returned another scope.".into());
        }
        let assistant = thread
            .metadata
            .get("assistantId")
            .or_else(|| thread.metadata.get("decepticon_assistant"))
            .and_then(serde_json::Value::as_str)
            .ok_or("A session has no supported assistant.")?;
        if !matches!(
            assistant,
            "decepticon" | "soundwave" | "autohunt" | "autobot"
        ) {
            return Err("A session has no supported assistant.".into());
        }
        rows.push(OwnedSessionRow {
            thread_id: thread.thread_id,
            assistant_id: assistant.into(),
            updated_at: thread.updated_at,
            status: thread.status.as_str().into(),
        });
    }
    let page = OwnedSessionPage {
        schema_version: 1,
        nonce: query.nonce,
        generation: keys.generation.clone(),
        engagement: scope.engagement.clone(),
        workspace_path: scope.workspace_path.clone(),
        offset: query.offset,
        next_offset: more.then_some(query.offset + rows.len()),
        rows,
    };
    let mac = mac_page(&page, &keys.page_key)?;
    Ok(SignedSessionPage { page, mac })
}

pub fn routes(meta: Arc<dyn MetaStore>, scope: OwnedScope, keys: OwnedKeys) -> Router {
    Router::new().route(
        "/_decepticon/owned/sessions",
        get(move |Query(query): Query<PageQuery>| {
            let meta = Arc::clone(&meta);
            let scope = scope.clone();
            let keys = keys.clone();
            async move {
                match session_page(meta.as_ref(), &scope, &keys, query).await {
                    Ok(page) => Ok(Json(page)),
                    Err(message) => Err((
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({ "detail": message })),
                    )),
                }
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantum_agent_api::{InMemoryMeta, model::Thread};

    #[tokio::test]
    async fn signed_page_uses_only_the_selected_scope() {
        let meta = InMemoryMeta::default();
        let inside = "c7d9c82f-8e31-447f-834e-f014bb13f0c0";
        let outside = "7f838f4d-65c7-4ee8-ae1f-c5ff928ef7e7";
        for (name, id) in [("review", inside), ("other", outside)] {
            let mut thread = Thread::new(id.into(), serde_json::from_value(json!({"engagement_name":name,"workspace_path":"/workspace","assistantId":"decepticon"})).unwrap());
            thread.updated_at = "2026-12-15T00:00:00Z".into();
            meta.thread_put(thread).await.unwrap();
        }
        let scope = OwnedScope::new("review".into(), "/workspace".into()).unwrap();
        let keys = OwnedKeys::new([7; 32]);
        let page = session_page(
            &meta,
            &scope,
            &keys,
            PageQuery {
                nonce: Uuid::new_v4().to_string(),
                offset: 0,
                limit: 20,
            },
        )
        .await
        .unwrap();
        assert_eq!(page.page.rows.len(), 1);
        assert_eq!(page.page.rows[0].thread_id, inside);
        assert_eq!(page.mac, mac_page(&page.page, &keys.page_key).unwrap());
    }

    #[tokio::test]
    async fn owned_and_core_routes_require_the_derived_token() {
        let keys = OwnedKeys::new([9; 32]);
        let mut config =
            quantum_agent_api::ServerConfig::in_memory(quantum_agent_api::GraphRegistry::new());
        config.http.app = Some(routes(
            config.meta.clone(),
            OwnedScope::new("review".into(), "/workspace".into()).unwrap(),
            keys.clone(),
        ));
        config.http.options.enable_custom_route_auth = true;
        config.auth = Some(keys.auth());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, quantum_agent_api::app(config).await)
                .await
                .unwrap()
        });
        let client = reqwest::Client::new();
        let owned = format!(
            "http://{address}/_decepticon/owned/sessions?nonce={}",
            Uuid::new_v4()
        );
        let core = format!("http://{address}/threads/search");
        assert_eq!(
            client.get(&owned).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(&core)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .get(&owned)
                .header("x-decepticon-desktop-auth", &keys.auth_token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        server.abort();
    }

    #[test]
    fn owned_scope_rejects_wrong_workspace() {
        assert!(OwnedScope::new("review".into(), "/workspace/other".into()).is_err());
    }
}
