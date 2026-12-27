//! One tmux session: its lifecycle, its shell hook and the commands sent to it.
//!
//! Each session has its own tmux server (`tmux -L <name>`). A shell hook records
//! the exit code of each submitted command in a pane option together with a
//! random generation, so program output cannot fake a completion.

use std::collections::{BTreeMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use regex::Regex;
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use super::output::{MARKER_PATTERN, pattern};
use super::process::{Finished, KernelError, run};
use super::{log_line, safe_log};
use crate::python_tool::strip;
use crate::sandbox::shell::shell_quote;

const TMUX_TIMEOUT: f64 = 10.0;
const PROBE_TIMEOUT: f64 = 5.0;
const ENV_SYNC_TIMEOUT: Duration = Duration::from_secs(10);
const PROXY_VARIABLES: [&str; 8] = [
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "all_proxy",
];
const OWN_PREFIX: &str = "DECEPTICON_";

static COMPLETION: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?s)\A([0-9a-f]{32}):([0-9]+):([0-9]{1,3}):(.+)\z"));

type Outcome<T> = Result<T, KernelError>;

/// How long the daemon waits before it draws a conclusion.
#[derive(Clone, Copy, Debug)]
pub(super) struct Timing {
    pub(super) poll: f64,
    pub(super) stall: f64,
    pub(super) hung: f64,
    pub(super) auto_background: f64,
    pub(super) size_limit: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: 0.5,
            stall: 3.0,
            hung: 30.0,
            auto_background: 60.0,
            size_limit: 5_000_000,
        }
    }
}

/// What all sessions of a daemon share.
pub(super) struct Shared {
    /// Sessions whose shell hook this process has installed.
    initialized: tokio::sync::Mutex<HashSet<String>>,
    /// `export` line sent to each new shell, or nothing.
    exports: String,
    pub(super) timing: Timing,
}

impl Shared {
    pub(super) fn new(exports: String, timing: Timing) -> Self {
        Self {
            initialized: tokio::sync::Mutex::default(),
            exports,
            timing,
        }
    }
}

#[derive(Default)]
struct State {
    pane: Option<String>,
    generation: Option<String>,
    shell_pid: String,
    echo: String,
}

pub(super) struct Session {
    pub(super) name: String,
    pub(super) workspace: String,
    /// The shared root, unlike a workspace below it, is neither created nor
    /// logged.
    root: bool,
    log_name: String,
    state: Mutex<State>,
    pub(super) waiter: tokio::sync::Mutex<()>,
    pub(super) shared: std::sync::Arc<Shared>,
}

fn valid_variable(name: &str) -> bool {
    !name.starts_with(|ch: char| ch.is_ascii_digit())
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The `export` line for the proxy and `DECEPTICON_` variables, the only ones
/// the daemon passes on explicitly.
pub(super) fn export_command(environment: &BTreeMap<String, String>) -> String {
    let parts: Vec<_> = environment
        .iter()
        .filter(|(name, _)| {
            PROXY_VARIABLES.contains(&name.as_str()) || name.starts_with(OWN_PREFIX)
        })
        .filter(|(name, _)| valid_variable(name))
        .map(|(name, value)| format!("{name}={}", shell_quote(value)))
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("export {}", parts.join(" "))
    }
}

/// The hook that records completions, and a prompt that only marks output.
fn prompt_command(session: &str) -> String {
    let hook = format!(
        concat!(
            "__dcptn_status=$?; ",
            r#"if [ -n "${{__dcptn_generation-}}" ]; then "#,
            r#"tmux -L {} set-option -p -t "$TMUX_PANE" "#,
            r#"@dcptn_completion "$__dcptn_generation:$$:$__dcptn_status:$PWD"; fi; "#,
            r#"export PS1="[DCPTN:$__dcptn_status:$PWD] ""#,
        ),
        shell_quote(session)
    );
    format!(
        "export PROMPT_COMMAND={}; export PS2=''; clear",
        shell_quote(&hook)
    )
}

impl Session {
    pub(super) fn new(
        name: String,
        workspace: String,
        root: bool,
        log_name: String,
        shared: std::sync::Arc<Shared>,
    ) -> Self {
        Self {
            name,
            workspace,
            root,
            log_name,
            state: Mutex::default(),
            waiter: tokio::sync::Mutex::default(),
            shared,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn generation(&self) -> Option<String> {
        self.state().generation.clone()
    }

    pub(super) fn echo(&self) -> String {
        self.state().echo.clone()
    }

    async fn tmux_within(&self, args: &[&str], timeout: f64) -> Outcome<String> {
        let mut argv = vec!["tmux", "-L", &self.name];
        argv.extend(args);
        let Finished {
            code,
            stdout,
            stderr,
        } = run(&argv, None, timeout).await?;
        match code {
            0 => Ok(stdout),
            _ if stderr.is_empty() => Err(KernelError::Runtime(stdout)),
            _ => Err(KernelError::Runtime(stderr)),
        }
    }

    pub(super) async fn tmux(&self, args: &[&str]) -> Outcome<String> {
        self.tmux_within(args, TMUX_TIMEOUT).await
    }

    pub(super) async fn kill_server(&self) -> Outcome<()> {
        self.tmux_within(&["kill-server"], PROBE_TIMEOUT)
            .await
            .map(drop)
    }

    /// Makes the next command set the session up again.
    pub(super) async fn forget(&self) {
        self.clear_state();
        self.forget_initialized().await;
    }

    fn clear_state(&self) {
        let mut state = self.state();
        state.pane = None;
        state.generation = None;
    }

    pub(super) async fn forget_initialized(&self) {
        self.shared.initialized.lock().await.remove(&self.name);
    }

    async fn show_pane(&self, target: &str, timeout: f64) -> Outcome<String> {
        let args = ["display-message", "-p", "-t", target, "#{pane_id}"];
        self.tmux_within(&args, timeout)
            .await
            .map(|pane| strip(&pane).to_owned())
    }

    async fn resolve_pane(&self, initialized: &mut HashSet<String>) -> Outcome<String> {
        match self.show_pane(&self.name, PROBE_TIMEOUT).await {
            Err(KernelError::Timeout(_)) => {
                self.clear_state();
                initialized.remove(&self.name);
                sleep(Duration::from_secs(1)).await;
                self.show_pane(&self.name, TMUX_TIMEOUT).await
            }
            pane => pane,
        }
    }

    async fn pane_is_alive(&self, initialized: &mut HashSet<String>) -> Outcome<bool> {
        if !initialized.contains(&self.name) {
            return Ok(false);
        }
        let known = self.state().pane.clone();
        let pane = match known {
            Some(pane) => pane,
            None => match self.resolve_pane(initialized).await {
                Ok(pane) => {
                    self.state().pane = Some(pane.clone());
                    pane
                }
                Err(KernelError::Runtime(_) | KernelError::Timeout(_)) => {
                    self.clear_state();
                    initialized.remove(&self.name);
                    return Ok(false);
                }
                Err(error) => return Err(error),
            },
        };
        match self.show_pane(&pane, PROBE_TIMEOUT).await {
            Ok(_) => Ok(true),
            Err(KernelError::Runtime(_)) => Ok(false),
            Err(KernelError::Timeout(_)) => {
                self.clear_state();
                initialized.remove(&self.name);
                sleep(Duration::from_secs(1)).await;
                // Python forgets the pane before it retries, so its retry
                // always fails with this TypeError.
                Err(KernelError::Other(
                    "expected str, bytes or os.PathLike object, not NoneType".into(),
                ))
            }
            Err(error) => Err(error),
        }
    }

    /// Types `text` literally, so tmux does not read key names in it.
    pub(super) async fn send(&self, text: &str) -> Outcome<()> {
        self.tmux(&["send-keys", "-t", &self.name, "-l", text])
            .await?;
        self.tmux(&["send-keys", "-t", &self.name, "Enter"])
            .await
            .map(drop)
    }

    pub(super) async fn send_input(&self, input: &str) -> Outcome<()> {
        match input {
            "" => Ok(()),
            "C-c" | "C-z" | "C-d" => self
                .tmux(&["send-keys", "-t", &self.name, input])
                .await
                .map(drop),
            text => self.send(text).await,
        }
    }

    pub(super) async fn capture(&self) -> Outcome<String> {
        let args = ["capture-pane", "-J", "-p", "-S", "-", "-E", "-", "-t"];
        let mut args = args.to_vec();
        args.push(&self.name);
        self.tmux(&args).await
    }

    pub(super) async fn clear_screen(&self) -> Outcome<()> {
        let cleared = async {
            self.tmux(&["send-keys", "-t", &self.name, "C-l"]).await?;
            sleep(Duration::from_millis(100)).await;
            self.tmux(&["clear-history", "-t", &self.name]).await
        };
        match cleared.await {
            Ok(_) => Ok(()),
            Err(error @ KernelError::Other(_)) => Err(error),
            Err(error) => {
                log_line(&format!(
                    "clearing the screen of '{}' failed: {}",
                    self.name,
                    safe_log(&error.to_string())
                ));
                Ok(())
            }
        }
    }

    /// Sends the passthrough variables and waits until the shell has read them,
    /// so that their prompt is not taken for a command's.
    async fn sync_environment(&self) -> Outcome<()> {
        if self.shared.exports.is_empty() {
            return Ok(());
        }
        let marker = format!("__DECEPTICON_ENV_SYNC_{}__", Uuid::new_v4().simple());
        let line = format!("{}; printf '\\n%s\\n' {marker}", self.shared.exports);
        match self.send(&line).await {
            Ok(()) => {}
            Err(error @ KernelError::Other(_)) => return Err(error),
            Err(error) => {
                log_line(&format!(
                    "could not pass the environment to '{}': {}",
                    self.name,
                    safe_log(&error.to_string())
                ));
                return Ok(());
            }
        }
        let done = pattern(&format!(r"(?:\A|\n){marker}\n{MARKER_PATTERN}"));
        let deadline = Instant::now() + ENV_SYNC_TIMEOUT;
        while !done.is_match(&self.capture().await?) {
            if Instant::now() >= deadline {
                return Err(KernelError::Runtime(
                    "Timed out waiting for passthrough env export completion".into(),
                ));
            }
            sleep(Duration::from_secs_f64(self.shared.timing.poll)).await;
        }
        Ok(())
    }

    async fn exists(&self) -> Outcome<bool> {
        let args = ["has-session", "-t", &self.name];
        match self.tmux_within(&args, PROBE_TIMEOUT).await {
            Ok(_) => Ok(true),
            Err(KernelError::Runtime(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn make_directory(&self, path: &str) -> Outcome<()> {
        let made = run(&["mkdir", "-p", path], None, PROBE_TIMEOUT).await?;
        if made.code == 0 {
            return Ok(());
        }
        Err(KernelError::Other(format!(
            "Command '['mkdir', '-p', '{path}']' returned non-zero exit status {}.",
            made.code
        )))
    }

    async fn create(&self) -> Outcome<String> {
        if !self.root {
            self.make_directory(&self.workspace).await?;
        }
        let args = [
            "new-session",
            "-d",
            "-s",
            &self.name,
            "-c",
            &self.workspace,
            "-P",
            "-F",
            "#{pane_id}",
        ];
        let pane = self.tmux(&args).await?;
        Ok(match strip(&pane) {
            "" => self.name.clone(),
            pane => pane.into(),
        })
    }

    async fn resolve_and_keep_pane(&self) -> Outcome<()> {
        let pane = {
            let mut initialized = self.shared.initialized.lock().await;
            self.resolve_pane(&mut initialized).await?
        };
        self.state().pane = Some(pane);
        Ok(())
    }

    /// Creates the session if needed and says whether it existed before.
    async fn ensure_session(&self) -> Outcome<bool> {
        if self.exists().await? {
            self.resolve_and_keep_pane().await?;
            return Ok(true);
        }
        log_line(&format!("creating tmux session {}", self.name));
        let existed = match self.create().await {
            Ok(pane) => {
                self.state().pane = Some(pane);
                false
            }
            // Another request may have created it in the meantime.
            Err(error @ KernelError::Runtime(_)) => {
                if !self.exists().await? {
                    return Err(error);
                }
                self.resolve_and_keep_pane().await?;
                true
            }
            Err(error) => return Err(error),
        };
        sleep(Duration::from_millis(300)).await;
        Ok(existed)
    }

    /// Streams the pane to a log below the workspace. A failure costs only the
    /// log.
    async fn start_log(&self) {
        let folder = format!("{}/.sessions", self.workspace);
        let started = async {
            self.make_directory(&folder).await?;
            let command = format!("cat >> {folder}/{}.log", self.log_name);
            self.tmux(&["pipe-pane", "-t", &self.name, "-o", &command])
                .await
        };
        if let Err(error) = started.await {
            log_line(&format!(
                "logging of session '{}' failed: {}",
                self.name,
                safe_log(&error.to_string())
            ));
        }
    }

    /// Sets the session up once; later calls only check that it still runs.
    pub(super) async fn initialize(&self) -> Outcome<()> {
        {
            let mut initialized = self.shared.initialized.lock().await;
            if self.pane_is_alive(&mut initialized).await? {
                return Ok(());
            }
            initialized.remove(&self.name);
            self.state().pane = None;
        }
        let existed = self.ensure_session().await?;
        self.send(&prompt_command(&self.name)).await?;
        sleep(Duration::from_millis(500)).await;
        self.clear_screen().await?;
        sleep(Duration::from_millis(200)).await;
        self.sync_environment().await?;
        if !existed && !self.root {
            self.start_log().await;
        }
        let mut initialized = self.shared.initialized.lock().await;
        initialized.insert(self.name.clone());
        Ok(())
    }

    /// Submits `command` under a new generation, which is returned.
    pub(super) async fn begin_command(&self, command: &str) -> Outcome<String> {
        let current = self.generation();
        if current.is_some() && self.completion(current.as_deref()).await?.is_none() {
            return Err(KernelError::Runtime(
                "Session already has an unfinished command; use is_input".into(),
            ));
        }
        let args = ["display-message", "-p", "-t", &self.name, "#{pane_pid}"];
        let pid = self.tmux(&args).await?;
        let generation = Uuid::new_v4().simple().to_string();
        let echo = format!(
            "__dcptn_generation={generation}; builtin eval -- {}",
            shell_quote(command)
        );
        {
            let mut state = self.state();
            state.shell_pid = strip(&pid).into();
            state.generation = Some(generation.clone());
            state.echo.clone_from(&echo);
        }
        self.send(&echo).await?;
        Ok(generation)
    }

    /// Exit code and directory of the command that ran as `generation`, once the
    /// original shell has recorded them.
    pub(super) async fn completion(
        &self,
        generation: Option<&str>,
    ) -> Outcome<Option<(i32, String)>> {
        let Some(generation) = generation.filter(|text| !text.is_empty()) else {
            return Ok(None);
        };
        if self.generation().as_deref() != Some(generation) {
            return Ok(None);
        }
        let format = "#{pane_pid}\t#{@dcptn_completion}";
        let shown = self
            .tmux(&["display-message", "-p", "-t", &self.name, format])
            .await?;
        let shown = shown.strip_suffix('\n').unwrap_or(&shown);
        let Some((pid, recorded)) = shown.split_once('\t') else {
            return Ok(None);
        };
        if pid != self.state().shell_pid {
            return Ok(None);
        }
        Ok(COMPLETION
            .captures(recorded)
            .filter(|found| &found[1] == generation && &found[2] == pid)
            .and_then(|found| Some((found[3].parse().ok()?, found[4].to_owned())))
            .filter(|(code, _)| *code <= 255))
    }
}
