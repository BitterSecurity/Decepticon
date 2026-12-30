//! Host-owned engagement identity, intake, RoE approval, and publication state.
//!
//! The index is outside every sandbox-mounted workspace. Execution admission
//! and sandbox creation remain separate boundaries.

#[cfg(any(test, windows))]
use std::sync::Arc;
#[cfg(test)]
use std::{collections::VecDeque, sync::Mutex};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use uuid::Uuid;

mod execution_intent;
pub mod intake_model;
mod migration;
pub mod provisioning;
mod quantum_run;
pub(crate) use quantum_run::MAX_OBSERVATION_BYTES;
#[cfg(test)]
pub(crate) use quantum_run::tests::fixture as quantum_run_fixture;
mod quantum_saver;
mod roe;
mod server_lease;
mod transition;
#[cfg(windows)]
pub(crate) mod windows_security;

pub use execution_intent::{
    BoundSandboxAuthorization, ExecutionIntent, PinnedSandboxImage, RuntimeAttachError,
    RuntimeConflict, RuntimeMissing, SandboxAttentionReason, SandboxBinding, SandboxBindingInput,
    SandboxReconciliation, SandboxReconciliationClaim, SandboxReconciliationClaimOutcome,
    SandboxReconciliationState, StartExecution,
};
pub use quantum_run::{
    AttemptClaim, CancelReason, CancelRequestedAttempt, ClaimDecision, ClaimOperation,
    DispatchedAttempt, EventPage, PendingQuantumDispatch, ProcessInstanceId, QuantumAttempt,
    QuantumAttemptId, QuantumAttemptOperation, QuantumAttemptState, QuantumCheckpointReceipt,
    QuantumDispatchResolution, QuantumEvent, QuantumEventKind, QuantumRun, QuantumRunError,
    QuantumRunId, QuantumRunState, RecoveryReport, RunGraphPin, RunRequestId, Sha256Digest,
    StoredGraphPin,
};
pub(crate) use quantum_run::{
    CancelCommitResolution, DurableGraphOutcome, DurableQuantumObservation, DurableQuestion,
    DurableQuestionOption, ObservationCommitResolution, TerminalAuthority,
    TerminalCommitResolution, TerminalIntent, ToolPhase,
};
pub use quantum_saver::{
    ActiveQuantumSaver, AttestedQuantumAttempt, AttestedQuantumCheckpoint,
    PendingQuantumAttestation, PendingVerifiedResumeDispatch, PreparedQuantumSaver,
    QuantumCheckpointSelection, VerifiedResumeCheckpoint, VerifiedResumeClaimDecision,
    VerifiedResumeDispatchResolution,
};
pub(crate) use quantum_saver::{
    InvocationDispatchResolution, PendingInvocationDispatch, PendingQuantumInvocationSeal,
    PreDispatchFailure, PreparedInvocationClaim, QuantumSaverInvocation, QuiescentQuantumSaver,
    SealedQuantumInvocation,
};
pub use roe::{
    ApprovalPreview, ExpectedCandidate, ExpectedTurn, RoeApproval, RoeCandidate, ScopeDraft,
};
pub use server_lease::WorkServerLease;

const MAX_REQUEST_ID_BYTES: usize = 128;
const MAX_MESSAGE_BYTES: usize = 1_048_576;
const MAX_TITLE_CHARS: usize = 80;
const MAX_RENAMED_TITLE_CHARS: usize = 160;

pub type Result<T> = std::result::Result<T, WorkStoreError>;

#[derive(Debug)]
pub enum WorkStoreError {
    Io(std::io::Error),
    Database(sqlx::Error),
    InvalidInput(&'static str),
    InvalidProposal(String),
    UnsafePath(PathBuf),
    RequestConflict,
    InvalidStoredState(String),
    UnsupportedSchema(i64),
    UnsupportedPublication,
    AuthorizationNotLive,
    NeedsAttention,
    ServerAlreadyRunning,
}

impl fmt::Display for WorkStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "work store filesystem error: {err}"),
            Self::Database(err) => write!(f, "work store database error: {err}"),
            Self::InvalidInput(reason) => write!(f, "invalid work input: {reason}"),
            Self::InvalidProposal(reason) => write!(f, "invalid RoE proposal: {reason}"),
            Self::UnsafePath(path) => write!(f, "unsafe work store path: {}", path.display()),
            Self::RequestConflict => write!(f, "client request ID already has different content"),
            Self::InvalidStoredState(state) => write!(f, "invalid stored work state: {state}"),
            Self::UnsupportedSchema(version) => {
                write!(f, "unsupported work index schema: {version}")
            }
            Self::UnsupportedPublication => {
                write!(f, "work path publication is unsupported on this host")
            }
            Self::AuthorizationNotLive => write!(f, "execution authorization is not live"),
            Self::NeedsAttention => write!(f, "work path conflict requires operator attention"),
            Self::ServerAlreadyRunning => write!(f, "work service already runs for this home"),
        }
    }
}

impl std::error::Error for WorkStoreError {}

impl From<std::io::Error> for WorkStoreError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<sqlx::Error> for WorkStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Generated identity, never derived from an editable title or a target name.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct WorkId(String);

impl WorkId {
    fn new() -> Self {
        Self(format!("work-{}", Uuid::new_v4()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for WorkId {
    type Err = WorkStoreError;

    fn from_str(value: &str) -> Result<Self> {
        let uuid = value
            .strip_prefix("work-")
            .ok_or(WorkStoreError::InvalidInput("invalid work ID"))?;
        let parsed =
            Uuid::parse_str(uuid).map_err(|_| WorkStoreError::InvalidInput("invalid work ID"))?;
        if parsed.to_string() != uuid {
            return Err(WorkStoreError::InvalidInput("invalid work ID"));
        }
        Ok(Self(value.to_owned()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkState {
    Provisioning,
    Interviewing,
    ApprovalPending,
    Approved,
    NeedsAttention,
}

impl WorkState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Provisioning => "provisioning",
            Self::Interviewing => "interviewing",
            Self::ApprovalPending => "approval_pending",
            Self::Approved => "approved",
            Self::NeedsAttention => "needs_attention",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "provisioning" => Ok(Self::Provisioning),
            "interviewing" => Ok(Self::Interviewing),
            "approval_pending" => Ok(Self::ApprovalPending),
            "approved" => Ok(Self::Approved),
            "needs_attention" => Ok(Self::NeedsAttention),
            _ => Err(WorkStoreError::InvalidStoredState(value.to_owned())),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Work {
    pub id: WorkId,
    pub title: String,
    pub state: WorkState,
    pub created_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirstMessage {
    pub id: String,
    pub work_id: WorkId,
    pub client_request_id: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntakeTurn {
    pub sequence: i64,
    pub id: String,
    pub work_id: WorkId,
    pub client_request_id: String,
    pub user_content: String,
    pub assistant_content: Option<String>,
    pub state: String,
    pub created_at: String,
}

/// Unsent composer state; this does not create or update a timeline turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkDraft {
    pub content: String,
    pub request_id: Option<String>,
    pub revision: i64,
}

pub enum DraftSave {
    Saved(i64),
    Missing,
    Conflict(i64),
}

/// Only the workspace path may later be mapped into an engagement sandbox.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkPaths {
    pub workspace: PathBuf,
    pub trusted_state: PathBuf,
}

#[derive(Clone)]
pub struct WorkStore {
    pool: SqlitePool,
    home: PathBuf,
    #[cfg(test)]
    quantum_ack_losses: Arc<Mutex<VecDeque<QuantumAckLoss>>>,
    #[cfg(windows)]
    _path_guards: Arc<Vec<Vec<fs::File>>>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QuantumAckLoss {
    Dispatch,
    DispatchPreCommit,
    Rejection,
    RejectionPreCommit,
    Observation,
    ObservationPreCommit,
    Cancel,
    CancelPreCommit,
    Terminal,
    TerminalPreCommit,
    Seal,
}

impl WorkStore {
    #[cfg(test)]
    pub(crate) fn arm_quantum_ack_loss(&self, transition: QuantumAckLoss) {
        self.quantum_ack_losses
            .lock()
            .expect("quantum ack-loss queue poisoned")
            .push_back(transition);
    }

    #[cfg(test)]
    pub(crate) fn take_quantum_ack_loss(&self, transition: QuantumAckLoss) -> bool {
        let mut losses = self
            .quantum_ack_losses
            .lock()
            .expect("quantum ack-loss queue poisoned");
        if losses.front() == Some(&transition) {
            losses.pop_front();
            true
        } else {
            false
        }
    }

    /// Hold the single service-process lease before accepting local requests.
    pub fn acquire_server_lease(&self) -> Result<WorkServerLease> {
        server_lease::acquire(&self.home)
    }

    /// Open the host-owned work index. The caller must be the trusted local
    /// service, not an agent tool or a process inside an OpenShell sandbox.
    pub async fn open(home: &Path) -> Result<Self> {
        #[cfg(windows)]
        let absolute_home = if home.is_absolute() {
            home.to_path_buf()
        } else {
            std::env::current_dir()?.join(home)
        };
        #[cfg(windows)]
        let home = absolute_home.as_path();
        #[cfg(windows)]
        let home_guard = windows_security::ensure_directory_held(home, false)?;
        #[cfg(not(windows))]
        ensure_directory(home)?;
        let home = home.canonicalize()?;
        #[cfg(windows)]
        windows_security::same_chain(&home_guard, &home)?;
        let state = home.join("state");
        let engagements = state.join("engagements");
        #[cfg(windows)]
        let state_guard = windows_security::ensure_directory_held(&state, true)?;
        #[cfg(not(windows))]
        ensure_directory(&state)?;
        #[cfg(windows)]
        let mut engagements_guard = windows_security::ensure_directory_held(&engagements, true)?;
        #[cfg(not(windows))]
        ensure_directory(&engagements)?;
        #[cfg(not(windows))]
        {
            protect_directory(&state)?;
            protect_directory(&engagements)?;
        }

        let database = engagements.join("index.sqlite");
        #[cfg(windows)]
        let index_guard = windows_security::ensure_file_held(&database)?;
        #[cfg(windows)]
        engagements_guard.push(index_guard);
        #[cfg(windows)]
        for suffix in ["-wal", "-shm", "-journal"] {
            windows_security::protect_existing_file(
                &engagements.join(format!("index.sqlite{suffix}")),
            )?;
        }
        #[cfg(not(windows))]
        if let Ok(metadata) = fs::symlink_metadata(&database)
            && (metadata.file_type().is_symlink() || !metadata.is_file())
        {
            return Err(WorkStoreError::UnsafePath(database));
        }
        let options = SqliteConnectOptions::new()
            .filename(&database)
            .create_if_missing(!cfg!(windows))
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5));
        // WAL initialization needs an exclusive lock that SQLite's busy timeout
        // cannot wait on. Serialize connection setup across local processes.
        let init_lock = server_lease::acquire_init(&home).await?;
        migration::migrate(&options).await?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.foreign_keys(true))
            .await?;
        drop(init_lock);
        #[cfg(not(windows))]
        protect_file(&database)?;
        Ok(Self {
            pool,
            home,
            #[cfg(test)]
            quantum_ack_losses: Arc::new(Mutex::new(VecDeque::new())),
            #[cfg(windows)]
            _path_guards: Arc::new(vec![home_guard, state_guard, engagements_guard]),
        })
    }

    /// The work and its first user turn commit together before any model call.
    /// A retry with the same request ID returns the original work. Reusing the
    /// ID with changed message bytes is rejected.
    pub async fn create_from_first_message(
        &self,
        client_request_id: &str,
        content: &str,
    ) -> Result<Work> {
        validate_request_id(client_request_id)?;
        validate_message(content)?;
        let id = WorkId::new();
        let title = title_from_message(content);
        let created_at = chrono::Utc::now().to_rfc3339();
        let mut transaction = self.pool.begin().await?;
        let inserted = sqlx::query(
            "INSERT INTO works (id, create_request_id, title, state, created_at, owner_nonce) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT(create_request_id) DO NOTHING",
        )
        .bind(id.as_str())
        .bind(client_request_id)
        .bind(&title)
        .bind(WorkState::Provisioning.as_str())
        .bind(&created_at)
        .bind(Uuid::new_v4().to_string())
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            == 1;

        if inserted {
            sqlx::query(
                "INSERT INTO messages (id, work_id, client_request_id, role, content, created_at) \
                 VALUES (?, ?, ?, 'user', ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(id.as_str())
            .bind(client_request_id)
            .bind(content)
            .bind(&created_at)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "INSERT INTO intake_turns (id, work_id, client_request_id, user_content, state, created_at, updated_at) \
                 SELECT id, work_id, client_request_id, content, 'pending', created_at, created_at \
                 FROM messages WHERE work_id = ? AND client_request_id = ?",
            )
            .bind(id.as_str())
            .bind(client_request_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            return Ok(Work {
                id,
                title,
                state: WorkState::Provisioning,
                created_at,
            });
        }

        let row = sqlx::query(
            "SELECT w.id, w.title, w.state, w.created_at, m.content \
             FROM works w JOIN messages m ON m.work_id = w.id \
             AND m.client_request_id = w.create_request_id AND m.role = 'user' \
             WHERE w.create_request_id = ?",
        )
        .bind(client_request_id)
        .fetch_one(&mut *transaction)
        .await?;
        if row.try_get::<String, _>("content")? != content {
            return Err(WorkStoreError::RequestConflict);
        }
        let work = work_from_row(&row)?;
        transaction.commit().await?;
        Ok(work)
    }

    pub async fn get(&self, id: &WorkId) -> Result<Option<Work>> {
        let row = sqlx::query("SELECT id, title, state, created_at FROM works WHERE id = ?")
            .bind(id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(work_from_row).transpose()
    }

    pub async fn list(&self) -> Result<Vec<Work>> {
        let rows = sqlx::query(
            "SELECT id, title, state, created_at FROM works ORDER BY created_at DESC, id DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(work_from_row).collect()
    }

    /// Select a page in the host-owned index; callers set their own page cap.
    pub async fn list_page(&self, offset: u32, limit: u32) -> Result<Vec<Work>> {
        let rows = sqlx::query(
            "SELECT id, title, state, created_at FROM works \
             ORDER BY created_at DESC, id DESC LIMIT ? OFFSET ?",
        )
        .bind(i64::from(limit))
        .bind(i64::from(offset))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(work_from_row).collect()
    }

    /// Change only the display label. Identity and authorization never use it.
    pub async fn rename(&self, id: &WorkId, title: &str) -> Result<Option<Work>> {
        let title = title.trim();
        if title.is_empty()
            || title.chars().count() > MAX_RENAMED_TITLE_CHARS
            || title.chars().any(char::is_control)
        {
            return Err(WorkStoreError::InvalidInput(
                "title must be 1 to 160 characters without control characters",
            ));
        }
        let mut transaction = self.pool.begin().await?;
        let changed = sqlx::query("UPDATE works SET title = ? WHERE id = ?")
            .bind(title)
            .bind(id.as_str())
            .execute(&mut *transaction)
            .await?
            .rows_affected()
            == 1;
        if !changed {
            return Ok(None);
        }
        let row = sqlx::query("SELECT id, title, state, created_at FROM works WHERE id = ?")
            .bind(id.as_str())
            .fetch_one(&mut *transaction)
            .await?;
        let work = work_from_row(&row)?;
        transaction.commit().await?;
        Ok(Some(work))
    }

    pub async fn first_message(&self, id: &WorkId) -> Result<Option<FirstMessage>> {
        let row = sqlx::query(
            "SELECT m.id, m.work_id, m.client_request_id, m.content, m.created_at \
             FROM messages m JOIN works w ON w.id = m.work_id \
             AND w.create_request_id = m.client_request_id AND m.role = 'user' \
             WHERE m.work_id = ?",
        )
        .bind(id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(FirstMessage {
                id: row.try_get("id")?,
                work_id: row.try_get::<String, _>("work_id")?.parse()?,
                client_request_id: row.try_get("client_request_id")?,
                content: row.try_get("content")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .transpose()
    }

    /// Persist an intake user turn before any model invocation. The client ID
    /// binds retries to exact bytes; a model worker must claim it separately.
    pub async fn submit_intake_turn(
        &self,
        work_id: &WorkId,
        client_request_id: &str,
        content: &str,
    ) -> Result<Option<IntakeTurn>> {
        validate_request_id(client_request_id)?;
        validate_message(content)?;
        let mut transaction = self.pool.begin().await?;
        let work_state: Option<String> = sqlx::query_scalar("SELECT state FROM works WHERE id = ?")
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?;
        let Some(work_state) = work_state else {
            return Ok(None);
        };
        if work_state != WorkState::Interviewing.as_str() {
            return Err(WorkStoreError::NeedsAttention);
        }
        let existing = sqlx::query(
            "SELECT sequence, id, work_id, client_request_id, user_content, assistant_content, state, created_at \
             FROM intake_turns WHERE work_id = ? AND client_request_id = ?",
        )
        .bind(work_id.as_str())
        .bind(client_request_id)
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(row) = existing {
            if row.try_get::<String, _>("user_content")? != content {
                return Err(WorkStoreError::RequestConflict);
            }
            return Ok(Some(intake_turn_from_row(&row)?));
        }
        let blocked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state IN ('uncertain', 'blocked')",
        )
        .bind(work_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        if blocked != 0 {
            return Err(WorkStoreError::NeedsAttention);
        }
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO intake_turns (id, work_id, client_request_id, user_content, state, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'pending', ?, ?) ON CONFLICT(work_id, client_request_id) DO NOTHING",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(work_id.as_str())
        .bind(client_request_id)
        .bind(content)
        .bind(&now)
        .bind(&now)
        .execute(&mut *transaction)
        .await?;
        let row = sqlx::query(
            "SELECT sequence, id, work_id, client_request_id, user_content, assistant_content, state, created_at \
             FROM intake_turns WHERE work_id = ? AND client_request_id = ?",
        )
        .bind(work_id.as_str())
        .bind(client_request_id)
        .fetch_one(&mut *transaction)
        .await?;
        if row.try_get::<String, _>("user_content")? != content {
            return Err(WorkStoreError::RequestConflict);
        }
        let turn = intake_turn_from_row(&row)?;
        transaction.commit().await?;
        Ok(Some(turn))
    }

    pub async fn intake_timeline(
        &self,
        work_id: &WorkId,
        after_sequence: i64,
        limit: u32,
    ) -> Result<Option<Vec<IntakeTurn>>> {
        // One escaped 1 MiB turn can occupy almost the entire service frame.
        if after_sequence < 0 || limit != 1 {
            return Err(WorkStoreError::InvalidInput("invalid timeline page"));
        }
        if self.get(work_id).await?.is_none() {
            return Ok(None);
        }
        let rows = sqlx::query(
            "SELECT sequence, id, work_id, client_request_id, user_content, assistant_content, state, created_at \
             FROM intake_turns WHERE work_id = ? AND sequence > ? ORDER BY sequence LIMIT ?",
        )
        .bind(work_id.as_str())
        .bind(after_sequence)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(intake_turn_from_row)
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }

    /// Return an empty composer for known works that have no saved draft.
    pub async fn draft(&self, work_id: &WorkId) -> Result<Option<WorkDraft>> {
        let row = sqlx::query(
            "SELECT COALESCE(d.content, '') AS content, d.request_id, \
             COALESCE(d.revision, 0) AS revision \
             FROM works w LEFT JOIN work_drafts d ON d.work_id = w.id WHERE w.id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(WorkDraft {
                content: row.try_get("content")?,
                request_id: row.try_get("request_id")?,
                revision: row.try_get("revision")?,
            })
        })
        .transpose()
    }

    /// Replace the unsent composer only if its revision is still current.
    /// The optional request ID lets the client retry an interrupted send.
    pub async fn save_draft(
        &self,
        work_id: &WorkId,
        content: &str,
        request_id: Option<&str>,
        expected_revision: i64,
    ) -> Result<DraftSave> {
        if expected_revision < 0 {
            return Err(WorkStoreError::InvalidInput("invalid draft revision"));
        }
        if content.len() > MAX_MESSAGE_BYTES {
            return Err(WorkStoreError::InvalidInput(
                "draft must be at most 1048576 bytes",
            ));
        }
        if let Some(id) = request_id {
            validate_request_id(id)?;
            if content.trim().is_empty() {
                return Err(WorkStoreError::InvalidInput(
                    "blank draft cannot have a request ID",
                ));
            }
        }
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT COALESCE(d.revision, 0) \
             FROM works w LEFT JOIN work_drafts d ON d.work_id = w.id WHERE w.id = ?",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(current) = current else {
            return Ok(DraftSave::Missing);
        };
        if current != expected_revision {
            return Ok(DraftSave::Conflict(current));
        }
        let revision = current
            .checked_add(1)
            .ok_or_else(|| WorkStoreError::InvalidStoredState("draft revision exhausted".into()))?;
        sqlx::query(
            "INSERT INTO work_drafts (work_id, content, request_id, revision) VALUES (?, ?, ?, ?) \
             ON CONFLICT(work_id) DO UPDATE SET content = excluded.content, \
             request_id = excluded.request_id, revision = excluded.revision",
        )
        .bind(work_id.as_str())
        .bind(content)
        .bind(request_id)
        .bind(revision)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(DraftSave::Saved(revision))
    }

    /// Claim one pending turn before invoking the tool-free intake graph.
    /// A claimed turn is never replayed automatically after interruption.
    pub async fn claim_intake_turn(
        &self,
        work_id: &WorkId,
        model_route: &str,
    ) -> Result<Option<IntakeTurn>> {
        if model_route.trim().is_empty() || model_route.len() > 256 {
            return Err(WorkStoreError::InvalidInput("invalid intake model route"));
        }
        let mut transaction = self.pool.begin().await?;
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM works WHERE id = ?")
            .bind(work_id.as_str())
            .fetch_optional(&mut *transaction)
            .await?;
        if state.as_deref() != Some(WorkState::Interviewing.as_str()) {
            return Ok(None);
        }
        let blocked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_turns WHERE work_id = ? AND state IN ('running', 'uncertain', 'blocked')",
        )
        .bind(work_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        if blocked != 0 {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT sequence, id, work_id, client_request_id, user_content, assistant_content, state, created_at \
             FROM intake_turns WHERE work_id = ? AND state = 'pending' ORDER BY sequence LIMIT 1",
        )
        .bind(work_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let turn = intake_turn_from_row(&row)?;
        sqlx::query(
            "INSERT OR IGNORE INTO intake_conversations \
             (work_id, conversation_id, graph_id, workflow_revision, initial_model_route, created_at) \
             VALUES (?, ?, 'decepticon_intake', 'intake-v1', ?, ?)",
        )
        .bind(work_id.as_str())
        .bind(Uuid::new_v4().to_string())
        .bind(model_route)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&mut *transaction)
        .await?;
        let binding = sqlx::query(
            "SELECT graph_id, workflow_revision FROM intake_conversations WHERE work_id = ?",
        )
        .bind(work_id.as_str())
        .fetch_one(&mut *transaction)
        .await?;
        if binding.try_get::<String, _>("graph_id")? != "decepticon_intake"
            || binding.try_get::<String, _>("workflow_revision")? != "intake-v1"
        {
            return Err(WorkStoreError::InvalidStoredState(
                "intake purpose or workflow changed".into(),
            ));
        }
        let changed = sqlx::query(
            "UPDATE intake_turns SET state = 'running', model_route = ?, updated_at = ? \
             WHERE id = ? AND work_id = ? AND state = 'pending'",
        )
        .bind(model_route)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&turn.id)
        .bind(work_id.as_str())
        .execute(&mut *transaction)
        .await?
        .rows_affected();
        if changed != 1 {
            return Ok(None);
        }
        transaction.commit().await?;
        Ok(Some(IntakeTurn {
            state: "running".into(),
            ..turn
        }))
    }

    pub async fn complete_intake_turn(&self, turn: &IntakeTurn, reply: &str) -> Result<()> {
        validate_message(reply)?;
        let changed = sqlx::query(
            "UPDATE intake_turns SET assistant_content = ?, state = 'completed', updated_at = ? \
             WHERE id = ? AND work_id = ? AND state = 'running' AND assistant_content IS NULL",
        )
        .bind(reply)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&turn.id)
        .bind(turn.work_id.as_str())
        .execute(&self.pool)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(WorkStoreError::InvalidStoredState(
                "intake turn was not claimable".into(),
            ));
        }
        Ok(())
    }

    pub async fn mark_interrupted_intake(&self) -> Result<()> {
        sqlx::query(
            "UPDATE intake_turns SET state = 'uncertain', updated_at = ? WHERE state = 'running'",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn fail_intake_turn(&self, turn: &IntakeTurn) -> Result<()> {
        sqlx::query(
            "UPDATE intake_turns SET state = 'uncertain', updated_at = ? WHERE id = ? AND work_id = ? AND state = 'running'",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&turn.id)
        .bind(turn.work_id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Queue failed turns again after the operator replaces the model
    /// connection. Intake has no tools, so asking again has no side effects.
    pub async fn retry_uncertain_intake(&self) -> Result<()> {
        sqlx::query(
            "UPDATE intake_turns SET state = 'pending', updated_at = ? WHERE state = 'uncertain' \
             AND work_id IN (SELECT id FROM works WHERE state = 'interviewing')",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn block_intake_turn(&self, turn: &IntakeTurn) -> Result<()> {
        sqlx::query(
            "UPDATE intake_turns SET state = 'blocked', updated_at = ? WHERE id = ? AND work_id = ? AND state = 'running'",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&turn.id)
        .bind(turn.work_id.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn pending_intake_works(&self) -> Result<Vec<WorkId>> {
        let rows = sqlx::query(
            "SELECT DISTINCT t.work_id FROM intake_turns t JOIN works w ON w.id = t.work_id \
             WHERE t.state = 'pending' AND w.state = 'interviewing' \
             AND NOT EXISTS (SELECT 1 FROM intake_turns x WHERE x.work_id = t.work_id \
                 AND x.state IN ('running', 'uncertain', 'blocked'))",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("work_id")?.parse())
            .collect()
    }

    /// Return a complete bounded transcript; never silently truncate scope.
    pub async fn intake_context(&self, turn: &IntakeTurn) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "SELECT user_content, assistant_content, state FROM intake_turns \
             WHERE work_id = ? AND sequence <= ? ORDER BY sequence LIMIT 65",
        )
        .bind(turn.work_id.as_str())
        .bind(turn.sequence)
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() || rows.len() > 64 {
            return Err(WorkStoreError::InvalidStoredState(
                "intake context exceeds 64 turns".into(),
            ));
        }
        let mut messages = Vec::new();
        let mut bytes = 0usize;
        for (index, row) in rows.iter().enumerate() {
            let user: String = row.try_get("user_content")?;
            let assistant: Option<String> = row.try_get("assistant_content")?;
            let state: String = row.try_get("state")?;
            if index + 1 != rows.len() && (state != "completed" || assistant.is_none()) {
                return Err(WorkStoreError::InvalidStoredState(
                    "prior intake turn is incomplete".into(),
                ));
            }
            bytes += user.len() + assistant.as_ref().map_or(0, String::len);
            if bytes > 2 * 1_048_576 {
                return Err(WorkStoreError::InvalidStoredState(
                    "intake context exceeds 2 MiB".into(),
                ));
            }
            messages.push(("user".into(), user));
            if let Some(assistant) = assistant {
                messages.push(("assistant".into(), assistant));
            }
        }
        Ok(messages)
    }

    /// Return paths for a registered work. Neither path is created or mounted
    /// here; the admission service must validate both before use.
    pub async fn paths(&self, id: &WorkId) -> Result<Option<WorkPaths>> {
        if self.get(id).await?.is_none() {
            return Ok(None);
        }
        Ok(Some(WorkPaths {
            workspace: self.home.join("workspace").join(id.as_str()),
            trusted_state: self
                .home
                .join("state")
                .join("engagements")
                .join(id.as_str()),
        }))
    }
}

fn work_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Work> {
    Ok(Work {
        id: row.try_get::<String, _>("id")?.parse()?,
        title: row.try_get("title")?,
        state: WorkState::parse(&row.try_get::<String, _>("state")?)?,
        created_at: row.try_get("created_at")?,
    })
}

fn intake_turn_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<IntakeTurn> {
    Ok(IntakeTurn {
        sequence: row.try_get("sequence")?,
        id: row.try_get("id")?,
        work_id: row.try_get::<String, _>("work_id")?.parse()?,
        client_request_id: row.try_get("client_request_id")?,
        user_content: row.try_get("user_content")?,
        assistant_content: row.try_get("assistant_content")?,
        state: row.try_get("state")?,
        created_at: row.try_get("created_at")?,
    })
}

fn validate_request_id(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > MAX_REQUEST_ID_BYTES {
        return Err(WorkStoreError::InvalidInput(
            "request ID must be 1 to 128 bytes",
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(WorkStoreError::InvalidInput(
            "request ID contains a control character",
        ));
    }
    Ok(())
}

fn validate_message(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > MAX_MESSAGE_BYTES {
        return Err(WorkStoreError::InvalidInput(
            "first message must be 1 to 1048576 bytes",
        ));
    }
    Ok(())
}

fn title_from_message(value: &str) -> String {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    normalized.chars().take(MAX_TITLE_CHARS).collect()
}

#[cfg(not(windows))]
fn ensure_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(WorkStoreError::UnsafePath(path.to_path_buf())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path)?;
            let metadata = fs::symlink_metadata(path)?;
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                Ok(())
            } else {
                Err(WorkStoreError::UnsafePath(path.to_path_buf()))
            }
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
fn protect_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn protect_directory(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn protect_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn protect_file(_path: &Path) -> Result<()> {
    Ok(())
}
