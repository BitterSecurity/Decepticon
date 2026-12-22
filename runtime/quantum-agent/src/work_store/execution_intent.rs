use chrono::{DateTime, Utc};
use data_encoding::BASE32_NOPAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{Connection, Row};
use uuid::Uuid;

use super::provisioning::{PreparedWorkPaths, prepare_work_paths};
use super::{Result, WorkId, WorkPaths, WorkStore, WorkStoreError, validate_request_id};
use crate::operator_api::preflight_reviewed;
use crate::sandbox::roe::sandbox_binding_digest;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StartExecution {
    pub client_request_id: String,
    pub expected_candidate_id: String,
    pub expected_candidate_version: i64,
    pub expected_turn_id: String,
    pub expected_turn_sequence: i64,
    pub expected_operator_action_id: String,
    pub expected_roe_sha256: String,
    pub expected_policy_sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedSandboxImage(String);

impl PinnedSandboxImage {
    pub fn parse(value: &str) -> Result<Self> {
        let Some((repository, digest)) = value.split_once("@sha256:") else {
            return Err(WorkStoreError::InvalidInput("invalid pinned sandbox image"));
        };
        if !valid_repository(repository)
            || digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(WorkStoreError::InvalidInput("invalid pinned sandbox image"));
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn valid_repository(repository: &str) -> bool {
    let remote = match repository.split_once('/') {
        Some((registry, remote)) if registry_candidate(registry) => {
            if !valid_registry(registry) {
                return false;
            }
            remote
        }
        _ => repository,
    };
    !remote.is_empty() && remote.len() <= 255 && remote.split('/').all(valid_path_component)
}

fn registry_candidate(value: &str) -> bool {
    value == "localhost" || value.starts_with('[') || value.contains(['.', ':'])
}

fn valid_registry(registry: &str) -> bool {
    if let Some(address) = registry.strip_prefix('[') {
        let Some((address, suffix)) = address.split_once(']') else {
            return false;
        };
        if !suffix.is_empty()
            && !suffix.strip_prefix(':').is_some_and(|port| {
                !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
            })
        {
            return false;
        }
        return !address.contains('.')
            && address
                .parse::<std::net::Ipv6Addr>()
                .ok()
                .is_some_and(|address| address.to_ipv4_mapped().is_none());
    }

    let (domain, port) = match registry.rsplit_once(':') {
        Some((domain, port)) => (domain, Some(port)),
        None => (registry, None),
    };
    if domain.contains(':')
        || port
            .is_some_and(|port| port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    !domain.is_empty() && domain.split('.').all(valid_domain_component)
}

fn valid_domain_component(component: &str) -> bool {
    !component.is_empty()
        && component
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && component
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && component
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn valid_path_component(component: &str) -> bool {
    let bytes = component.as_bytes();
    let mut cursor = consume_lower_alphanumeric(bytes, 0);
    if cursor == 0 {
        return false;
    }
    while cursor < bytes.len() {
        cursor = match bytes[cursor] {
            b'.' => cursor + 1,
            b'_' if bytes.get(cursor + 1) == Some(&b'_') => cursor + 2,
            b'_' => cursor + 1,
            b'-' => {
                let mut end = cursor + 1;
                while bytes.get(end) == Some(&b'-') {
                    end += 1;
                }
                end
            }
            _ => return false,
        };
        let end = consume_lower_alphanumeric(bytes, cursor);
        if end == cursor {
            return false;
        }
        cursor = end;
    }
    true
}

fn consume_lower_alphanumeric(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while bytes
        .get(end)
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    {
        end += 1;
    }
    end
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionIntent {
    pub id: String,
    pub work_id: WorkId,
    pub client_request_id: String,
    pub owner_nonce: String,
    pub candidate_id: String,
    pub candidate_version: i64,
    pub turn_id: String,
    pub turn_sequence: i64,
    pub operator_action_id: String,
    pub roe_sha256: String,
    pub policy_sha256: String,
    pub sandbox_image: PinnedSandboxImage,
    pub created_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SandboxReconciliationState {
    Pending,
    Reconciling,
    Admitted,
    NeedsAttention,
}

impl SandboxReconciliationState {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "reconciling" => Ok(Self::Reconciling),
            "admitted" => Ok(Self::Admitted),
            "needs_attention" => Ok(Self::NeedsAttention),
            _ => Err(WorkStoreError::InvalidStoredState(value.into())),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxReconciliation {
    pub work_id: WorkId,
    pub intent_id: String,
    pub state: SandboxReconciliationState,
    pub attempt_token: String,
    pub reason_code: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxReconciliationClaim {
    pub intent: ExecutionIntent,
    pub attempt_id: String,
    pub canonical_workspace: std::path::PathBuf,
    pub roe_document: Vec<u8>,
}

impl SandboxReconciliationClaim {
    pub fn resource_names(&self) -> (String, String) {
        let mut hasher = Sha256::new();
        hasher.update(self.intent.work_id.as_str().as_bytes());
        hasher.update([0]);
        hasher.update(self.intent.owner_nonce.as_bytes());
        let suffix = BASE32_NOPAD.encode(&hasher.finalize()[..10]).to_lowercase();
        (format!("dw-{suffix}"), format!("ds-{suffix}"))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SandboxReconciliationClaimOutcome {
    Claimed(SandboxReconciliationClaim),
    Admitted(SandboxBinding),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SandboxAttentionReason {
    AuthorizationChanged,
    AuthorizationNotLive,
    DuplicateSandbox,
    DuplicateWorkspace,
    EffectivePolicyMismatch,
    ForeignResource,
    ImageMismatch,
    InvalidGatewayResponse,
    ReplayConflict,
    RuntimeChanged,
    SandboxTerminal,
}

impl SandboxAttentionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AuthorizationChanged => "authorization_changed",
            Self::AuthorizationNotLive => "authorization_not_live",
            Self::DuplicateSandbox => "duplicate_sandbox",
            Self::DuplicateWorkspace => "duplicate_workspace",
            Self::EffectivePolicyMismatch => "effective_policy_mismatch",
            Self::ForeignResource => "foreign_resource",
            Self::ImageMismatch => "image_mismatch",
            Self::InvalidGatewayResponse => "invalid_gateway_response",
            Self::ReplayConflict => "replay_conflict",
            Self::RuntimeChanged => "runtime_changed",
            Self::SandboxTerminal => "sandbox_terminal",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxBindingInput {
    pub workspace_id: String,
    pub workspace_name: String,
    pub sandbox_id: String,
    pub sandbox_name: String,
    pub runtime_generation: String,
    pub effective_policy_version: i64,
    pub effective_policy_sha256: String,
    pub image_evidence: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxBinding {
    pub work_id: WorkId,
    pub intent_id: String,
    pub workspace_id: String,
    pub workspace_name: String,
    pub sandbox_id: String,
    pub sandbox_name: String,
    pub runtime_generation: String,
    pub effective_policy_version: i64,
    pub effective_policy_sha256: String,
    pub image_evidence: Option<String>,
    pub binding_digest: String,
    pub admitted_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeMissing {
    Work,
    Intent,
    Binding,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeConflict {
    PathIntent,
    BindingIdentity,
    GatewayIdentity,
    Image,
    Policy,
    RuntimePhase,
    DaemonProtocol,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeAttachError {
    Missing(RuntimeMissing),
    Conflict(RuntimeConflict),
    AuthorizationNotLive,
    GatewayUnavailable,
    AmbiguousExecOutcome,
    StorageUnavailable,
    NotConfigured,
    NotAttached,
}

impl std::fmt::Display for RuntimeAttachError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let code = match self {
            Self::Missing(RuntimeMissing::Work) => "work missing",
            Self::Missing(RuntimeMissing::Intent) => "execution intent missing",
            Self::Missing(RuntimeMissing::Binding) => "sandbox binding missing",
            Self::Conflict(RuntimeConflict::PathIntent) => "work path or intent changed",
            Self::Conflict(RuntimeConflict::BindingIdentity) => "sandbox binding changed",
            Self::Conflict(RuntimeConflict::GatewayIdentity) => "gateway identity changed",
            Self::Conflict(RuntimeConflict::Image) => "sandbox image changed",
            Self::Conflict(RuntimeConflict::Policy) => "sandbox policy changed",
            Self::Conflict(RuntimeConflict::RuntimePhase) => "sandbox runtime is not ready",
            Self::Conflict(RuntimeConflict::DaemonProtocol) => "sandbox daemon protocol conflict",
            Self::AuthorizationNotLive => "execution authorization is not live",
            Self::GatewayUnavailable => "OpenShell gateway unavailable",
            Self::AmbiguousExecOutcome => "sandbox execution outcome is unknown",
            Self::StorageUnavailable => "work state unavailable",
            Self::NotConfigured => "execution runtime not configured",
            Self::NotAttached => "execution runtime not attached",
        };
        formatter.write_str(code)
    }
}

impl std::error::Error for RuntimeAttachError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundSandboxAuthorization {
    pub intent: ExecutionIntent,
    pub binding: SandboxBinding,
    pub canonical_workspace: std::path::PathBuf,
    pub roe_document: Vec<u8>,
    pub sampled_at: DateTime<Utc>,
    pub authorized_from: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

struct LiveAuthorization {
    approved: ApprovedExecution,
    paths: WorkPaths,
    held: PreparedWorkPaths,
}

struct Sha256Digest<'a>(&'a str);
struct ValidatedStartExecution<'a> {
    input: &'a StartExecution,
    roe_sha256: Sha256Digest<'a>,
    policy_sha256: Sha256Digest<'a>,
}

impl<'a> TryFrom<&'a StartExecution> for ValidatedStartExecution<'a> {
    type Error = WorkStoreError;

    fn try_from(input: &'a StartExecution) -> Result<Self> {
        validate_request_id(&input.client_request_id)?;
        canonical_uuid(&input.expected_candidate_id, "invalid RoE candidate ID")?;
        canonical_uuid(&input.expected_turn_id, "invalid intake turn ID")?;
        canonical_uuid(
            &input.expected_operator_action_id,
            "invalid operator action ID",
        )?;
        if input.expected_candidate_version <= 0 || input.expected_turn_sequence <= 0 {
            return Err(WorkStoreError::InvalidInput(
                "invalid execution approval version",
            ));
        }
        Ok(Self {
            input,
            roe_sha256: Sha256Digest::parse(&input.expected_roe_sha256)?,
            policy_sha256: Sha256Digest::parse(&input.expected_policy_sha256)?,
        })
    }
}

impl Sha256Digest<'_> {
    fn parse(value: &str) -> Result<Sha256Digest<'_>> {
        if value.len() != 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(WorkStoreError::InvalidInput("invalid SHA-256 digest"));
        }
        Ok(Sha256Digest(value))
    }

    fn as_str(&self) -> &str {
        self.0
    }
}

fn canonical_uuid(value: &str, message: &'static str) -> Result<()> {
    let parsed = Uuid::parse_str(value).map_err(|_| WorkStoreError::InvalidInput(message))?;
    if parsed.to_string() != value {
        return Err(WorkStoreError::InvalidInput(message));
    }
    Ok(())
}

#[derive(Eq, PartialEq)]
struct ApprovedExecution {
    work_state: String,
    owner_nonce: String,
    candidate_id: String,
    candidate_version: i64,
    turn_id: String,
    turn_sequence: i64,
    document: Vec<u8>,
    document_sha256: String,
    policy_sha256: String,
    operator_action_id: String,
    publication_state: String,
    candidate_document: Vec<u8>,
    candidate_document_sha256: String,
    candidate_policy_sha256: String,
    candidate_turn_id: String,
    candidate_turn_sequence: i64,
    latest_candidate_id: String,
    latest_candidate_version: i64,
}

fn approved_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<ApprovedExecution> {
    Ok(ApprovedExecution {
        work_state: row.try_get("work_state")?,
        owner_nonce: row.try_get("owner_nonce")?,
        candidate_id: row.try_get("candidate_id")?,
        candidate_version: row.try_get("candidate_version")?,
        turn_id: row.try_get("turn_id")?,
        turn_sequence: row.try_get("turn_sequence")?,
        document: row.try_get("document")?,
        document_sha256: row.try_get("document_sha256")?,
        policy_sha256: row.try_get("policy_sha256")?,
        operator_action_id: row.try_get("operator_action_id")?,
        publication_state: row.try_get("publication_state")?,
        candidate_document: row.try_get("candidate_document")?,
        candidate_document_sha256: row.try_get("candidate_document_sha256")?,
        candidate_policy_sha256: row.try_get("candidate_policy_sha256")?,
        candidate_turn_id: row.try_get("candidate_turn_id")?,
        candidate_turn_sequence: row.try_get("candidate_turn_sequence")?,
        latest_candidate_id: row.try_get("latest_candidate_id")?,
        latest_candidate_version: row.try_get("latest_candidate_version")?,
    })
}

const APPROVED_EXECUTION_QUERY: &str = "SELECT w.state AS work_state, w.owner_nonce, a.candidate_id, a.candidate_version, \
     a.turn_id, a.turn_sequence, a.document, a.document_sha256, a.policy_sha256, \
     a.operator_action_id, p.state AS publication_state, \
     c.document AS candidate_document, c.document_sha256 AS candidate_document_sha256, \
     c.policy_sha256 AS candidate_policy_sha256, c.turn_id AS candidate_turn_id, \
     c.turn_sequence AS candidate_turn_sequence, latest.id AS latest_candidate_id, \
     latest.version AS latest_candidate_version \
     FROM works w JOIN roe_approvals a ON a.work_id = w.id \
     JOIN roe_publications p ON p.work_id = w.id \
     JOIN roe_candidates c ON c.id = a.candidate_id AND c.work_id = w.id \
     JOIN roe_candidates latest ON latest.work_id = w.id \
       AND latest.version = (SELECT MAX(version) FROM roe_candidates WHERE work_id = w.id) \
     WHERE w.id = ?";

fn intent_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<ExecutionIntent> {
    Ok(ExecutionIntent {
        id: row.try_get("id")?,
        work_id: row.try_get::<String, _>("work_id")?.parse()?,
        client_request_id: row.try_get("client_request_id")?,
        owner_nonce: row.try_get("owner_nonce")?,
        candidate_id: row.try_get("candidate_id")?,
        candidate_version: row.try_get("candidate_version")?,
        turn_id: row.try_get("turn_id")?,
        turn_sequence: row.try_get("turn_sequence")?,
        operator_action_id: row.try_get("operator_action_id")?,
        roe_sha256: row.try_get("roe_sha256")?,
        policy_sha256: row.try_get("policy_sha256")?,
        sandbox_image: PinnedSandboxImage::parse(&row.try_get::<String, _>("sandbox_image")?)
            .map_err(|_| WorkStoreError::InvalidStoredState("invalid sandbox image".into()))?,
        created_at: row.try_get("created_at")?,
    })
}

fn binding_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<SandboxBinding> {
    Ok(SandboxBinding {
        work_id: row.try_get::<String, _>("work_id")?.parse()?,
        intent_id: row.try_get("intent_id")?,
        workspace_id: row.try_get("workspace_id")?,
        workspace_name: row.try_get("workspace_name")?,
        sandbox_id: row.try_get("sandbox_id")?,
        sandbox_name: row.try_get("sandbox_name")?,
        runtime_generation: row.try_get("runtime_generation")?,
        effective_policy_version: row.try_get("effective_policy_version")?,
        effective_policy_sha256: row.try_get("effective_policy_sha256")?,
        image_evidence: row.try_get("image_evidence")?,
        binding_digest: row.try_get("binding_digest")?,
        admitted_at: row.try_get("admitted_at")?,
    })
}

const INTENT_QUERY: &str = "SELECT id, work_id, client_request_id, owner_nonce, candidate_id, candidate_version, \
     turn_id, turn_sequence, operator_action_id, roe_sha256, policy_sha256, sandbox_image, created_at \
     FROM execution_intents WHERE work_id = ?";

const BINDING_QUERY: &str = "SELECT work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
     runtime_generation, effective_policy_version, effective_policy_sha256, image_evidence, \
     binding_digest, admitted_at FROM sandbox_bindings WHERE work_id = ?";

fn start_from_intent(intent: &ExecutionIntent) -> StartExecution {
    StartExecution {
        client_request_id: intent.client_request_id.clone(),
        expected_candidate_id: intent.candidate_id.clone(),
        expected_candidate_version: intent.candidate_version,
        expected_turn_id: intent.turn_id.clone(),
        expected_turn_sequence: intent.turn_sequence,
        expected_operator_action_id: intent.operator_action_id.clone(),
        expected_roe_sha256: intent.roe_sha256.clone(),
        expected_policy_sha256: intent.policy_sha256.clone(),
    }
}

fn validate_intent_authority(evidence: &ApprovedExecution, intent: &ExecutionIntent) -> Result<()> {
    let input = start_from_intent(intent);
    let validated = ValidatedStartExecution::try_from(&input)?;
    validate_approved(evidence, &validated)?;
    if evidence.owner_nonce != intent.owner_nonce {
        return Err(WorkStoreError::NeedsAttention);
    }
    Ok(())
}

fn valid_lower_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn binding_matches_input(binding: &SandboxBinding, input: &SandboxBindingInput) -> bool {
    binding.workspace_id == input.workspace_id
        && binding.workspace_name == input.workspace_name
        && binding.sandbox_id == input.sandbox_id
        && binding.sandbox_name == input.sandbox_name
        && binding.runtime_generation == input.runtime_generation
        && binding.effective_policy_version == input.effective_policy_version
        && binding.effective_policy_sha256 == input.effective_policy_sha256
        && binding.image_evidence == input.image_evidence
}

fn exact_replay(intent: &ExecutionIntent, input: &ValidatedStartExecution<'_>) -> bool {
    intent.client_request_id == input.input.client_request_id
        && intent.candidate_id == input.input.expected_candidate_id
        && intent.candidate_version == input.input.expected_candidate_version
        && intent.turn_id == input.input.expected_turn_id
        && intent.turn_sequence == input.input.expected_turn_sequence
        && intent.operator_action_id == input.input.expected_operator_action_id
        && intent.roe_sha256 == input.roe_sha256.as_str()
        && intent.policy_sha256 == input.policy_sha256.as_str()
}

fn validate_approved(
    evidence: &ApprovedExecution,
    input: &ValidatedStartExecution<'_>,
) -> Result<()> {
    if evidence.work_state != "approved" || evidence.publication_state != "approved" {
        return Err(WorkStoreError::NeedsAttention);
    }
    if evidence.candidate_id != input.input.expected_candidate_id
        || evidence.candidate_version != input.input.expected_candidate_version
        || evidence.turn_id != input.input.expected_turn_id
        || evidence.turn_sequence != input.input.expected_turn_sequence
        || evidence.operator_action_id != input.input.expected_operator_action_id
        || evidence.document_sha256 != input.roe_sha256.as_str()
        || evidence.policy_sha256 != input.policy_sha256.as_str()
    {
        return Err(WorkStoreError::RequestConflict);
    }
    if evidence.candidate_id != evidence.latest_candidate_id
        || evidence.candidate_version != evidence.latest_candidate_version
        || evidence.document != evidence.candidate_document
        || evidence.document_sha256 != evidence.candidate_document_sha256
        || evidence.policy_sha256 != evidence.candidate_policy_sha256
        || evidence.turn_id != evidence.candidate_turn_id
        || evidence.turn_sequence != evidence.candidate_turn_sequence
    {
        return Err(WorkStoreError::NeedsAttention);
    }
    canonical_uuid(&evidence.owner_nonce, "invalid stored Work owner nonce")
        .map_err(|_| WorkStoreError::InvalidStoredState("invalid Work owner nonce".into()))
}

fn parse_windows(
    document: &[u8],
    key: &str,
    required: bool,
) -> Result<Vec<(DateTime<Utc>, DateTime<Utc>)>> {
    let value: Value =
        serde_json::from_slice(document).map_err(|_| WorkStoreError::NeedsAttention)?;
    let machine = value
        .get("machine_enforcement")
        .and_then(Value::as_object)
        .ok_or(WorkStoreError::NeedsAttention)?;
    let Some(items) = machine.get(key) else {
        return if required {
            Err(WorkStoreError::NeedsAttention)
        } else {
            Ok(Vec::new())
        };
    };
    let items = items.as_array().ok_or(WorkStoreError::NeedsAttention)?;
    if required && items.is_empty() {
        return Err(WorkStoreError::NeedsAttention);
    }
    items
        .iter()
        .map(|item| {
            let (start, end) = if let Some(pair) = item.as_array().filter(|pair| pair.len() == 2) {
                (pair.first(), pair.get(1))
            } else {
                (item.get("start"), item.get("end"))
            };
            let parse = |value: Option<&Value>| -> Result<DateTime<Utc>> {
                DateTime::parse_from_rfc3339(
                    value
                        .and_then(Value::as_str)
                        .ok_or(WorkStoreError::NeedsAttention)?,
                )
                .map(|value| value.with_timezone(&Utc))
                .map_err(|_| WorkStoreError::NeedsAttention)
            };
            let (start, end) = (parse(start)?, parse(end)?);
            if start >= end {
                return Err(WorkStoreError::NeedsAttention);
            }
            Ok((start, end))
        })
        .collect()
}

fn require_live_window(document: &[u8], now: DateTime<Utc>) -> Result<()> {
    effective_authorization_component(document, now).map(|_| ())
}

fn merge_windows(
    mut windows: Vec<(DateTime<Utc>, DateTime<Utc>)>,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    windows.sort_unstable();
    let mut merged: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    for (start, end) in windows {
        if let Some((_, current_end)) = merged.last_mut()
            && start <= *current_end
        {
            *current_end = (*current_end).max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

fn effective_authorization_component(
    document: &[u8],
    now: DateTime<Utc>,
) -> Result<(DateTime<Utc>, DateTime<Utc>)> {
    let authorized = merge_windows(parse_windows(document, "authorized_windows", true)?);
    let blackouts = merge_windows(parse_windows(document, "blackout_windows", false)?);
    for (authorized_start, authorized_end) in authorized {
        let mut cursor = authorized_start;
        for (blackout_start, blackout_end) in blackouts.iter().copied() {
            if blackout_end <= cursor || blackout_start >= authorized_end {
                continue;
            }
            let gap_start = blackout_start.max(cursor);
            if cursor <= now && now < gap_start {
                return Ok((cursor, gap_start));
            }
            cursor = cursor.max(blackout_end.min(authorized_end));
            if cursor >= authorized_end {
                break;
            }
        }
        if cursor <= now && now < authorized_end {
            return Ok((cursor, authorized_end));
        }
    }
    Err(WorkStoreError::AuthorizationNotLive)
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;
    use crate::work_store::{ApprovalPreview, ExpectedTurn, ScopeDraft};

    fn document(authorized: &str, blackout: &str) -> Vec<u8> {
        format!(
            r#"{{"machine_enforcement":{{"authorized_windows":{authorized},"blackout_windows":{blackout}}}}}"#
        )
        .into_bytes()
    }

    async fn approved_clock_work(
        now: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> (tempfile::TempDir, WorkStore, WorkId, StartExecution) {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("clock-boundary-work", "Assess example.test")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap();
        let turn = store
            .claim_intake_turn(&work.id, "test-model")
            .await
            .unwrap()
            .unwrap();
        store
            .complete_intake_turn(&turn, "Review scope")
            .await
            .unwrap();
        let candidate = store
            .propose_roe_draft(
                &work.id,
                &ScopeDraft {
                    client: "Synthetic client".into(),
                    authorization_reference: "AUTH-CLOCK-1".into(),
                    start_date: (now - Duration::days(1)).date_naive().to_string(),
                    end_date: (now + Duration::days(1)).date_naive().to_string(),
                    testing_window: "UTC".into(),
                    engagement_type: "external".into(),
                    in_scope: vec!["example.test".into()],
                    out_of_scope: vec![],
                    authorized_windows: vec![[
                        (now - Duration::minutes(1)).to_rfc3339(),
                        end.to_rfc3339(),
                    ]],
                    prohibited_actions: vec![],
                    permitted_actions: vec![],
                },
                &ExpectedTurn {
                    id: turn.id,
                    sequence: turn.sequence,
                },
                None,
            )
            .await
            .unwrap();
        let approval = store
            .approve_roe(
                &work.id,
                &ApprovalPreview {
                    candidate_id: candidate.id.clone(),
                    candidate_version: candidate.version,
                    turn_id: candidate.turn_id.clone(),
                    turn_sequence: candidate.turn_sequence,
                    document_sha256: candidate.document_sha256.clone(),
                    policy_sha256: candidate.policy_sha256.clone(),
                },
                "00000000-0000-4000-8000-000000000052",
            )
            .await
            .unwrap();
        let request = StartExecution {
            client_request_id: "clock-boundary-start".into(),
            expected_candidate_id: candidate.id,
            expected_candidate_version: candidate.version,
            expected_turn_id: candidate.turn_id,
            expected_turn_sequence: candidate.turn_sequence,
            expected_operator_action_id: approval.operator_action_id,
            expected_roe_sha256: candidate.document_sha256,
            expected_policy_sha256: candidate.policy_sha256,
        };
        (home, store, work.id, request)
    }

    #[test]
    fn final_clock_sample_cannot_reuse_preflight_authorization() {
        let start = Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap();
        let end = start + Duration::minutes(1);
        let bytes = document(
            &format!(r#"[["{}","{}"]]"#, start.to_rfc3339(), end.to_rfc3339()),
            "[]",
        );
        let mut samples = [start + Duration::seconds(30), end].into_iter();
        assert!(require_live_window(&bytes, samples.next().unwrap()).is_ok());
        assert!(matches!(
            require_live_window(&bytes, samples.next().unwrap()),
            Err(WorkStoreError::AuthorizationNotLive)
        ));
    }

    #[tokio::test]
    async fn claim_resamples_at_the_final_transaction_boundary() {
        let now = Utc::now();
        let end = now + Duration::minutes(1);
        let (_home, store, work_id, request) = approved_clock_work(now, end).await;
        let image = PinnedSandboxImage::parse(
            "ghcr.io/bittersecurity/decepticon-sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap();
        let mut samples = [now, end].into_iter();
        assert!(matches!(
            store
                .claim_execution_intent_with_clock(&work_id, &request, &image, &mut || {
                    samples.next().unwrap()
                })
                .await,
            Err(WorkStoreError::AuthorizationNotLive)
        ));
        assert!(store.execution_intent(&work_id).await.unwrap().is_none());
        assert!(
            store
                .sandbox_reconciliation(&work_id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn exact_replay_after_expiry_returns_stored_intent() {
        let now = Utc::now();
        let end = now + Duration::minutes(1);
        let (_home, store, work_id, request) = approved_clock_work(now, end).await;
        let original_image = PinnedSandboxImage::parse(
            "ghcr.io/bittersecurity/decepticon-sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap();
        let mut live_samples = [now, now].into_iter();
        let created = store
            .claim_execution_intent_with_clock(&work_id, &request, &original_image, &mut || {
                live_samples.next().unwrap()
            })
            .await
            .unwrap();

        let changed_image = PinnedSandboxImage::parse(
            "ghcr.io/bittersecurity/decepticon-sandbox@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        )
        .unwrap();
        let replayed = store
            .claim_execution_intent_with_clock(&work_id, &request, &changed_image, &mut || {
                end + Duration::seconds(1)
            })
            .await
            .unwrap();

        assert_eq!(replayed, created);
        assert_eq!(replayed.sandbox_image, original_image);
    }

    #[tokio::test]
    async fn binding_commit_resamples_authorization_after_external_work() {
        let now = Utc::now();
        let end = now + Duration::minutes(1);
        let (_home, store, work_id, request) = approved_clock_work(now, end).await;
        let image = PinnedSandboxImage::parse(
            "ghcr.io/bittersecurity/decepticon-sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        )
        .unwrap();
        let mut live_clock = || now;
        store
            .claim_execution_intent_with_clock(&work_id, &request, &image, &mut live_clock)
            .await
            .unwrap();
        let claim = match store
            .claim_sandbox_reconciliation_with_clock(&work_id, &mut live_clock)
            .await
            .unwrap()
        {
            SandboxReconciliationClaimOutcome::Claimed(claim) => claim,
            SandboxReconciliationClaimOutcome::Admitted(_) => panic!("unexpected binding"),
        };
        let (workspace_name, sandbox_name) = claim.resource_names();
        let input = SandboxBindingInput {
            workspace_id: "workspace-id".into(),
            workspace_name,
            sandbox_id: "sandbox-id".into(),
            sandbox_name,
            runtime_generation: "generation-1".into(),
            effective_policy_version: 1,
            effective_policy_sha256: "b".repeat(64),
            image_evidence: Some(image.as_str().into()),
        };
        let mut samples = [now, end].into_iter();
        assert!(matches!(
            store
                .commit_sandbox_binding_with_clock(&claim, &input, &mut || {
                    samples.next().unwrap()
                })
                .await,
            Err(WorkStoreError::AuthorizationNotLive)
        ));
        assert!(store.sandbox_binding(&work_id).await.unwrap().is_none());
        assert_eq!(
            store
                .sandbox_reconciliation(&work_id)
                .await
                .unwrap()
                .unwrap()
                .state,
            SandboxReconciliationState::Reconciling
        );
    }

    #[test]
    fn blackout_and_malformed_or_reversed_intervals_fail_closed() {
        let start = Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap();
        let end = start + Duration::hours(1);
        let live = format!(r#"[["{}","{}"]]"#, start.to_rfc3339(), end.to_rfc3339());
        assert!(matches!(
            require_live_window(&document(&live, &live), start + Duration::minutes(1)),
            Err(WorkStoreError::AuthorizationNotLive)
        ));
        for invalid in [
            r#"[["not-a-date","2026-12-21T01:00:00Z"]]"#,
            r#"[["2026-12-21T01:00:00Z","2026-12-21T00:00:00Z"]]"#,
        ] {
            assert!(matches!(
                require_live_window(&document(invalid, "[]"), start),
                Err(WorkStoreError::NeedsAttention)
            ));
        }
    }

    #[test]
    fn effective_authorization_components_preserve_blackout_boundaries() {
        let at = |hour, minute| Utc.with_ymd_and_hms(2026, 12, 21, hour, minute, 0).unwrap();
        let bytes = document(
            &format!(
                r#"[["{}","{}"],["{}","{}"],["{}","{}"]]"#,
                at(0, 0).to_rfc3339(),
                at(4, 0).to_rfc3339(),
                at(3, 0).to_rfc3339(),
                at(7, 0).to_rfc3339(),
                at(7, 0).to_rfc3339(),
                at(10, 0).to_rfc3339(),
            ),
            &format!(
                r#"[["{}","{}"],["{}","{}"],["{}","{}"]]"#,
                at(4, 0).to_rfc3339(),
                at(4, 30).to_rfc3339(),
                at(4, 15).to_rfc3339(),
                at(5, 0).to_rfc3339(),
                at(5, 0).to_rfc3339(),
                at(5, 30).to_rfc3339(),
            ),
        );

        assert_eq!(
            effective_authorization_component(&bytes, at(3, 30)).unwrap(),
            (at(0, 0), at(4, 0))
        );
        assert!(matches!(
            effective_authorization_component(&bytes, at(4, 0)),
            Err(WorkStoreError::AuthorizationNotLive)
        ));
        assert_eq!(
            effective_authorization_component(&bytes, at(5, 30)).unwrap(),
            (at(5, 30), at(10, 0))
        );
        assert!(matches!(
            effective_authorization_component(&bytes, at(10, 0)),
            Err(WorkStoreError::AuthorizationNotLive)
        ));
    }
}

impl WorkStore {
    pub async fn execution_intent(&self, work_id: &WorkId) -> Result<Option<ExecutionIntent>> {
        let row = sqlx::query(INTENT_QUERY)
            .bind(work_id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(intent_from_row).transpose()
    }

    pub async fn sandbox_reconciliation(
        &self,
        work_id: &WorkId,
    ) -> Result<Option<SandboxReconciliation>> {
        let row = sqlx::query(
            "SELECT work_id, intent_id, state, attempt_token, reason_code, created_at, updated_at \
             FROM sandbox_reconciliations WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(SandboxReconciliation {
                work_id: row.try_get::<String, _>("work_id")?.parse()?,
                intent_id: row.try_get("intent_id")?,
                state: SandboxReconciliationState::parse(&row.try_get::<String, _>("state")?)?,
                attempt_token: row.try_get("attempt_token")?,
                reason_code: row.try_get("reason_code")?,
                created_at: row.try_get("created_at")?,
                updated_at: row.try_get("updated_at")?,
            })
        })
        .transpose()
    }

    pub async fn sandbox_binding(&self, work_id: &WorkId) -> Result<Option<SandboxBinding>> {
        let row = sqlx::query(BINDING_QUERY)
            .bind(work_id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(binding_from_row).transpose()
    }

    pub async fn bound_sandbox_authorization(
        &self,
        work_id: &WorkId,
        intent_id: &str,
    ) -> std::result::Result<BoundSandboxAuthorization, RuntimeAttachError> {
        self.bound_sandbox_authorization_with_clock(work_id, intent_id, Utc::now())
            .await
    }

    async fn bound_sandbox_authorization_with_clock(
        &self,
        work_id: &WorkId,
        intent_id: &str,
        sampled_at: DateTime<Utc>,
    ) -> std::result::Result<BoundSandboxAuthorization, RuntimeAttachError> {
        if self
            .get(work_id)
            .await
            .map_err(|_| RuntimeAttachError::StorageUnavailable)?
            .is_none()
        {
            return Err(RuntimeAttachError::Missing(RuntimeMissing::Work));
        }
        let intent = self
            .execution_intent(work_id)
            .await
            .map_err(|_| RuntimeAttachError::StorageUnavailable)?
            .ok_or(RuntimeAttachError::Missing(RuntimeMissing::Intent))?;
        if intent.id != intent_id {
            return Err(RuntimeAttachError::Conflict(RuntimeConflict::PathIntent));
        }
        let binding = self
            .sandbox_binding(work_id)
            .await
            .map_err(|_| RuntimeAttachError::StorageUnavailable)?
            .ok_or(RuntimeAttachError::Missing(RuntimeMissing::Binding))?;
        if binding.work_id != *work_id || binding.intent_id != intent.id {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ));
        }
        let reconciliation = self
            .sandbox_reconciliation(work_id)
            .await
            .map_err(|_| RuntimeAttachError::StorageUnavailable)?
            .ok_or(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ))?;
        if reconciliation.intent_id != intent.id
            || reconciliation.state != SandboxReconciliationState::Admitted
            || reconciliation.reason_code.is_some()
        {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ));
        }
        let prepared = self
            .live_authorization_with_clock(&intent, &mut || sampled_at)
            .await
            .map_err(|error| match error {
                WorkStoreError::AuthorizationNotLive => RuntimeAttachError::AuthorizationNotLive,
                WorkStoreError::NeedsAttention
                | WorkStoreError::UnsafePath(_)
                | WorkStoreError::RequestConflict => {
                    RuntimeAttachError::Conflict(RuntimeConflict::PathIntent)
                }
                _ => RuntimeAttachError::StorageUnavailable,
            })?;
        let (authorized_from, expires_at) = effective_authorization_component(
            &prepared.approved.document,
            sampled_at,
        )
        .map_err(|error| match error {
            WorkStoreError::AuthorizationNotLive => RuntimeAttachError::AuthorizationNotLive,
            _ => RuntimeAttachError::Conflict(RuntimeConflict::PathIntent),
        })?;
        let workspace = prepared
            .paths
            .workspace
            .to_str()
            .ok_or(RuntimeAttachError::Conflict(RuntimeConflict::PathIntent))?;
        let digest = sandbox_binding_digest(workspace, &intent.policy_sha256, &intent.roe_sha256)
            .map_err(|_| RuntimeAttachError::Conflict(RuntimeConflict::BindingIdentity))?;
        if binding.binding_digest != digest {
            return Err(RuntimeAttachError::Conflict(
                RuntimeConflict::BindingIdentity,
            ));
        }
        Ok(BoundSandboxAuthorization {
            intent,
            binding,
            canonical_workspace: prepared.paths.workspace,
            roe_document: prepared.approved.document,
            sampled_at,
            authorized_from,
            expires_at,
        })
    }

    async fn live_authorization_with_clock<F>(
        &self,
        intent: &ExecutionIntent,
        clock: &mut F,
    ) -> Result<LiveAuthorization>
    where
        F: FnMut() -> DateTime<Utc>,
    {
        let row = sqlx::query(APPROVED_EXECUTION_QUERY)
            .bind(intent.work_id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let approved = approved_from_row(&row)?;
        validate_intent_authority(&approved, intent)?;
        let checked = preflight_reviewed(&approved.document, intent.work_id.as_str())
            .await
            .map_err(|_| WorkStoreError::NeedsAttention)?;
        if checked.sha256 != intent.roe_sha256 || checked.policy_sha256 != intent.policy_sha256 {
            return Err(WorkStoreError::NeedsAttention);
        }
        require_live_window(&approved.document, clock())?;
        let latest_turn: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT id, sequence, state FROM intake_turns WHERE work_id = ? \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(intent.work_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        if !matches!(latest_turn, Some((ref id, sequence, ref state))
            if id == &intent.turn_id && sequence == intent.turn_sequence && state == "completed")
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let unresolved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state != 'completed'",
        )
        .bind(intent.work_id.as_str())
        .fetch_one(&self.pool)
        .await?;
        if unresolved != 0 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let paths = self
            .paths(&intent.work_id)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let held = prepare_work_paths(
            &self.home,
            &paths,
            &intent.work_id,
            &intent.owner_nonce,
            false,
        )?;
        held.recheck(&self.home, &paths, &intent.work_id, &intent.owner_nonce)?;
        held.verify_roe(&paths, &approved.document)?;
        held.recheck(&self.home, &paths, &intent.work_id, &intent.owner_nonce)?;
        Ok(LiveAuthorization {
            approved,
            paths,
            held,
        })
    }

    async fn revalidate_authorization_in_transaction<F>(
        &self,
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        intent: &ExecutionIntent,
        prepared: &LiveAuthorization,
        clock: &mut F,
    ) -> Result<()>
    where
        F: FnMut() -> DateTime<Utc>,
    {
        let row = sqlx::query(APPROVED_EXECUTION_QUERY)
            .bind(intent.work_id.as_str())
            .fetch_optional(&mut **transaction)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let current = approved_from_row(&row)?;
        if current != prepared.approved {
            return Err(WorkStoreError::NeedsAttention);
        }
        validate_intent_authority(&current, intent)?;
        let latest_turn: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT id, sequence, state FROM intake_turns WHERE work_id = ? \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(intent.work_id.as_str())
        .fetch_optional(&mut **transaction)
        .await?;
        if !matches!(latest_turn, Some((ref id, sequence, ref state))
            if id == &intent.turn_id && sequence == intent.turn_sequence && state == "completed")
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let unresolved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state != 'completed'",
        )
        .bind(intent.work_id.as_str())
        .fetch_one(&mut **transaction)
        .await?;
        if unresolved != 0 {
            return Err(WorkStoreError::NeedsAttention);
        }
        prepared.held.recheck(
            &self.home,
            &prepared.paths,
            &intent.work_id,
            &intent.owner_nonce,
        )?;
        prepared
            .held
            .verify_roe(&prepared.paths, &current.document)?;
        prepared.held.recheck(
            &self.home,
            &prepared.paths,
            &intent.work_id,
            &intent.owner_nonce,
        )?;
        require_live_window(&current.document, clock())
    }

    pub async fn claim_sandbox_reconciliation(
        &self,
        work_id: &WorkId,
    ) -> Result<SandboxReconciliationClaimOutcome> {
        self.claim_sandbox_reconciliation_with_clock(work_id, &mut Utc::now)
            .await
    }

    async fn claim_sandbox_reconciliation_with_clock<F>(
        &self,
        work_id: &WorkId,
        clock: &mut F,
    ) -> Result<SandboxReconciliationClaimOutcome>
    where
        F: FnMut() -> DateTime<Utc>,
    {
        if let Some(binding) = self.sandbox_binding(work_id).await? {
            return Ok(SandboxReconciliationClaimOutcome::Admitted(binding));
        }
        let intent = self
            .execution_intent(work_id)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let prepared = self.live_authorization_with_clock(&intent, clock).await?;
        let mut connection = self.pool.acquire().await?;
        let mut transaction = (*connection).begin_with("BEGIN IMMEDIATE").await?;
        if let Some(row) = sqlx::query(BINDING_QUERY)
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?
        {
            return Ok(SandboxReconciliationClaimOutcome::Admitted(
                binding_from_row(&row)?,
            ));
        }
        let row = sqlx::query(
            "SELECT state, attempt_token FROM sandbox_reconciliations \
             WHERE work_id = ? AND intent_id = ?",
        )
        .bind(work_id.as_str())
        .bind(&intent.id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or_else(|| {
            WorkStoreError::InvalidStoredState("execution intent has no reconciliation".into())
        })?;
        let state = SandboxReconciliationState::parse(&row.try_get::<String, _>("state")?)?;
        let previous: String = row.try_get("attempt_token")?;
        let attempt_id = match state {
            SandboxReconciliationState::Pending => {
                let attempt_id = Uuid::new_v4().to_string();
                let changed = sqlx::query(
                    "UPDATE sandbox_reconciliations SET state = 'reconciling', \
                     attempt_token = ?, reason_code = NULL, updated_at = ? \
                     WHERE work_id = ? AND intent_id = ? AND state = 'pending' \
                     AND attempt_token = ?",
                )
                .bind(&attempt_id)
                .bind(clock().to_rfc3339())
                .bind(work_id.as_str())
                .bind(&intent.id)
                .bind(&previous)
                .execute(&mut *transaction)
                .await?;
                if changed.rows_affected() != 1 {
                    return Err(WorkStoreError::RequestConflict);
                }
                attempt_id
            }
            SandboxReconciliationState::Reconciling => {
                canonical_uuid(&previous, "invalid reconciliation attempt ID").map_err(|_| {
                    WorkStoreError::InvalidStoredState("invalid reconciliation attempt ID".into())
                })?;
                previous
            }
            SandboxReconciliationState::NeedsAttention => {
                return Err(WorkStoreError::NeedsAttention);
            }
            SandboxReconciliationState::Admitted => {
                return Err(WorkStoreError::InvalidStoredState(
                    "admitted reconciliation has no binding".into(),
                ));
            }
        };
        self.revalidate_authorization_in_transaction(&mut transaction, &intent, &prepared, clock)
            .await?;
        transaction.commit().await?;
        Ok(SandboxReconciliationClaimOutcome::Claimed(
            SandboxReconciliationClaim {
                intent,
                attempt_id,
                canonical_workspace: prepared.paths.workspace,
                roe_document: prepared.approved.document,
            },
        ))
    }

    pub async fn authorize_sandbox_reconciliation(
        &self,
        claim: &SandboxReconciliationClaim,
    ) -> Result<()> {
        let prepared = self
            .live_authorization_with_clock(&claim.intent, &mut Utc::now)
            .await?;
        if prepared.paths.workspace != claim.canonical_workspace
            || prepared.approved.document != claim.roe_document
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let exact: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sandbox_reconciliations \
             WHERE work_id = ? AND intent_id = ? AND state = 'reconciling' \
             AND attempt_token = ? AND reason_code IS NULL",
        )
        .bind(claim.intent.work_id.as_str())
        .bind(&claim.intent.id)
        .bind(&claim.attempt_id)
        .fetch_one(&self.pool)
        .await?;
        if exact != 1 {
            return Err(WorkStoreError::RequestConflict);
        }
        Ok(())
    }

    pub async fn mark_sandbox_needs_attention(
        &self,
        claim: &SandboxReconciliationClaim,
        reason: SandboxAttentionReason,
    ) -> Result<()> {
        let changed = sqlx::query(
            "UPDATE sandbox_reconciliations SET state = 'needs_attention', reason_code = ?, \
             updated_at = ? WHERE work_id = ? AND intent_id = ? AND state = 'reconciling' \
             AND attempt_token = ? AND reason_code IS NULL",
        )
        .bind(reason.as_str())
        .bind(Utc::now().to_rfc3339())
        .bind(claim.intent.work_id.as_str())
        .bind(&claim.intent.id)
        .bind(&claim.attempt_id)
        .execute(&self.pool)
        .await?;
        if changed.rows_affected() == 1 {
            return Ok(());
        }
        let current: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT state, attempt_token, reason_code FROM sandbox_reconciliations \
             WHERE work_id = ? AND intent_id = ?",
        )
        .bind(claim.intent.work_id.as_str())
        .bind(&claim.intent.id)
        .fetch_optional(&self.pool)
        .await?;
        if matches!(current, Some((ref state, ref token, Some(ref code)))
            if state == "needs_attention" && token == &claim.attempt_id && code == reason.as_str())
        {
            Ok(())
        } else {
            Err(WorkStoreError::RequestConflict)
        }
    }

    pub async fn commit_sandbox_binding(
        &self,
        claim: &SandboxReconciliationClaim,
        input: &SandboxBindingInput,
    ) -> Result<SandboxBinding> {
        self.commit_sandbox_binding_with_clock(claim, input, &mut Utc::now)
            .await
    }

    async fn commit_sandbox_binding_with_clock<F>(
        &self,
        claim: &SandboxReconciliationClaim,
        input: &SandboxBindingInput,
        clock: &mut F,
    ) -> Result<SandboxBinding>
    where
        F: FnMut() -> DateTime<Utc>,
    {
        if let Some(binding) = self.sandbox_binding(&claim.intent.work_id).await? {
            return if binding.intent_id == claim.intent.id && binding_matches_input(&binding, input)
            {
                Ok(binding)
            } else {
                Err(WorkStoreError::RequestConflict)
            };
        }
        if input.workspace_id.is_empty()
            || input.workspace_name.is_empty()
            || input.sandbox_id.is_empty()
            || input.sandbox_name.is_empty()
            || input.runtime_generation.is_empty()
            || input.effective_policy_version <= 0
            || !valid_lower_sha256(&input.effective_policy_sha256)
            || input.image_evidence.as_deref() != Some(claim.intent.sandbox_image.as_str())
        {
            return Err(WorkStoreError::InvalidInput(
                "invalid sandbox binding receipt",
            ));
        }
        let (workspace_name, sandbox_name) = claim.resource_names();
        if input.workspace_name != workspace_name || input.sandbox_name != sandbox_name {
            return Err(WorkStoreError::InvalidInput(
                "sandbox binding receipt has unexpected names",
            ));
        }
        let prepared = self
            .live_authorization_with_clock(&claim.intent, clock)
            .await?;
        if prepared.paths.workspace != claim.canonical_workspace
            || prepared.approved.document != claim.roe_document
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let workspace = prepared
            .paths
            .workspace
            .to_str()
            .ok_or(WorkStoreError::InvalidInput("non-UTF-8 workspace path"))?;
        let binding_digest = sandbox_binding_digest(
            workspace,
            &claim.intent.policy_sha256,
            &claim.intent.roe_sha256,
        )
        .map_err(|_| WorkStoreError::NeedsAttention)?;
        let mut connection = self.pool.acquire().await?;
        let mut transaction = (*connection).begin_with("BEGIN IMMEDIATE").await?;
        if let Some(row) = sqlx::query(BINDING_QUERY)
            .bind(claim.intent.work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?
        {
            let binding = binding_from_row(&row)?;
            return if binding.intent_id == claim.intent.id && binding_matches_input(&binding, input)
            {
                Ok(binding)
            } else {
                Err(WorkStoreError::RequestConflict)
            };
        }
        let exact: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sandbox_reconciliations \
             WHERE work_id = ? AND intent_id = ? AND state = 'reconciling' \
             AND attempt_token = ? AND reason_code IS NULL",
        )
        .bind(claim.intent.work_id.as_str())
        .bind(&claim.intent.id)
        .bind(&claim.attempt_id)
        .fetch_one(&mut *transaction)
        .await?;
        if exact != 1 {
            return Err(WorkStoreError::RequestConflict);
        }
        self.revalidate_authorization_in_transaction(
            &mut transaction,
            &claim.intent,
            &prepared,
            clock,
        )
        .await?;
        let binding = SandboxBinding {
            work_id: claim.intent.work_id.clone(),
            intent_id: claim.intent.id.clone(),
            workspace_id: input.workspace_id.clone(),
            workspace_name: input.workspace_name.clone(),
            sandbox_id: input.sandbox_id.clone(),
            sandbox_name: input.sandbox_name.clone(),
            runtime_generation: input.runtime_generation.clone(),
            effective_policy_version: input.effective_policy_version,
            effective_policy_sha256: input.effective_policy_sha256.clone(),
            image_evidence: input.image_evidence.clone(),
            binding_digest,
            admitted_at: clock().to_rfc3339(),
        };
        sqlx::query(
            "INSERT INTO sandbox_bindings \
             (work_id, intent_id, workspace_id, workspace_name, sandbox_id, sandbox_name, \
              runtime_generation, effective_policy_version, effective_policy_sha256, \
              image_evidence, binding_digest, admitted_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(binding.work_id.as_str())
        .bind(&binding.intent_id)
        .bind(&binding.workspace_id)
        .bind(&binding.workspace_name)
        .bind(&binding.sandbox_id)
        .bind(&binding.sandbox_name)
        .bind(&binding.runtime_generation)
        .bind(binding.effective_policy_version)
        .bind(&binding.effective_policy_sha256)
        .bind(&binding.image_evidence)
        .bind(&binding.binding_digest)
        .bind(&binding.admitted_at)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(binding)
    }

    pub async fn claim_execution_intent(
        &self,
        work_id: &WorkId,
        input: &StartExecution,
        sandbox_image: &PinnedSandboxImage,
    ) -> Result<ExecutionIntent> {
        self.claim_execution_intent_with_clock(work_id, input, sandbox_image, &mut Utc::now)
            .await
    }

    async fn claim_execution_intent_with_clock<F>(
        &self,
        work_id: &WorkId,
        input: &StartExecution,
        sandbox_image: &PinnedSandboxImage,
        clock: &mut F,
    ) -> Result<ExecutionIntent>
    where
        F: FnMut() -> DateTime<Utc>,
    {
        let validated = ValidatedStartExecution::try_from(input)?;
        if let Some(existing) = self.execution_intent(work_id).await? {
            return if exact_replay(&existing, &validated) {
                Ok(existing)
            } else {
                Err(WorkStoreError::RequestConflict)
            };
        }

        let row = sqlx::query(APPROVED_EXECUTION_QUERY)
            .bind(work_id.as_str())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let prepared = approved_from_row(&row)?;
        validate_approved(&prepared, &validated)?;
        let checked = preflight_reviewed(&prepared.document, work_id.as_str())
            .await
            .map_err(|_| WorkStoreError::NeedsAttention)?;
        if checked.sha256 != prepared.document_sha256
            || checked.policy_sha256 != prepared.policy_sha256
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        require_live_window(&prepared.document, clock())?;
        let paths = self
            .paths(work_id)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let held = prepare_work_paths(&self.home, &paths, work_id, &prepared.owner_nonce, false)?;
        held.recheck(&self.home, &paths, work_id, &prepared.owner_nonce)?;
        held.verify_roe(&paths, &prepared.document)?;
        held.recheck(&self.home, &paths, work_id, &prepared.owner_nonce)?;

        let mut connection = self.pool.acquire().await?;
        let mut transaction = (*connection).begin_with("BEGIN IMMEDIATE").await?;
        if let Some(row) = sqlx::query(INTENT_QUERY)
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?
        {
            let existing = intent_from_row(&row)?;
            return if exact_replay(&existing, &validated) {
                Ok(existing)
            } else {
                Err(WorkStoreError::RequestConflict)
            };
        }
        let row = sqlx::query(APPROVED_EXECUTION_QUERY)
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(WorkStoreError::NeedsAttention)?;
        let current = approved_from_row(&row)?;
        if current != prepared {
            return Err(WorkStoreError::NeedsAttention);
        }
        validate_approved(&current, &validated)?;
        let latest_turn: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT id, sequence, state FROM intake_turns WHERE work_id = ? \
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        if !matches!(latest_turn, Some((ref id, sequence, ref state))
            if id == &current.turn_id && sequence == current.turn_sequence && state == "completed")
        {
            return Err(WorkStoreError::NeedsAttention);
        }
        let unresolved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state != 'completed'",
        )
        .bind(work_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        if unresolved != 0 {
            return Err(WorkStoreError::NeedsAttention);
        }
        held.recheck(&self.home, &paths, work_id, &current.owner_nonce)?;
        held.verify_roe(&paths, &current.document)?;
        held.recheck(&self.home, &paths, work_id, &current.owner_nonce)?;
        let admitted_at = clock();
        require_live_window(&current.document, admitted_at)?;

        let intent = ExecutionIntent {
            id: format!("intent-{}", Uuid::new_v4()),
            work_id: work_id.clone(),
            client_request_id: validated.input.client_request_id.clone(),
            owner_nonce: current.owner_nonce,
            candidate_id: current.candidate_id,
            candidate_version: current.candidate_version,
            turn_id: current.turn_id,
            turn_sequence: current.turn_sequence,
            operator_action_id: current.operator_action_id,
            roe_sha256: current.document_sha256,
            policy_sha256: current.policy_sha256,
            sandbox_image: sandbox_image.clone(),
            created_at: admitted_at.to_rfc3339(),
        };
        sqlx::query(
            "INSERT INTO execution_intents \
             (id, work_id, client_request_id, owner_nonce, candidate_id, candidate_version, \
              turn_id, turn_sequence, operator_action_id, roe_sha256, policy_sha256, sandbox_image, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&intent.id)
        .bind(intent.work_id.as_str())
        .bind(&intent.client_request_id)
        .bind(&intent.owner_nonce)
        .bind(&intent.candidate_id)
        .bind(intent.candidate_version)
        .bind(&intent.turn_id)
        .bind(intent.turn_sequence)
        .bind(&intent.operator_action_id)
        .bind(&intent.roe_sha256)
        .bind(&intent.policy_sha256)
        .bind(intent.sandbox_image.as_str())
        .bind(&intent.created_at)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO sandbox_reconciliations \
             (work_id, intent_id, state, attempt_token, reason_code, created_at, updated_at) \
             VALUES (?, ?, 'pending', ?, NULL, ?, ?)",
        )
        .bind(intent.work_id.as_str())
        .bind(&intent.id)
        .bind(format!("attempt-{}", Uuid::new_v4()))
        .bind(&intent.created_at)
        .bind(&intent.created_at)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(intent)
    }
}
