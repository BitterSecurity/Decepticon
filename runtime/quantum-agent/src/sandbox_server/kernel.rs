//! Commands, sessions and background jobs of one daemon.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::jobs::{BackgroundJob, Jobs, monotonic};
use super::output::{count_markers, strip_terminal_noise};
use super::process::{KernelError, run};
use super::tmux::{Session, Shared, Timing, export_command};
use super::wait::Submission;
use super::workspace::{
    SOCKET_PREFIX, WORKSPACE_ROOT, manager_key, normalize, safe_session_name, tmux_name,
};
use super::{files, log_line, safe_log};
use crate::python_tool::strip;

const REAP_TIMEOUT: f64 = 5.0;

/// A session name with the workspace it belongs to, as requested.
#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub(super) session: &'a str,
    pub(super) workspace: Option<&'a str>,
}

pub(super) struct Kernel {
    /// Always `/workspace`, except in tests.
    root: String,
    workspace: String,
    default_timeout: i64,
    shared: Arc<Shared>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    jobs: Jobs,
    log_offsets: Mutex<HashMap<String, usize>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Kernel {
    pub(super) fn new(
        workspace: &str,
        default_timeout: i64,
        environment: &BTreeMap<String, String>,
    ) -> Self {
        Self::with_root(
            WORKSPACE_ROOT,
            workspace,
            default_timeout,
            environment,
            Timing::default(),
        )
    }

    pub(super) fn with_root(
        root: &str,
        workspace: &str,
        default_timeout: i64,
        environment: &BTreeMap<String, String>,
        timing: Timing,
    ) -> Self {
        Self {
            root: root.into(),
            workspace: normalize(root, workspace),
            default_timeout,
            shared: Arc::new(Shared::new(export_command(environment), timing)),
            sessions: Mutex::default(),
            jobs: Jobs::default(),
            log_offsets: Mutex::default(),
        }
    }

    fn workspace_of(&self, target: Target<'_>) -> String {
        match target.workspace {
            None | Some("") => self.workspace.clone(),
            Some(path) => normalize(&self.root, path),
        }
    }

    fn key(&self, target: Target<'_>) -> String {
        manager_key(&self.root, target.session, &self.workspace_of(target))
    }

    fn session(&self, target: Target<'_>) -> Arc<Session> {
        let workspace = self.workspace_of(target);
        locked(&self.sessions)
            .entry(self.key(target))
            .or_insert_with(|| {
                Arc::new(Session::new(
                    tmux_name(&self.root, target.session, &workspace),
                    workspace.clone(),
                    workspace == self.root,
                    safe_session_name(target.session),
                    self.shared.clone(),
                ))
            })
            .clone()
    }

    /// Runs `command` in a new shell: its output and exit code.
    pub(super) async fn execute(
        &self,
        command: &str,
        timeout: Option<i64>,
        stdin: Option<&str>,
    ) -> Result<(String, i32), KernelError> {
        let timeout = timeout.unwrap_or(self.default_timeout);
        let argv = ["sh", "-c", command];
        match run(&argv, stdin.map(str::as_bytes), timeout as f64).await {
            Ok(finished) => {
                let mut output = finished.stdout;
                match strip(&finished.stderr) {
                    "" => {}
                    error => output.push_str(&format!("\n<stderr>{error}</stderr>")),
                }
                Ok((output, finished.code))
            }
            Err(KernelError::Timeout(_)) => {
                Ok((format!("Command timed out after {timeout}s"), 124))
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn upload(&self, path: &str, content: &[u8]) -> Result<(), &'static str> {
        files::upload(&self.workspace, path, content)
    }

    pub(super) fn download(
        &self,
        path: &str,
        max_bytes: Option<u64>,
    ) -> Result<Vec<u8>, &'static str> {
        files::download(&self.workspace, path, max_bytes)
    }

    pub(super) fn session_log_path(&self, target: Target<'_>) -> String {
        format!(
            "{}/.sessions/{}.log",
            self.workspace_of(target),
            safe_session_name(target.session)
        )
    }

    /// What the session's log has gained since the previous call.
    pub(super) fn read_log_diff(&self, target: Target<'_>) -> String {
        let Ok(content) = self.download(&self.session_log_path(target), None) else {
            return String::new();
        };
        let previous = locked(&self.log_offsets).insert(self.key(target), content.len());
        // A log shorter than before was replaced, so it is read from its start.
        let new = previous
            .and_then(|offset| content.get(offset..))
            .unwrap_or(&content);
        strip_terminal_noise(&String::from_utf8_lossy(new))
    }

    pub(super) fn reset_log_offset(&self, target: Target<'_>) {
        locked(&self.log_offsets).remove(&self.key(target));
    }

    /// Runs a command in a session, delivers input to it, or, when both are
    /// empty, shows its screen. With `background`, a slow command is registered
    /// as a job and left running.
    pub(super) async fn execute_tmux(
        &self,
        target: Target<'_>,
        command: &str,
        is_input: bool,
        timeout: Option<i64>,
        background: bool,
    ) -> Result<String, KernelError> {
        let session = self.session(target);
        if command.is_empty() && !is_input {
            return session.read_screen().await;
        }
        let submission = Submission {
            command,
            is_input,
            timeout: timeout.unwrap_or(self.default_timeout),
        };
        let register = |baseline: &str, generation: Option<String>| {
            self.register(target, command, baseline, generation);
        };
        session
            .execute(submission, background.then_some(&register as _))
            .await
    }

    fn register(
        &self,
        target: Target<'_>,
        command: &str,
        baseline: &str,
        generation: Option<String>,
    ) {
        self.jobs.register(BackgroundJob {
            session: target.session.into(),
            key: self.key(target),
            command: command.into(),
            initial_markers: count_markers(baseline),
            started_at: monotonic(),
            workspace_path: self.workspace_of(target),
            status: "running",
            exit_code: None,
            completed_at: None,
            consumed: false,
            generation,
        });
    }

    pub(super) fn has_running_job(&self, target: Target<'_>) -> bool {
        self.jobs
            .get(&self.key(target))
            .is_some_and(|job| job.running())
    }

    pub(super) async fn start_background(
        &self,
        target: Target<'_>,
        command: &str,
    ) -> Result<(), KernelError> {
        let session = self.session(target);
        session.initialize().await?;
        let baseline = session.capture().await?;
        let generation = session.begin_command(command).await?;
        self.register(target, command, &baseline, Some(generation));
        Ok(())
    }

    /// The session's job, after checking whether its command has finished. A
    /// failed check leaves the job running for the next call.
    pub(super) async fn poll_completion(&self, target: Target<'_>) -> Option<BackgroundJob> {
        let key = self.key(target);
        let job = self.jobs.get(&key)?;
        if !job.running() {
            return Some(job);
        }
        let generation = job.generation.as_deref();
        match self.session(target).completion(generation).await {
            Ok(Some((code, _))) => {
                self.jobs.mark_complete(&key, generation, code);
                self.jobs.get(&key).or(Some(job))
            }
            Ok(None) | Err(_) => Some(job),
        }
    }

    /// Interrupts and removes the session with everything kept about it. Its log
    /// file stays.
    pub(super) async fn kill_session(&self, target: Target<'_>) -> Result<(), KernelError> {
        let session = self.session(target);
        let killed = async {
            for args in [
                ["send-keys", "-t", &session.name, "C-c"].as_slice(),
                ["kill-session", "-t", &session.name].as_slice(),
            ] {
                match session.tmux(args).await {
                    Ok(_) => {}
                    Err(KernelError::Runtime(error)) => log_line(&format!(
                        "{} failed for '{}': {}",
                        args[0],
                        session.name,
                        safe_log(&error)
                    )),
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        };
        let killed = killed.await;
        let key = self.key(target);
        locked(&self.sessions).remove(&key);
        session.forget_initialized().await;
        self.reset_log_offset(target);
        self.jobs.remove(&key);
        killed
    }

    /// Kills the tmux servers that a killed daemon left behind. Only sockets
    /// with this daemon's own prefix are touched.
    pub(super) async fn reap_orphans(&self, sockets: &Path) -> usize {
        let known: Vec<_> = locked(&self.sessions)
            .values()
            .map(|session| session.name.clone())
            .collect();
        let mut killed = 0;
        for name in own_sockets(sockets) {
            if known.contains(&name) {
                continue;
            }
            match run(&["tmux", "-L", &name, "kill-server"], None, REAP_TIMEOUT).await {
                Ok(finished) if finished.code == 0 => killed += 1,
                Ok(finished) => reap_failed(&name, &finished.stderr),
                Err(error) => reap_failed(&name, &error.to_string()),
            }
        }
        killed
    }

    /// Ends every tmux server this daemon has used.
    pub(super) async fn kill_all_sessions(&self) -> usize {
        let sessions = std::mem::take(&mut *locked(&self.sessions));
        let mut killed = 0;
        for (key, session) in sessions {
            match session.kill_server().await {
                Ok(()) => killed += 1,
                Err(error) => log_line(&format!(
                    "could not stop '{}': {}",
                    session.name,
                    safe_log(&error.to_string())
                )),
            }
            session.forget_initialized().await;
            locked(&self.log_offsets).remove(&key);
        }
        killed
    }
}

fn reap_failed(name: &str, error: &str) {
    log_line(&format!(
        "could not stop orphan '{}': {}",
        safe_log(name),
        safe_log(error)
    ));
}

/// Socket names in `folder` that have the daemon's prefix.
fn own_sockets(folder: &Path) -> Vec<String> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            log_line(&format!("cannot list tmux sockets: {error}"));
            return Vec::new();
        }
    };
    entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(SOCKET_PREFIX))
        .collect()
}
