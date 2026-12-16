//! Host-owned engagement identity and first-message persistence.
//!
//! The index is outside every sandbox-mounted workspace. This module does not
//! approve scope, admit execution, or create a sandbox.

#[cfg(windows)]
use std::sync::Arc;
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

mod admission;
mod artifact_revision;
mod browser_frame;
mod checkpoint;
pub(crate) mod evidence;
mod instruments;
mod migration;
mod observed_run;
mod provisioning;
mod roe;
mod run_event;
mod run_input;
mod run_intent;
mod server_lease;
#[cfg(windows)]
mod windows_security;

pub use admission::{WorkAdmissionSnapshot, WorkSandboxIdentity, WorkWindowObservation};
pub use artifact_revision::FindingDetail;
pub use browser_frame::BrowserFrameDetail;
pub use checkpoint::WorkCheckpoint;
pub use evidence::EvidenceDetail;
pub use instruments::InstrumentSelection;
pub use roe::{RoeApproval, RoeCandidate, ScopeDraft};
pub use run_event::{
    SpecialistPhase, WorkRunEvent, WorkRunEventData, WorkRunHistoryEntry, WorkRunSnapshot,
};
pub use run_intent::{ClaimedWorkRun, WorkRunIntent, WorkRunIntentState};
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
    NeedsAttention,
    ServerAlreadyRunning,
    Checkpoint(String),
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
                write!(f, "atomic no-replace directory publication is unavailable")
            }
            Self::NeedsAttention => write!(f, "work path conflict requires operator attention"),
            Self::ServerAlreadyRunning => write!(f, "work service already runs for this home"),
            Self::Checkpoint(reason) => write!(f, "work checkpoint error: {reason}"),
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
    NeedsAttention,
}

impl WorkState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Provisioning => "provisioning",
            Self::Interviewing => "interviewing",
            Self::NeedsAttention => "needs_attention",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "provisioning" => Ok(Self::Provisioning),
            "interviewing" => Ok(Self::Interviewing),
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
    #[cfg(windows)]
    _path_guards: Arc<Vec<Vec<fs::File>>>,
}

impl WorkStore {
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
        migration::migrate(&options).await?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.foreign_keys(true))
            .await?;
        #[cfg(not(windows))]
        protect_file(&database)?;
        Ok(Self {
            pool,
            home,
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
        let approved: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM roe_approvals WHERE work_id = ?")
                .bind(work_id.as_str())
                .fetch_one(&mut *transaction)
                .await?;
        if approved != 0 {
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
        // A single 1 MiB turn may expand to almost 6 MiB as escaped JSON.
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

    /// Claim exactly one pending turn. The claim is durable before any model call;
    /// an interrupted call stays uncertain and is never replayed automatically.
    pub async fn claim_intake_turn(
        &self,
        work_id: &WorkId,
        model_route: &str,
    ) -> Result<Option<IntakeTurn>> {
        let mut transaction = self.pool.begin().await?;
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
        let conversation_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT OR IGNORE INTO intake_conversations \
             (work_id, conversation_id, graph_id, workflow_revision, initial_model_route, created_at) \
             VALUES (?, ?, 'decepticon_intake', 'intake-v1', ?, ?)",
        )
        .bind(work_id.as_str())
        .bind(&conversation_id)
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
        let graph_id: String = binding.try_get("graph_id")?;
        let revision: String = binding.try_get("workflow_revision")?;
        if graph_id != "decepticon_intake" || revision != "intake-v1" {
            return Err(WorkStoreError::InvalidStoredState(
                "intake purpose or workflow changed".into(),
            ));
        }
        sqlx::query("UPDATE intake_turns SET state = 'running', model_route = ?, updated_at = ? WHERE id = ?")
            .bind(model_route)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(&turn.id)
            .execute(&mut *transaction)
            .await?;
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
        sqlx::query("UPDATE intake_turns SET state = 'uncertain', updated_at = ? WHERE id = ? AND state = 'running'")
            .bind(chrono::Utc::now().to_rfc3339()).bind(&turn.id).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn block_intake_turn(&self, turn: &IntakeTurn) -> Result<()> {
        sqlx::query("UPDATE intake_turns SET state = 'blocked', updated_at = ? WHERE id = ? AND state = 'running'")
            .bind(chrono::Utc::now().to_rfc3339()).bind(&turn.id).execute(&self.pool).await?;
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

    /// Full bounded context. Scope facts are never silently truncated.
    pub async fn intake_context(&self, turn: &IntakeTurn) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "SELECT user_content, assistant_content, state FROM intake_turns \
             WHERE work_id = ? AND sequence <= ? ORDER BY sequence LIMIT 65",
        )
        .bind(turn.work_id.as_str())
        .bind(turn.sequence)
        .fetch_all(&self.pool)
        .await?;
        if rows.len() > 64 || rows.is_empty() {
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
        Ok(Some(self.paths_for(id)))
    }

    fn paths_for(&self, id: &WorkId) -> WorkPaths {
        WorkPaths {
            workspace: self.home.join("workspace").join(id.as_str()),
            trusted_state: self
                .home
                .join("state")
                .join("engagements")
                .join(id.as_str()),
        }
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
                sync_parent(path)?;
                Ok(())
            } else {
                Err(WorkStoreError::UnsafePath(path.to_path_buf()))
            }
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn sync_parent(_path: &Path) -> Result<()> {
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn intake_turns_are_durable_and_request_id_is_content_bound() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("create-1", "Assess example.com")
            .await
            .unwrap();
        store.provision(&work.id).await.unwrap().unwrap();
        let initial = store
            .intake_timeline(&work.id, 0, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].user_content, "Assess example.com");
        assert_eq!(initial[0].state, "pending");
        let second = store
            .submit_intake_turn(&work.id, "turn-2", "Exclude staging.example.com")
            .await
            .unwrap()
            .unwrap();
        let retry = store
            .submit_intake_turn(&work.id, "turn-2", "Exclude staging.example.com")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second, retry);
        assert!(matches!(
            store
                .submit_intake_turn(&work.id, "turn-2", "Include staging.example.com")
                .await,
            Err(WorkStoreError::RequestConflict)
        ));
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        let timeline = reopened
            .intake_timeline(&work.id, 0, 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(timeline, initial);
        assert_eq!(
            reopened
                .intake_timeline(&work.id, initial[0].sequence, 1)
                .await
                .unwrap()
                .unwrap(),
            vec![second]
        );
    }

    #[tokio::test]
    async fn first_message_is_atomic_and_idempotent_across_reopen() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let first = store
            .create_from_first_message("desktop-1", "  Test  example.com  ")
            .await
            .unwrap();
        assert_eq!(first.state, WorkState::Provisioning);
        assert_eq!(first.title, "Test example.com");
        assert_eq!(store.list().await.unwrap(), vec![first.clone()]);
        let message = store.first_message(&first.id).await.unwrap().unwrap();
        assert_eq!(message.content, "  Test  example.com  ");

        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        let retry = reopened
            .create_from_first_message("desktop-1", "  Test  example.com  ")
            .await
            .unwrap();
        assert_eq!(retry, first);
        assert_eq!(reopened.list().await.unwrap().len(), 1);
        assert_eq!(
            reopened.first_message(&first.id).await.unwrap(),
            Some(message)
        );
    }

    #[tokio::test]
    async fn request_id_cannot_be_reused_with_different_message() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        store
            .create_from_first_message("desktop-1", "alpha")
            .await
            .unwrap();
        let error = store
            .create_from_first_message("desktop-1", "beta")
            .await
            .unwrap_err();
        assert!(matches!(error, WorkStoreError::RequestConflict));
        assert_eq!(store.list().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn concurrent_clients_create_one_work_for_one_request() {
        let home = tempfile::tempdir().unwrap();
        let desktop = WorkStore::open(home.path()).await.unwrap();
        let terminal = WorkStore::open(home.path()).await.unwrap();
        let (left, right) = tokio::join!(
            desktop.create_from_first_message("shared-request", "example.com"),
            terminal.create_from_first_message("shared-request", "example.com"),
        );
        assert_eq!(left.unwrap(), right.unwrap());
        assert_eq!(desktop.list().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn rename_changes_only_the_display_label() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("one", "example.com")
            .await
            .unwrap();
        let paths = store.paths(&work.id).await.unwrap();
        let renamed = store
            .rename(&work.id, "  Acme review  ")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.id, work.id);
        assert_eq!(renamed.title, "Acme review");
        assert_eq!(renamed.state, WorkState::Provisioning);
        assert_eq!(store.paths(&work.id).await.unwrap(), paths);
        assert_eq!(
            store
                .first_message(&work.id)
                .await
                .unwrap()
                .unwrap()
                .content,
            "example.com"
        );
        assert!(matches!(
            store.rename(&work.id, "\n").await,
            Err(WorkStoreError::InvalidInput(_))
        ));
        assert!(
            store
                .rename(&WorkId::new(), "Unknown")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn invalid_input_writes_no_work() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        for (request, message) in [("", "hello"), ("line\nbreak", "hello"), ("good", " \n ")] {
            assert!(matches!(
                store.create_from_first_message(request, message).await,
                Err(WorkStoreError::InvalidInput(_))
            ));
        }
        assert!(store.list().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn host_state_is_separate_from_mountable_workspace() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("one", "example.com")
            .await
            .unwrap();
        let paths = store.paths(&work.id).await.unwrap().unwrap();
        let canonical_home = home.path().canonicalize().unwrap();
        assert_eq!(
            paths.workspace,
            canonical_home.join("workspace").join(work.id.as_str())
        );
        assert_eq!(
            paths.trusted_state,
            canonical_home
                .join("state/engagements")
                .join(work.id.as_str())
        );
        assert!(!paths.trusted_state.starts_with(&paths.workspace));
        assert!(!paths.workspace.starts_with(&paths.trusted_state));
        assert!(!paths.trusted_state.exists());
        assert!(!paths.workspace.exists());
        assert!(home.path().join("state/engagements/index.sqlite").exists());
        assert!(store.paths(&WorkId::new()).await.unwrap().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlinked_trusted_state_root() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), home.path().join("state")).unwrap();
        assert!(matches!(
            WorkStore::open(home.path()).await,
            Err(WorkStoreError::UnsafePath(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlinked_index_file() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::create_dir_all(home.path().join("state/engagements")).unwrap();
        symlink(
            outside.path(),
            home.path().join("state/engagements/index.sqlite"),
        )
        .unwrap();
        assert!(matches!(
            WorkStore::open(home.path()).await,
            Err(WorkStoreError::UnsafePath(_))
        ));
    }

    #[tokio::test]
    async fn migrates_v0_work_and_first_message_without_breaking_foreign_key() {
        let home = tempfile::tempdir().unwrap();
        let db_parent = home.path().join("state/engagements");
        fs::create_dir_all(&db_parent).unwrap();
        let db = db_parent.join("index.sqlite");
        let options = SqliteConnectOptions::new()
            .filename(&db)
            .create_if_missing(true)
            .foreign_keys(true);
        let old = SqlitePool::connect_with(options).await.unwrap();
        sqlx::query(
            "CREATE TABLE works (id TEXT PRIMARY KEY NOT NULL, create_request_id TEXT NOT NULL UNIQUE, \
             title TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN ('provisioning', 'interviewing')), \
             created_at TEXT NOT NULL)",
        )
        .execute(&old)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE messages (id TEXT PRIMARY KEY NOT NULL, work_id TEXT NOT NULL REFERENCES works(id), \
             client_request_id TEXT NOT NULL, role TEXT NOT NULL CHECK (role = 'user'), \
             content TEXT NOT NULL, created_at TEXT NOT NULL, UNIQUE(work_id, client_request_id))",
        )
        .execute(&old)
        .await
        .unwrap();
        let id = WorkId::new();
        sqlx::query("INSERT INTO works VALUES (?, 'desktop-v0', 'Old work', 'provisioning', '2026-12-15T00:00:00Z')")
            .bind(id.as_str())
            .execute(&old)
            .await
            .unwrap();
        sqlx::query("INSERT INTO messages VALUES ('first-v0', ?, 'desktop-v0', 'user', 'example.com', '2026-12-15T00:00:00Z')")
            .bind(id.as_str())
            .execute(&old)
            .await
            .unwrap();
        let old_interviewing = WorkId::new();
        sqlx::query("INSERT INTO works VALUES (?, 'interview-v0', 'Unverified paths', 'interviewing', '2026-12-15T00:00:01Z')")
            .bind(old_interviewing.as_str())
            .execute(&old)
            .await
            .unwrap();
        sqlx::query("INSERT INTO messages VALUES ('second-v0', ?, 'interview-v0', 'user', 'another.example', '2026-12-15T00:00:01Z')")
            .bind(old_interviewing.as_str())
            .execute(&old)
            .await
            .unwrap();
        old.close().await;

        let store = WorkStore::open(home.path()).await.unwrap();
        assert_eq!(
            store.get(&id).await.unwrap().unwrap().state,
            WorkState::Provisioning
        );
        assert_eq!(
            store.first_message(&id).await.unwrap().unwrap().content,
            "example.com"
        );
        assert_eq!(
            store.get(&old_interviewing).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );
        assert_eq!(
            store
                .first_message(&old_interviewing)
                .await
                .unwrap()
                .unwrap()
                .content,
            "another.example"
        );
        assert_eq!(
            store
                .create_from_first_message("desktop-v0", "example.com")
                .await
                .unwrap()
                .id,
            id
        );
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(version, 14);
        assert_eq!(
            store.intake_timeline(&id, 0, 1).await.unwrap().unwrap()[0].user_content,
            "example.com"
        );
        assert_eq!(
            store
                .intake_timeline(&old_interviewing, 0, 1)
                .await
                .unwrap()
                .unwrap()[0]
                .user_content,
            "another.example"
        );
        assert!(
            sqlx::query("PRAGMA foreign_key_check")
                .fetch_optional(&store.pool)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn concurrent_open_serializes_initial_schema_creation() {
        let home = tempfile::tempdir().unwrap();
        let (left, right) =
            tokio::join!(WorkStore::open(home.path()), WorkStore::open(home.path()),);
        let left = left.unwrap();
        let right = right.unwrap();
        let first = left
            .create_from_first_message("one", "example.com")
            .await
            .unwrap();
        assert_eq!(right.get(&first.id).await.unwrap().unwrap(), first);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn provision_publishes_private_separate_paths_then_survives_reopen() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let workspace_root = home.path().join("workspace");
        fs::create_dir(&workspace_root).unwrap();
        fs::set_permissions(&workspace_root, fs::Permissions::from_mode(0o755)).unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("one", "example.com")
            .await
            .unwrap();
        let ready = store.provision(&work.id).await.unwrap().unwrap();
        assert_eq!(ready.state, WorkState::Interviewing);
        let paths = store.paths(&work.id).await.unwrap().unwrap();
        assert_eq!(
            fs::metadata(&workspace_root).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            fs::metadata(&paths.workspace).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&paths.trusted_state)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert!(!paths.trusted_state.starts_with(&paths.workspace));
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        assert_eq!(
            reopened.provision(&work.id).await.unwrap().unwrap().state,
            WorkState::Interviewing
        );
        assert_eq!(
            reopened
                .first_message(&work.id)
                .await
                .unwrap()
                .unwrap()
                .content,
            "example.com"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn interrupted_after_first_path_resumes_same_work() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("one", "example.com")
            .await
            .unwrap();
        let paths = store.paths(&work.id).await.unwrap().unwrap();
        let nonce: String = sqlx::query_scalar("SELECT owner_nonce FROM works WHERE id = ?")
            .bind(work.id.as_str())
            .fetch_one(&store.pool)
            .await
            .unwrap();
        provisioning::publish_first_path_for_test(&paths, &work.id, &nonce).unwrap();
        assert!(paths.workspace.exists());
        assert!(!paths.trusted_state.exists());
        assert_eq!(
            store.get(&work.id).await.unwrap().unwrap().state,
            WorkState::Provisioning
        );
        drop(store);
        let reopened = WorkStore::open(home.path()).await.unwrap();
        assert_eq!(
            reopened.provision(&work.id).await.unwrap().unwrap().state,
            WorkState::Interviewing
        );
        assert!(paths.trusted_state.exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn preexisting_empty_final_path_is_never_replaced() {
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("one", "example.com")
            .await
            .unwrap();
        let paths = store.paths(&work.id).await.unwrap().unwrap();
        fs::create_dir_all(&paths.workspace).unwrap();
        assert!(matches!(
            store.provision(&work.id).await,
            Err(WorkStoreError::UnsafePath(_))
        ));
        assert!(paths.workspace.is_dir());
        assert!(fs::read_dir(&paths.workspace).unwrap().next().is_none());
        assert_eq!(
            store.get(&work.id).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );
        assert!(!paths.trusted_state.exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn symlinked_final_path_is_never_adopted() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();
        let work = store
            .create_from_first_message("one", "example.com")
            .await
            .unwrap();
        let paths = store.paths(&work.id).await.unwrap().unwrap();
        fs::create_dir_all(paths.workspace.parent().unwrap()).unwrap();
        symlink(outside.path(), &paths.workspace).unwrap();
        assert!(matches!(
            store.provision(&work.id).await,
            Err(WorkStoreError::UnsafePath(_))
        ));
        assert!(outside.path().is_dir());
        assert_eq!(
            store.get(&work.id).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn tampered_directory_or_marker_permissions_require_attention() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let store = WorkStore::open(home.path()).await.unwrap();

        let directory_work = store
            .create_from_first_message("directory", "example.com")
            .await
            .unwrap();
        store.provision(&directory_work.id).await.unwrap();
        let directory_path = store.paths(&directory_work.id).await.unwrap().unwrap();
        fs::set_permissions(&directory_path.workspace, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(
            store.provision(&directory_work.id).await,
            Err(WorkStoreError::UnsafePath(_))
        ));
        assert_eq!(
            store.get(&directory_work.id).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );

        let marker_work = store
            .create_from_first_message("marker", "another.example")
            .await
            .unwrap();
        store.provision(&marker_work.id).await.unwrap();
        let marker_path = store
            .paths(&marker_work.id)
            .await
            .unwrap()
            .unwrap()
            .workspace
            .join(".decepticon-work.json");
        fs::set_permissions(&marker_path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(matches!(
            store.provision(&marker_work.id).await,
            Err(WorkStoreError::UnsafePath(_))
        ));
        assert_eq!(
            store.get(&marker_work.id).await.unwrap().unwrap().state,
            WorkState::NeedsAttention
        );
    }
}
