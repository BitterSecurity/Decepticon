//! Versioned rules of engagement (RoE) for `/dc/v1` engagements.
//!
//! Any API client may propose a version. Approval also needs a separate
//! credential that MCP and agent processes do not receive; the server holds
//! only its SHA-256. Versions and approvals are append-only.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use quantum_agent_api::pg::PgMeta;
use quantum_agent_checkpoint_postgres::saver::{PooledConn, SharedPool};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::OnceCell;

use super::{DcError, DcState, ScopeQuery, error, not_found, query_workspace, search_threads};
use crate::{
    operator_api::{is_execution_role, preflight_reviewed},
    sandbox::roe::{PolicyOptions, compile_openshell_policy, read_workspace_policy},
};

pub const APPROVAL_TOKEN_SHA256_ENV: &str = "DECEPTICON_ROE_APPROVAL_TOKEN_SHA256";
pub const APPROVAL_TOKEN_HEADER: &str = "x-decepticon-approval-token";

// These stay in the server's schema so the Quantum database backup covers them.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS decepticon_roe_versions (
    engagement text NOT NULL,
    workspace text NOT NULL,
    version int4 NOT NULL CHECK (version > 0),
    document bytea NOT NULL,
    document_sha256 text NOT NULL,
    policy_sha256 text NOT NULL,
    proposed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (engagement, workspace, version)
);
CREATE TABLE IF NOT EXISTS decepticon_roe_approvals (
    engagement text NOT NULL,
    workspace text NOT NULL,
    version int4 NOT NULL,
    action_id text NOT NULL UNIQUE,
    approved_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (engagement, workspace, version),
    FOREIGN KEY (engagement, workspace, version) REFERENCES decepticon_roe_versions
);";

const SELECT: &str = "
SELECT v.version, v.document, v.document_sha256, v.policy_sha256, v.proposed_at::text,
       a.action_id, a.approved_at::text
FROM decepticon_roe_versions v
LEFT JOIN decepticon_roe_approvals a USING (engagement, workspace, version)
WHERE engagement = $1 AND workspace = $2";

/// RoE storage and the approval credential. The default has neither, so
/// proposals and approvals are refused and other operations are unchanged.
#[derive(Default)]
pub struct RoeApprovals {
    database: Option<String>,
    token_sha256: Option<[u8; 32]>,
    pool: OnceCell<Arc<dyn SharedPool>>,
}

impl RoeApprovals {
    pub fn from_env() -> Result<Self, String> {
        let env = |key: &str| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
        };
        Self::new(
            env("DATABASE_URI").or_else(|| env("POSTGRES_URI")),
            env(APPROVAL_TOKEN_SHA256_ENV),
            crate::api_auth::server_token()?.as_deref(),
        )
    }

    pub fn new(
        database: Option<String>,
        token_sha256: Option<String>,
        api_token: Option<&str>,
    ) -> Result<Self, String> {
        let token_sha256 = token_sha256
            .map(|value| {
                data_encoding::HEXLOWER_PERMISSIVE
                    .decode(value.trim().as_bytes())
                    .ok()
                    .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
                    .ok_or_else(|| {
                        format!("{APPROVAL_TOKEN_SHA256_ENV} must be a SHA-256 in hexadecimal")
                    })
            })
            .transpose()?;
        if let (Some(approval), Some(api)) = (token_sha256, api_token)
            && approval == sha256(api.as_bytes())
        {
            return Err(
                "The RoE approval token must differ from the API token, which agents can use"
                    .into(),
            );
        }
        Ok(Self {
            database: database.filter(|uri| uri.starts_with("postgres")),
            token_sha256,
            pool: OnceCell::new(),
        })
    }

    async fn connection(&self) -> Result<Box<dyn PooledConn>, DcError> {
        let uri = self.database.as_deref().ok_or_else(|| {
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "RoE versions require the PostgreSQL runtime database",
            )
        })?;
        let pool = self
            .pool
            .get_or_try_init(|| async {
                let pool = PgMeta::connect(uri, 2)
                    .await
                    .map_err(database_error)?
                    .saver_pool();
                let connection = pool.get().await.map_err(database_error)?;
                connection
                    .client()
                    .batch_execute(SCHEMA)
                    .await
                    .map_err(database_error)?;
                drop(connection);
                Ok::<_, DcError>(pool)
            })
            .await?;
        pool.get().await.map_err(database_error)
    }

    async fn find(
        &self,
        engagement: &str,
        workspace: &str,
        which: Which,
    ) -> Result<Option<RoeVersion>, DcError> {
        let connection = self.connection().await?;
        let client = connection.client();
        let row = match which {
            Which::Latest => {
                let sql = format!("{SELECT} ORDER BY v.version DESC LIMIT 1");
                client.query_opt(&sql, &[&engagement, &workspace]).await
            }
            Which::Approved => {
                let sql =
                    format!("{SELECT} AND a.action_id IS NOT NULL ORDER BY v.version DESC LIMIT 1");
                client.query_opt(&sql, &[&engagement, &workspace]).await
            }
            Which::Exact(version) => {
                let sql = format!("{SELECT} AND v.version = $3");
                client
                    .query_opt(&sql, &[&engagement, &workspace, &version])
                    .await
            }
        }
        .map_err(database_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let found = RoeVersion {
            version: row.get(0),
            document: row.get(1),
            document_sha256: row.get(2),
            policy_sha256: row.get(3),
            proposed_at: row.get(4),
            approval: row
                .get::<_, Option<String>>(5)
                .zip(row.get::<_, Option<String>>(6)),
        };
        if hex(&sha256(&found.document)) != found.document_sha256 {
            return Err(database_error("stored RoE does not match its digest"));
        }
        Ok(Some(found))
    }

    fn check_token(&self, headers: &HeaderMap) -> Result<(), DcError> {
        let expected = self.token_sha256.ok_or_else(|| {
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "RoE approval is not configured on this server",
            )
        })?;
        let presented = headers
            .get(APPROVAL_TOKEN_HEADER)
            .map(|value| sha256(value.as_bytes().trim_ascii()));
        if presented.is_some_and(|value| bool::from(value.ct_eq(&expected))) {
            Ok(())
        } else {
            Err(error(
                StatusCode::FORBIDDEN,
                "RoE approval requires the operator approval token",
            ))
        }
    }

    /// Refuse execution for an engagement that has proposed an RoE until a
    /// version is approved and the workspace holds exactly that document.
    /// Engagements without a proposed version keep their existing behavior.
    pub(super) async fn require_approved(
        &self,
        engagement: &str,
        workspace: &str,
        role: &str,
    ) -> Result<(), DcError> {
        if self.database.is_none() || !is_execution_role(role) {
            return Ok(());
        }
        let Some(approved) = self.find(engagement, workspace, Which::Approved).await? else {
            return match self.find(engagement, workspace, Which::Latest).await? {
                Some(latest) => Err(conflict(&format!(
                    "RoE version {} is waiting for approval",
                    latest.version
                ))),
                None => Ok(()),
            };
        };
        let published = read_workspace_policy(workspace, &policy_options()?)
            .map_err(|_| conflict("the approved RoE is not published to this workspace"))?;
        if published.approval_hash != approved.document_sha256 {
            return Err(conflict(
                "the workspace RoE differs from the approved version",
            ));
        }
        if published.compiled.canonical_hash != approved.policy_sha256 {
            return Err(policy_changed());
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Which {
    Latest,
    Approved,
    Exact(i32),
}

struct RoeVersion {
    version: i32,
    document: Vec<u8>,
    document_sha256: String,
    policy_sha256: String,
    proposed_at: String,
    /// Operator action ID and time.
    approval: Option<(String, String)>,
}

impl RoeVersion {
    fn summary(&self) -> Value {
        json!({
            "version": self.version,
            "document_sha256": self.document_sha256,
            "policy_sha256": self.policy_sha256,
            "proposed_at": self.proposed_at,
            "approval": self.approval.as_ref().map(|(action_id, approved_at)| {
                json!({"action_id": action_id, "approved_at": approved_at})
            }),
        })
    }

    /// Everything an operator reviews. `document` is the exact approved text,
    /// so its bytes match `document_sha256`.
    fn review(&self) -> Result<Value, DcError> {
        let document: Value = serde_json::from_slice(&self.document).map_err(database_error)?;
        let machine = &document["machine_enforcement"];
        let compiled = compile_openshell_policy(machine, &policy_options()?);
        let list = |value: &Value| {
            if value.is_array() {
                value.clone()
            } else {
                json!([])
            }
        };
        let mut view = self.summary();
        view["document"] = json!(String::from_utf8_lossy(&self.document));
        view["network_policy"] =
            list(&compiled.policy["network_policies"]["roe_in_scope"]["endpoints"]);
        view["authorized_windows"] = list(&machine["authorized_windows"]);
        view["blackout_windows"] = list(&machine["blackout_windows"]);
        view["guidance"] = json!({
            "prohibited_actions": list(&document["prohibited_actions"]),
            "permitted_actions": list(&document["permitted_actions"]),
        });
        Ok(view)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProposeBody {
    document: Value,
    /// The latest version the client has seen; 0 when there is none.
    replaces: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApproveBody {
    document_sha256: String,
    policy_sha256: String,
    action_id: uuid::Uuid,
}

pub(super) async fn status(
    State(state): State<Arc<DcState>>,
    Path(engagement): Path<String>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Value>, DcError> {
    let workspace = query_workspace(&query)?;
    let latest = state
        .roe
        .find(&engagement, workspace, Which::Latest)
        .await?;
    let approved = state
        .roe
        .find(&engagement, workspace, Which::Approved)
        .await?;
    let phase = match (&latest, &approved) {
        (None, _) => "draft",
        (Some(_), Some(_)) if running(&state, &engagement, workspace).await? => "running",
        (Some(latest), _) if latest.approval.is_none() => "review",
        _ => "approved",
    };
    Ok(Json(json!({
        "engagement": engagement,
        "workspace": workspace,
        "state": phase,
        "latest": latest.as_ref().map(RoeVersion::summary),
        "approved": approved.as_ref().map(RoeVersion::summary),
    })))
}

pub(super) async fn read(
    State(state): State<Arc<DcState>>,
    Path((engagement, version)): Path<(String, i32)>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Value>, DcError> {
    let workspace = query_workspace(&query)?;
    state
        .roe
        .find(&engagement, workspace, Which::Exact(version))
        .await?
        .ok_or_else(|| not_found("RoE version"))?
        .review()
        .map(Json)
}

pub(super) async fn propose(
    State(state): State<Arc<DcState>>,
    Path(engagement): Path<String>,
    Query(query): Query<ScopeQuery>,
    Json(body): Json<ProposeBody>,
) -> Result<(StatusCode, Json<Value>), DcError> {
    let workspace = query_workspace(&query)?;
    let version = body
        .replaces
        .checked_add(1)
        .filter(|version| *version > 0)
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid replaced RoE version"))?;
    let document = serde_json::to_vec(&body.document)
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid RoE document"))?;
    let checked = preflight_reviewed(&document, &engagement)
        .await
        .map_err(|detail| error(StatusCode::UNPROCESSABLE_ENTITY, &detail))?;
    let inserted = state
        .roe
        .connection()
        .await?
        .client()
        .execute(
            "INSERT INTO decepticon_roe_versions \
             (engagement, workspace, version, document, document_sha256, policy_sha256) \
             SELECT $1, $2, $3, $4, $5, $6 WHERE $3 = 1 + COALESCE((SELECT max(version) \
             FROM decepticon_roe_versions WHERE engagement = $1 AND workspace = $2), 0) \
             ON CONFLICT DO NOTHING",
            &[
                &engagement,
                &workspace,
                &version,
                &document,
                &checked.sha256,
                &checked.policy_sha256,
            ],
        )
        .await
        .map_err(database_error)?;
    if inserted != 1 {
        return Err(conflict("a different RoE version is already the latest"));
    }
    let saved = state
        .roe
        .find(&engagement, workspace, Which::Exact(version))
        .await?
        .ok_or_else(|| database_error("proposed RoE version is missing"))?;
    Ok((StatusCode::CREATED, Json(saved.review()?)))
}

pub(super) async fn approve(
    State(state): State<Arc<DcState>>,
    Path((engagement, version)): Path<(String, i32)>,
    Query(query): Query<ScopeQuery>,
    headers: HeaderMap,
    Json(body): Json<ApproveBody>,
) -> Result<Json<Value>, DcError> {
    state.roe.check_token(&headers)?;
    let workspace = query_workspace(&query)?;
    let find = || {
        state
            .roe
            .find(&engagement, workspace, Which::Exact(version))
    };
    let action_id = body.action_id.to_string();
    let proposed = find().await?.ok_or_else(|| not_found("RoE version"))?;
    if proposed.document_sha256 != body.document_sha256
        || proposed.policy_sha256 != body.policy_sha256
    {
        return Err(conflict("the approval does not match this RoE version"));
    }
    if proposed.approval.is_none() {
        // The compiled policy also depends on server settings, so check that
        // the operator is approving what would be enforced now.
        let checked = preflight_reviewed(&proposed.document, &engagement)
            .await
            .map_err(|_| policy_changed())?;
        if checked.policy_sha256 != proposed.policy_sha256 {
            return Err(policy_changed());
        }
        if running(&state, &engagement, workspace).await? {
            return Err(conflict(
                "the engagement is running; cancel it before approving a new RoE",
            ));
        }
        state
            .roe
            .connection()
            .await?
            .client()
            .execute(
                "INSERT INTO decepticon_roe_approvals (engagement, workspace, version, action_id) \
                 SELECT $1, $2, $3, $4 WHERE $3 = (SELECT max(version) \
                 FROM decepticon_roe_versions WHERE engagement = $1 AND workspace = $2) \
                 ON CONFLICT DO NOTHING",
                &[&engagement, &workspace, &version, &action_id],
            )
            .await
            .map_err(database_error)?;
    }
    // Repeating the same action returns the recorded approval.
    let saved = find().await?.ok_or_else(|| not_found("RoE version"))?;
    match &saved.approval {
        Some((recorded, _)) if *recorded == action_id => saved.review().map(Json),
        Some(_) => Err(conflict("this RoE version is already approved")),
        None => Err(conflict(
            "a newer RoE version exists or this approval action was already used",
        )),
    }
}

async fn running(state: &DcState, engagement: &str, workspace: &str) -> Result<bool, DcError> {
    let busy = search_threads(
        state,
        json!({
            "metadata": {"engagement_name": engagement, "workspace_path": workspace},
            "status": "busy",
            "limit": 1,
        }),
    )
    .await?;
    Ok(!busy.is_empty())
}

fn policy_options() -> Result<PolicyOptions, DcError> {
    PolicyOptions::from_environment().map_err(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Local OpenShell policy configuration is invalid.",
        )
    })
}

fn policy_changed() -> DcError {
    conflict("the sandbox policy settings changed since this RoE was proposed; propose it again")
}

fn conflict(detail: &str) -> DcError {
    error(StatusCode::CONFLICT, detail)
}

fn database_error(cause: impl std::fmt::Display) -> DcError {
    eprintln!("RoE database operation failed: {cause}");
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "RoE storage is unavailable",
    )
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(bytes)
}
