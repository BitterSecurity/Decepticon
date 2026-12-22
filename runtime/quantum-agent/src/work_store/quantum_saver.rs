use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use quantum_agent_checkpoint::{
    base::{
        BaseCheckpointSaver, Checkpoint, CheckpointConfig, CheckpointTuple, PruneStrategy, Saver,
        checkpoint_metadata,
    },
    indexmap::IndexMap,
    serde::Typed,
    value::{BoxFut, Error as SaverError},
};
use quantum_agent_checkpoint_sqlite::SqliteSaver;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use sqlx::Row;
use tokio::sync::Notify;

use super::{
    DispatchedAttempt, QuantumAttemptOperation, QuantumRun, QuantumRunError, QuantumRunState,
    Result, WorkStore, WorkStoreError, server_lease,
};

const MAX_NAMESPACE_BYTES: usize = 512;
const MAX_ID_BYTES: usize = 512;
const MAX_TASK_PATH_BYTES: usize = 4096;
const MAX_STRUCTURED_BYTES: usize = 64 * 1024;
const MAX_TYPED_VALUE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_VALUE_BYTES: usize = 64 * 1024 * 1024;
const MAX_WRITES: usize = 4096;
const MAX_OUTPUTS: usize = 1024;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct RawAddress {
    pub(super) namespace: String,
    pub(super) checkpoint_id: String,
}

impl RawAddress {
    fn new(namespace: &str, checkpoint_id: &str) -> std::result::Result<Self, SaverError> {
        validate_component(namespace, MAX_NAMESPACE_BYTES, true, "checkpoint namespace")?;
        validate_component(checkpoint_id, MAX_ID_BYTES, false, "checkpoint ID")?;
        Ok(Self {
            namespace: namespace.to_owned(),
            checkpoint_id: checkpoint_id.to_owned(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Open,
    Closing,
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OutputState {
    ProvisionalWrites,
    PendingPut,
    Committed,
    Poisoned,
}

struct ScopeState {
    phase: Phase,
    in_flight: usize,
    mutation_poisoned: bool,
    outputs: BTreeMap<RawAddress, OutputState>,
    latest_outputs: BTreeMap<String, RawAddress>,
}

impl Default for ScopeState {
    fn default() -> Self {
        Self {
            phase: Phase::Open,
            in_flight: 0,
            mutation_poisoned: false,
            outputs: BTreeMap::new(),
            latest_outputs: BTreeMap::new(),
        }
    }
}

pub(super) struct ProxyCore {
    raw: Saver,
    pub(super) thread_id: String,
    pub(super) run_id: String,
    pub(super) attempt_id: String,
    pub(super) graph_id: String,
    pub(super) graph_revision_sha256: String,
    selected: BTreeSet<RawAddress>,
    dependencies: BTreeSet<RawAddress>,
    state: Mutex<ScopeState>,
    changed: Notify,
}

struct ScopedSaverProxy {
    core: Arc<ProxyCore>,
}

/// A protected official saver bound to one exact run revision, but not yet runnable.
pub struct PreparedQuantumSaver {
    store: WorkStore,
    run: QuantumRun,
    raw: Saver,
    #[cfg(windows)]
    _path_guards: Vec<fs::File>,
}

/// The only runnable saver capability. It is deliberately not cloneable.
pub struct ActiveQuantumSaver {
    store: WorkStore,
    run: QuantumRun,
    operation: QuantumAttemptOperation,
    saver: Saver,
    #[cfg(test)]
    proxy: Arc<ScopedSaverProxy>,
    core: Arc<ProxyCore>,
    #[cfg(windows)]
    _path_guards: Vec<fs::File>,
}

pub(super) struct ClosedQuantumSaver {
    pub(super) _store: WorkStore,
    pub(super) _run: QuantumRun,
    pub(super) _operation: QuantumAttemptOperation,
    pub(super) _core: Arc<ProxyCore>,
    #[cfg(windows)]
    pub(super) _path_guards: Vec<fs::File>,
}

impl PreparedQuantumSaver {
    /// Activation succeeds only after the exact attempt has durably entered `dispatched`.
    pub async fn activate(
        self,
        dispatch: &DispatchedAttempt,
    ) -> std::result::Result<ActiveQuantumSaver, QuantumRunError> {
        if dispatch.run_id() != &self.run.id || dispatch.revision() != self.run.revision + 2 {
            return Err(QuantumRunError::StaleCapability);
        }
        let row = sqlx::query(
            "SELECT r.state AS run_state, r.active_attempt_id, r.revision, \
             a.operation, a.state AS attempt_state \
             FROM quantum_runs r \
             JOIN quantum_run_attempts a ON a.run_id = r.id AND a.id = r.active_attempt_id \
             WHERE r.id = ? AND a.id = ?",
        )
        .bind(self.run.id.to_string())
        .bind(dispatch.attempt_id().to_string())
        .fetch_optional(&self.store.pool)
        .await?
        .ok_or(QuantumRunError::StaleCapability)?;
        if row.try_get::<String, _>("run_state")? != "running"
            || row.try_get::<String, _>("attempt_state")? != "dispatched"
            || row.try_get::<String, _>("active_attempt_id")? != dispatch.attempt_id().to_string()
            || u64::try_from(row.try_get::<i64, _>("revision")?)
                .map_err(|_| QuantumRunError::StaleCapability)?
                != dispatch.revision()
        {
            return Err(QuantumRunError::StaleCapability);
        }
        let operation = match row.try_get::<String, _>("operation")?.as_str() {
            "start" => QuantumAttemptOperation::Start,
            "retry" => QuantumAttemptOperation::Retry,
            // Resume is activated by a VerifiedResumeCheckpoint in the next ordered slice.
            "resume" => return Err(QuantumRunError::CheckpointConflict),
            _ => {
                return Err(QuantumRunError::Store(WorkStoreError::InvalidStoredState(
                    "invalid active quantum saver operation".into(),
                )));
            }
        };
        let core = Arc::new(ProxyCore {
            raw: self.raw,
            thread_id: self.run.checkpoint_thread_id.clone(),
            run_id: self.run.id.to_string(),
            attempt_id: dispatch.attempt_id().to_string(),
            graph_id: self.run.graph.graph_id().to_owned(),
            graph_revision_sha256: self.run.graph.revision_sha256().as_str().to_owned(),
            selected: BTreeSet::new(),
            dependencies: BTreeSet::new(),
            state: Mutex::new(ScopeState::default()),
            changed: Notify::new(),
        });
        let proxy = Arc::new(ScopedSaverProxy { core: core.clone() });
        let saver = Saver::from_base(proxy.clone());
        Ok(ActiveQuantumSaver {
            store: self.store,
            run: self.run,
            operation,
            saver,
            #[cfg(test)]
            proxy,
            core,
            #[cfg(windows)]
            _path_guards: self._path_guards,
        })
    }
}

impl ActiveQuantumSaver {
    /// Unit 8 may borrow this handle only for its single graph invocation.
    pub(crate) fn saver(&self) -> &Saver {
        &self.saver
    }

    #[cfg(test)]
    pub(super) fn unpolled_put_for_test(
        &self,
        config: CheckpointConfig,
        checkpoint: Checkpoint,
    ) -> BoxFut<std::result::Result<CheckpointConfig, SaverError>> {
        self.proxy
            .put(config, checkpoint, json!({}), IndexMap::new())
    }

    pub(super) async fn close_for_attestation(
        self,
    ) -> std::result::Result<ClosedQuantumSaver, WorkStoreError> {
        {
            let mut state = self.core.state.lock().unwrap();
            if state.phase != Phase::Open {
                return Err(WorkStoreError::InvalidStoredState(
                    "quantum saver is already closing".into(),
                ));
            }
            state.phase = Phase::Closing;
        }
        self.core.changed.notify_waiters();
        loop {
            let notified = self.core.changed.notified();
            if self.core.state.lock().unwrap().in_flight == 0 {
                break;
            }
            notified.await;
        }
        let mut state = self.core.state.lock().unwrap();
        let invalid_output = state
            .outputs
            .values()
            .any(|output| *output != OutputState::Committed);
        state.phase = Phase::Closed;
        if state.mutation_poisoned || invalid_output {
            return Err(WorkStoreError::InvalidStoredState(
                "quantum saver did not reach a quiescent committed state".into(),
            ));
        }
        drop(state);
        Ok(ClosedQuantumSaver {
            _store: self.store,
            _run: self.run,
            _operation: self.operation,
            _core: self.core,
            #[cfg(windows)]
            _path_guards: self._path_guards,
        })
    }
}

impl WorkStore {
    /// Open the official SQLite saver on the existing protected WorkStore database.
    pub async fn prepare_quantum_saver(
        &self,
        expected: &QuantumRun,
    ) -> std::result::Result<PreparedQuantumSaver, QuantumRunError> {
        let current = self
            .quantum_run(&expected.id)
            .await?
            .ok_or(QuantumRunError::MissingRun)?;
        if current != *expected || current.active_attempt_id.is_some() {
            return Err(QuantumRunError::StaleRevision);
        }
        if !matches!(
            current.state,
            QuantumRunState::Ready | QuantumRunState::Retryable | QuantumRunState::Paused
        ) {
            return Err(QuantumRunError::InvalidOperation);
        }
        let _init_lock = server_lease::acquire_init(&self.home).await?;
        let database = self.home.join("state/engagements/index.sqlite");
        #[cfg(windows)]
        let path_guards = verify_windows_saver_paths(&database)?;
        #[cfg(not(windows))]
        secure_unix_saver_paths(&database)?;
        let connection = open_saver_connection(&database)?;
        let raw = SqliteSaver::from_conn(connection).map_err(|error| {
            QuantumRunError::Store(WorkStoreError::InvalidStoredState(format!(
                "official quantum saver setup failed: {error}"
            )))
        })?;
        #[cfg(not(windows))]
        secure_unix_saver_paths(&database)?;
        Ok(PreparedQuantumSaver {
            store: self.clone(),
            run: current,
            raw: Saver::new(raw),
            #[cfg(windows)]
            _path_guards: path_guards,
        })
    }
}

fn open_saver_connection(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(database_open_error)?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(database_open_error)?;
    connection
        .pragma_update(None, "foreign_keys", true)
        .map_err(database_open_error)?;
    let journal: String = connection
        .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
        .map_err(database_open_error)?;
    if !journal.eq_ignore_ascii_case("wal") {
        return Err(WorkStoreError::InvalidStoredState(
            "quantum saver did not enter WAL mode".into(),
        ));
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(database_open_error)?;
    Ok(connection)
}

fn database_open_error(error: rusqlite::Error) -> WorkStoreError {
    WorkStoreError::InvalidStoredState(format!("quantum saver database open failed: {error}"))
}

#[cfg(unix)]
fn secure_unix_saver_paths(database: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let parent = database
        .parent()
        .ok_or_else(|| WorkStoreError::UnsafePath(database.to_path_buf()))?;
    let parent_metadata = fs::symlink_metadata(parent)?;
    if parent_metadata.file_type().is_symlink()
        || !parent_metadata.is_dir()
        || parent_metadata.permissions().mode() & 0o777 != 0o700
    {
        return Err(WorkStoreError::UnsafePath(parent.to_path_buf()));
    }
    for path in saver_files(database) {
        match fs::symlink_metadata(&path) {
            Ok(metadata)
                if !metadata.file_type().is_symlink()
                    && metadata.is_file()
                    && metadata.nlink() == 1 =>
            {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                let verified = fs::symlink_metadata(&path)?;
                if verified.file_type().is_symlink()
                    || !verified.is_file()
                    || verified.nlink() != 1
                    || verified.permissions().mode() & 0o777 != 0o600
                {
                    return Err(WorkStoreError::UnsafePath(path));
                }
            }
            Ok(_) => return Err(WorkStoreError::UnsafePath(path)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && path != database => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn secure_unix_saver_paths(_database: &Path) -> Result<()> {
    Ok(())
}

fn saver_files(database: &Path) -> impl Iterator<Item = PathBuf> {
    std::iter::once(database.to_path_buf()).chain(
        ["-wal", "-shm", "-journal"]
            .into_iter()
            .map(|suffix| PathBuf::from(format!("{}{suffix}", database.display()))),
    )
}

#[cfg(windows)]
fn verify_windows_saver_paths(database: &Path) -> Result<Vec<fs::File>> {
    let mut guards = vec![super::windows_security::verify_private_path(
        database, false,
    )?];
    for path in saver_files(database).skip(1) {
        match fs::symlink_metadata(&path) {
            Ok(_) => guards.push(super::windows_security::verify_private_path(&path, false)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(guards)
}

impl ProxyCore {
    fn register_read(self: &Arc<Self>) -> std::result::Result<OperationGuard, SaverError> {
        let mut state = self.state.lock().unwrap();
        register(&mut state)?;
        Ok(OperationGuard {
            core: self.clone(),
            poison: None,
            successful: false,
        })
    }

    fn register_put(
        self: &Arc<Self>,
        address: &RawAddress,
    ) -> std::result::Result<OperationGuard, SaverError> {
        let mut state = self.state.lock().unwrap();
        register(&mut state)?;
        if !state.outputs.contains_key(address) && state.outputs.len() >= MAX_OUTPUTS {
            state.in_flight -= 1;
            return Err(scope_error("active saver output limit exceeded"));
        }
        if matches!(state.outputs.get(address), Some(OutputState::Poisoned)) {
            state.in_flight -= 1;
            return Err(scope_error("checkpoint output is poisoned"));
        }
        state
            .outputs
            .insert(address.clone(), OutputState::PendingPut);
        state
            .latest_outputs
            .insert(address.namespace.clone(), address.clone());
        Ok(OperationGuard {
            core: self.clone(),
            poison: Some(address.clone()),
            successful: false,
        })
    }

    fn register_writes(
        self: &Arc<Self>,
        address: &RawAddress,
    ) -> std::result::Result<OperationGuard, SaverError> {
        let mut state = self.state.lock().unwrap();
        register(&mut state)?;
        if self.dependencies.contains(address) {
            state.in_flight -= 1;
            return Err(scope_error("dependency checkpoint writes are sealed"));
        }
        if !self.selected.contains(address) && !state.outputs.contains_key(address) {
            if state.outputs.len() >= MAX_OUTPUTS {
                state.in_flight -= 1;
                return Err(scope_error("active saver output limit exceeded"));
            }
            state
                .outputs
                .insert(address.clone(), OutputState::ProvisionalWrites);
        }
        if matches!(state.outputs.get(address), Some(OutputState::Poisoned)) {
            state.in_flight -= 1;
            return Err(scope_error("checkpoint output is poisoned"));
        }
        Ok(OperationGuard {
            core: self.clone(),
            poison: Some(address.clone()),
            successful: false,
        })
    }

    fn authorize_exact(
        &self,
        address: &RawAddress,
    ) -> std::result::Result<OutputState, SaverError> {
        let state = self.state.lock().unwrap();
        if let Some(output) = state.outputs.get(address) {
            return Ok(*output);
        }
        if self.selected.contains(address) || self.dependencies.contains(address) {
            return Ok(OutputState::Committed);
        }
        Err(scope_error(
            "checkpoint address is outside the active saver scope",
        ))
    }

    async fn wait_until_readable(
        &self,
        address: &RawAddress,
    ) -> std::result::Result<(), SaverError> {
        loop {
            let notified = self.changed.notified();
            match self.authorize_exact(address)? {
                OutputState::Committed => return Ok(()),
                OutputState::PendingPut => notified.await,
                OutputState::ProvisionalWrites => {
                    return Err(scope_error("checkpoint body is not committed"));
                }
                OutputState::Poisoned => return Err(scope_error("checkpoint output is poisoned")),
            }
        }
    }

    fn resolve_latest(
        &self,
        namespace: &str,
    ) -> std::result::Result<Option<RawAddress>, SaverError> {
        let state = self.state.lock().unwrap();
        if let Some(output) = state.latest_outputs.get(namespace) {
            return Ok(Some(output.clone()));
        }
        let mut selected = self
            .selected
            .iter()
            .filter(|address| address.namespace == namespace);
        let first = selected.next().cloned();
        if selected.next().is_some() {
            return Err(scope_error(
                "checkpoint namespace has an ambiguous selected frontier",
            ));
        }
        Ok(first)
    }
}

fn register(state: &mut ScopeState) -> std::result::Result<(), SaverError> {
    if state.phase != Phase::Open {
        return Err(scope_error("quantum saver is closing"));
    }
    state.in_flight += 1;
    Ok(())
}

struct OperationGuard {
    core: Arc<ProxyCore>,
    poison: Option<RawAddress>,
    successful: bool,
}

impl OperationGuard {
    fn succeed_put(&mut self, address: &RawAddress) {
        let mut state = self.core.state.lock().unwrap();
        state
            .outputs
            .insert(address.clone(), OutputState::Committed);
        self.successful = true;
        drop(state);
        self.core.changed.notify_waiters();
    }

    fn succeed(&mut self) {
        self.successful = true;
    }
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        let mut state = self.core.state.lock().unwrap();
        if !self.successful {
            if let Some(address) = &self.poison {
                state.outputs.insert(address.clone(), OutputState::Poisoned);
                state.mutation_poisoned = true;
            }
        }
        state.in_flight = state
            .in_flight
            .checked_sub(1)
            .expect("registered saver operation count");
        drop(state);
        self.core.changed.notify_waiters();
    }
}

impl BaseCheckpointSaver for ScopedSaverProxy {
    fn get_tuple(
        &self,
        mut config: CheckpointConfig,
    ) -> BoxFut<std::result::Result<Option<CheckpointTuple>, SaverError>> {
        let core = self.core.clone();
        let guard = match core.register_read() {
            Ok(guard) => guard,
            Err(error) => return Box::pin(async move { Err(error) }),
        };
        let resolved = validate_config(&core, &config).and_then(|()| {
            config
                .checkpoint_id
                .as_deref()
                .map(|id| RawAddress::new(&config.checkpoint_ns, id))
                .transpose()
                .and_then(|address| match address {
                    Some(address) => Ok(Some(address)),
                    None => core.resolve_latest(&config.checkpoint_ns),
                })
        });
        Box::pin(async move {
            let mut guard = guard;
            let Some(address) = resolved? else {
                guard.succeed();
                return Ok(None);
            };
            core.wait_until_readable(&address).await?;
            config.thread_id = core.thread_id.clone();
            config.checkpoint_ns = address.namespace;
            config.checkpoint_id = Some(address.checkpoint_id);
            config.any_ns = false;
            config.extra.clear();
            config.metadata.clear();
            let result = core.raw.get_tuple(&config).await;
            if result.is_ok() {
                guard.succeed();
            }
            result
        })
    }

    fn list(
        &self,
        config: Option<CheckpointConfig>,
        filter: Option<Map<String, Value>>,
        before: Option<CheckpointConfig>,
        limit: Option<usize>,
    ) -> BoxFut<std::result::Result<Vec<CheckpointTuple>, SaverError>> {
        let core = self.core.clone();
        let guard = match core.register_read() {
            Ok(guard) => guard,
            Err(error) => return Box::pin(async move { Err(error) }),
        };
        let validated = (|| {
            let mut config = config.ok_or_else(|| scope_error("global saver list is disabled"))?;
            validate_config(&core, &config)?;
            if config.any_ns || config.checkpoint_id.is_some() {
                return Err(scope_error("saver list requires one exact namespace scope"));
            }
            if let Some(before) = &before {
                validate_config(&core, before)?;
                if before.checkpoint_ns != config.checkpoint_ns || before.checkpoint_id.is_none() {
                    return Err(scope_error("invalid saver list cursor"));
                }
            }
            validate_json_map(filter.as_ref(), "checkpoint list filter")?;
            if limit.is_some_and(|value| value > MAX_OUTPUTS) {
                return Err(scope_error("checkpoint list limit is too large"));
            }
            config.extra.clear();
            config.metadata.clear();
            Ok(config)
        })();
        Box::pin(async move {
            let mut guard = guard;
            let config = validated?;
            let rows = core
                .raw
                .list_tuples(Some(&config), filter.as_ref(), before.as_ref(), limit)
                .await?;
            let rows = rows
                .into_iter()
                .filter(|tuple| {
                    tuple.config.checkpoint_id.as_deref().is_some_and(|id| {
                        let address = RawAddress {
                            namespace: tuple.config.checkpoint_ns.clone(),
                            checkpoint_id: id.to_owned(),
                        };
                        core.authorize_exact(&address)
                            .is_ok_and(|state| state == OutputState::Committed)
                    })
                })
                .collect();
            guard.succeed();
            Ok(rows)
        })
    }

    fn put(
        &self,
        config: CheckpointConfig,
        checkpoint: Checkpoint,
        metadata: Value,
        new_versions: IndexMap<String, Value>,
    ) -> BoxFut<std::result::Result<CheckpointConfig, SaverError>> {
        let core = self.core.clone();
        let prepared = (|| {
            validate_config(&core, &config)?;
            validate_checkpoint(&checkpoint, &metadata, &new_versions)?;
            let address = RawAddress::new(&config.checkpoint_ns, &checkpoint.id)?;
            let guard = core.register_put(&address)?;
            let stored_config = CheckpointConfig::new(
                &core.thread_id,
                &address.namespace,
                config.checkpoint_id.as_deref(),
            );
            let mut stored_metadata = checkpoint_metadata(&config, &metadata);
            let object = stored_metadata
                .as_object_mut()
                .ok_or_else(|| scope_error("checkpoint metadata must be an object"))?;
            object.insert(
                "decepticon".into(),
                json!({
                    "run_id": core.run_id,
                    "attempt_id": core.attempt_id,
                    "graph_id": core.graph_id,
                    "graph_revision_sha256": core.graph_revision_sha256,
                }),
            );
            validate_json(&stored_metadata, "checkpoint metadata")?;
            Ok((address, guard, stored_config, stored_metadata))
        })();
        Box::pin(async move {
            let (address, mut guard, stored_config, stored_metadata) = prepared?;
            let result = core
                .raw
                .put_checkpoint(&stored_config, checkpoint, &stored_metadata, &new_versions)
                .await;
            match result {
                Ok(config) => {
                    guard.succeed_put(&address);
                    Ok(config)
                }
                Err(error) => Err(error),
            }
        })
    }

    fn put_writes(
        &self,
        config: CheckpointConfig,
        writes: Vec<(String, Typed)>,
        task_id: String,
        task_path: String,
    ) -> BoxFut<std::result::Result<(), SaverError>> {
        let core = self.core.clone();
        let prepared = (|| {
            validate_config(&core, &config)?;
            let checkpoint_id = config
                .checkpoint_id
                .as_deref()
                .ok_or_else(|| scope_error("pending writes require a checkpoint ID"))?;
            let address = RawAddress::new(&config.checkpoint_ns, checkpoint_id)?;
            validate_component(&task_id, MAX_ID_BYTES, false, "task ID")?;
            validate_component(&task_path, MAX_TASK_PATH_BYTES, true, "task path")?;
            validate_writes(&writes)?;
            let guard = core.register_writes(&address)?;
            let stored_config = CheckpointConfig::new(
                &core.thread_id,
                &address.namespace,
                Some(&address.checkpoint_id),
            );
            Ok((guard, stored_config))
        })();
        Box::pin(async move {
            let (mut guard, stored_config) = prepared?;
            let result = core
                .raw
                .put_writes_typed(&stored_config, &writes, &task_id, &task_path)
                .await;
            if result.is_ok() {
                guard.succeed();
            }
            result
        })
    }

    fn delete_thread(&self, _thread_id: String) -> BoxFut<std::result::Result<(), SaverError>> {
        Box::pin(async { Err(scope_error("quantum saver deletion is disabled")) })
    }

    fn delete_for_runs(
        &self,
        _run_ids: Vec<String>,
    ) -> BoxFut<std::result::Result<(), SaverError>> {
        Box::pin(async { Err(scope_error("quantum saver deletion is disabled")) })
    }

    fn copy_thread(
        &self,
        _source: String,
        _target: String,
    ) -> BoxFut<std::result::Result<(), SaverError>> {
        Box::pin(async { Err(scope_error("quantum saver copying is disabled")) })
    }

    fn prune(
        &self,
        _thread_ids: Vec<String>,
        _strategy: PruneStrategy,
    ) -> BoxFut<std::result::Result<(), SaverError>> {
        Box::pin(async { Err(scope_error("quantum saver pruning is disabled")) })
    }
}

fn validate_config(
    core: &ProxyCore,
    config: &CheckpointConfig,
) -> std::result::Result<(), SaverError> {
    if config.thread_id != core.thread_id || config.any_ns {
        return Err(scope_error(
            "checkpoint config is outside the active thread scope",
        ));
    }
    validate_component(
        &config.checkpoint_ns,
        MAX_NAMESPACE_BYTES,
        true,
        "checkpoint namespace",
    )?;
    if let Some(id) = &config.checkpoint_id {
        validate_component(id, MAX_ID_BYTES, false, "checkpoint ID")?;
    }
    validate_json_map(Some(&config.extra), "checkpoint config")?;
    validate_json_map(Some(&config.metadata), "checkpoint config metadata")
}

fn validate_checkpoint(
    checkpoint: &Checkpoint,
    metadata: &Value,
    new_versions: &IndexMap<String, Value>,
) -> std::result::Result<(), SaverError> {
    validate_component(&checkpoint.id, MAX_ID_BYTES, false, "checkpoint ID")?;
    validate_component(&checkpoint.ts, MAX_ID_BYTES, true, "checkpoint timestamp")?;
    if checkpoint.channel_values.len() > MAX_WRITES
        || checkpoint.channel_versions.len() > MAX_WRITES
        || checkpoint.versions_seen.len() > MAX_WRITES
    {
        return Err(scope_error("checkpoint collection limit exceeded"));
    }
    let mut total = 0usize;
    for (channel, value) in &checkpoint.channel_values {
        validate_component(channel, MAX_ID_BYTES, false, "channel")?;
        validate_typed(value, &mut total)?;
    }
    let structured = json!({
        "channel_versions": checkpoint.channel_versions,
        "versions_seen": checkpoint.versions_seen,
        "updated_channels": checkpoint.updated_channels,
        "extra": checkpoint.extra,
        "new_versions": new_versions,
    });
    validate_json(&structured, "checkpoint structure")?;
    validate_json(metadata, "checkpoint metadata")
}

fn validate_writes(writes: &[(String, Typed)]) -> std::result::Result<(), SaverError> {
    if writes.len() > MAX_WRITES {
        return Err(scope_error("pending write limit exceeded"));
    }
    let mut total = 0usize;
    for (channel, value) in writes {
        validate_component(channel, MAX_ID_BYTES, false, "channel")?;
        validate_typed(value, &mut total)?;
    }
    Ok(())
}

fn validate_typed(value: &Typed, total: &mut usize) -> std::result::Result<(), SaverError> {
    if value.kind.len() > 64 || value.data.len() > MAX_TYPED_VALUE_BYTES {
        return Err(scope_error("typed checkpoint value exceeds its bound"));
    }
    *total = total
        .checked_add(value.data.len())
        .ok_or_else(|| scope_error("typed checkpoint value total overflowed"))?;
    if *total > MAX_TOTAL_VALUE_BYTES {
        return Err(scope_error(
            "typed checkpoint values exceed their total bound",
        ));
    }
    Ok(())
}

fn validate_component(
    value: &str,
    limit: usize,
    empty_allowed: bool,
    label: &str,
) -> std::result::Result<(), SaverError> {
    if (!empty_allowed && value.is_empty())
        || value.len() > limit
        || value.chars().any(char::is_control)
    {
        Err(scope_error(format!("invalid {label}")))
    } else {
        Ok(())
    }
}

fn validate_json_map(
    value: Option<&Map<String, Value>>,
    label: &str,
) -> std::result::Result<(), SaverError> {
    validate_json(&Value::Object(value.cloned().unwrap_or_default()), label)
}

fn validate_json(value: &Value, label: &str) -> std::result::Result<(), SaverError> {
    let text = crate::evidence_chain::canonical_json(value)
        .map_err(|_| scope_error(format!("invalid {label}")))?;
    if text.len() > MAX_STRUCTURED_BYTES {
        Err(scope_error(format!("{label} exceeds its bound")))
    } else {
        Ok(())
    }
}

fn scope_error(message: impl Into<String>) -> SaverError {
    SaverError::new("ValueError", message)
}
