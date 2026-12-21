use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Connection, Row};
use uuid::Uuid;

use super::provisioning::prepare_work_paths;
use super::{Result, WorkId, WorkStore, WorkStoreError, validate_request_id};
use crate::operator_api::preflight_reviewed;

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

const INTENT_QUERY: &str = "SELECT id, work_id, client_request_id, owner_nonce, candidate_id, candidate_version, \
     turn_id, turn_sequence, operator_action_id, roe_sha256, policy_sha256, sandbox_image, created_at \
     FROM execution_intents WHERE work_id = ?";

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
    let authorized = parse_windows(document, "authorized_windows", true)?;
    let blackout = parse_windows(document, "blackout_windows", false)?;
    if !authorized
        .iter()
        .any(|(start, end)| *start <= now && now < *end)
        || blackout
            .iter()
            .any(|(start, end)| *start <= now && now < *end)
    {
        return Err(WorkStoreError::AuthorizationNotLive);
    }
    Ok(())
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
