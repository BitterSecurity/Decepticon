//! Waiting for a submitted command: completion, prompts, silence and limits.

use tokio::time::{Duration, Instant, sleep};

use super::output::{completed, looks_like_prompt, new_output, rstrip, tail, truncate};
use super::process::KernelError;
use super::tmux::Session;
use super::{log_line, safe_log};
use crate::python_tool::strip;

const INCOMPLETE: &str = "\n[DCPTN_STATUS incomplete]";
const BACKOFF_FACTOR: f64 = 1.5;
const BACKOFF_LIMIT: f64 = 4.0;
const MAX_CAPTURE_FAILURES: u32 = 5;

/// Called once with the screen before the command and the command's generation
/// when a slow command is left running.
pub(super) type OnBackground<'a> = &'a (dyn Fn(&str, Option<String>) + Send + Sync);

#[derive(Clone, Copy)]
pub(super) struct Submission<'a> {
    pub(super) command: &'a str,
    pub(super) is_input: bool,
    pub(super) timeout: i64,
}

/// Next pause while a command stays silent, at most four base intervals.
pub(super) fn next_interval(current: f64, base: f64) -> f64 {
    (current * BACKOFF_FACTOR).min(base * BACKOFF_LIMIT)
}

struct Watch<'a> {
    session: &'a Session,
    submission: Submission<'a>,
    baseline: String,
    previous: String,
    generation: Option<String>,
    start: Instant,
    changed: Instant,
    failures: u32,
    interval: f64,
}

/// Either the reply, or an error that no caller handles.
type Reply = Result<String, KernelError>;

impl Session {
    /// Runs one command or delivers input. Only one caller waits at a time;
    /// input still reaches a session that another caller waits for.
    pub(super) async fn execute(
        &self,
        submission: Submission<'_>,
        on_background: Option<OnBackground<'_>>,
    ) -> Reply {
        let Ok(_waiter) = self.waiter.try_lock() else {
            if !submission.is_input {
                return Ok(format!(
                    "[ERROR] Session already has an active waiter{INCOMPLETE}"
                ));
            }
            self.send_input(submission.command).await?;
            return Ok(format!("[Input delivered to active command]{INCOMPLETE}"));
        };
        if !submission.is_input {
            self.initialize().await?;
        }
        let baseline = match self.capture().await {
            Err(KernelError::Runtime(error)) => self.recover(&error).await,
            Err(error @ KernelError::Other(_)) => return Err(error),
            Err(error) => Ok(Err(format!(
                "[ERROR] Sandbox capture failed: {error}\ndocker exec timed out or the tmux session is hung. Retry, or terminate with bash_kill(session=\"{}\").",
                self.name
            ))),
            Ok(baseline) => Ok(Ok(baseline)),
        }?;
        let baseline = match baseline {
            Ok(baseline) => baseline,
            Err(reply) => return Ok(reply + INCOMPLETE),
        };
        let generation = match self.submit(submission).await {
            Ok(generation) => generation,
            Err(KernelError::Runtime(error)) => {
                return Ok(format!(
                    "[ERROR] Could not send command to session '{}': {error}{INCOMPLETE}",
                    self.name
                ));
            }
            Err(error) => return Err(error),
        };
        Watch::new(self, submission, baseline, generation)
            .run(on_background)
            .await
    }

    /// Sets a lost session up again: its new screen, or a reply.
    async fn recover(&self, error: &str) -> Result<Result<String, String>, KernelError> {
        log_line(&format!(
            "session '{}' is not ready, recovering: {}",
            self.name,
            safe_log(error)
        ));
        self.forget().await;
        let recovered = async {
            self.initialize().await?;
            self.capture().await
        };
        match recovered.await {
            Ok(baseline) => Ok(Ok(baseline)),
            Err(error @ KernelError::Other(_)) => Err(error),
            Err(error) => Ok(Err(format!(
                "[ERROR] Session recovery failed: {error}\nThe tmux session was destroyed or docker is overloaded. Try using a different session name."
            ))),
        }
    }

    async fn submit(&self, submission: Submission<'_>) -> Result<Option<String>, KernelError> {
        let Submission {
            command, is_input, ..
        } = submission;
        if is_input {
            let generation = self.generation();
            self.send_input(command).await?;
            return Ok(generation);
        }
        if command.is_empty() {
            return Ok(self.generation());
        }
        self.begin_command(command).await.map(Some)
    }

    /// The current screen, or the last exit code of an idle session.
    pub(super) async fn read_screen(&self) -> Reply {
        let read = async {
            self.initialize().await?;
            let screen = self.capture().await?;
            let generation = self.generation();
            let completion = self.completion(generation.as_deref()).await?;
            Ok((screen, completion))
        };
        match read.await {
            Ok((_, Some((code, cwd)))) => Ok(format!(
                "[IDLE] exit_code={code} cwd={cwd}\nSession is ready for commands.{INCOMPLETE}"
            )),
            Ok((screen, None)) => {
                let running = self.generation().is_some();
                let status = if running { "RUNNING" } else { "UNKNOWN" };
                Ok(format!("[{status}]\n{}{INCOMPLETE}", truncate(&screen)))
            }
            Err(error @ KernelError::Other(_)) => Err(error),
            Err(error) => Ok(format!(
                "[ERROR] Could not read screen for session '{0}': {error}\nThe tmux session may be hung or docker is overloaded. Retry, or terminate the session with bash_kill(session=\"{0}\").{INCOMPLETE}",
                self.name
            )),
        }
    }
}

impl<'a> Watch<'a> {
    fn new(
        session: &'a Session,
        submission: Submission<'a>,
        baseline: String,
        generation: Option<String>,
    ) -> Self {
        let start = Instant::now();
        Self {
            session,
            submission,
            previous: baseline.clone(),
            baseline,
            generation,
            start,
            changed: start,
            failures: 0,
            interval: session.shared.timing.poll,
        }
    }

    async fn run(mut self, on_background: Option<OnBackground<'_>>) -> Reply {
        let limit = self.submission.timeout as f64;
        while self.start.elapsed().as_secs_f64() < limit {
            sleep(Duration::from_secs_f64(self.interval)).await;
            let screen = match self.observe().await {
                Ok((Some((code, cwd)), screen)) => return self.finish(&screen, code, &cwd).await,
                Ok((None, screen)) => screen,
                Err(error) => match self.capture_failed(error).await? {
                    Some(reply) => return Ok(reply + INCOMPLETE),
                    None => continue,
                },
            };
            self.failures = 0;
            let reply = match self.over_limit(&screen).await? {
                Some(reply) => Some(reply),
                None => self
                    .leave_running(&screen, on_background)
                    .or_else(|| self.silent(screen)),
            };
            if let Some(reply) = reply {
                return Ok(reply + INCOMPLETE);
            }
        }
        self.timed_out().await
    }

    async fn observe(&self) -> Result<(Option<(i32, String)>, String), KernelError> {
        let completion = self.session.completion(self.generation.as_deref()).await?;
        Ok((completion, self.session.capture().await?))
    }

    async fn capture_failed(&mut self, error: KernelError) -> Result<Option<String>, KernelError> {
        let name = &self.session.name;
        match error {
            KernelError::Other(_) => return Err(error),
            KernelError::Runtime(error) => {
                self.session.forget().await;
                return Ok(Some(format!(
                    "[ERROR] tmux session '{name}' was destroyed mid-command: {error}\nThe command likely killed the shell process (e.g. pkill bash).\nSession will auto-recover on next bash() call."
                )));
            }
            KernelError::Os(_) | KernelError::Timeout(_) => {}
        }
        self.failures += 1;
        if self.failures < MAX_CAPTURE_FAILURES {
            self.changed = Instant::now();
            return Ok(None);
        }
        self.session.forget().await;
        Ok(Some(format!(
            "[ERROR] Sandbox capture failed {} times in a row for session '{name}': {error}\ndocker exec is stalled or the tmux server is unresponsive — giving up rather than spinning until the {}s timeout.\nRetry, or terminate with bash_kill(session=\"{name}\").",
            self.failures, self.submission.timeout
        )))
    }

    async fn finish(&self, screen: &str, code: i32, cwd: &str) -> Reply {
        let output = new_output(screen, &self.baseline);
        let echo = self.session.echo();
        let output = output
            .strip_prefix(&echo)
            .map_or(output.as_str(), |rest| rest.trim_start_matches('\n'));
        let output = rstrip(output);
        let prompt = format!("[DCPTN:{code}:{cwd}]");
        let output = rstrip(output.strip_suffix(&prompt).unwrap_or(output));
        self.session.clear_screen().await?;
        Ok(completed(output, code, cwd))
    }

    /// Interrupts a command that prints without end.
    async fn over_limit(&self, screen: &str) -> Result<Option<String>, KernelError> {
        let limit = self.session.shared.timing.size_limit;
        if screen.len() <= limit || screen.chars().count() <= limit {
            return Ok(None);
        }
        let name = &self.session.name;
        match self.session.tmux(&["send-keys", "-t", name, "C-c"]).await {
            Ok(_) => log_line(&format!("interrupted '{name}': too much output")),
            Err(KernelError::Runtime(error)) => log_line(&format!(
                "could not interrupt '{name}': {}",
                safe_log(&error)
            )),
            Err(error) => return Err(error),
        }
        Ok(Some(format!(
            "{}\n\n[SIZE LIMIT] Output exceeded {}M chars. Command interrupted.\nRedirect output to a file: command > {}/output.txt",
            strip(&truncate(&new_output(screen, &self.baseline))),
            limit / 1_000_000,
            self.session.workspace
        )))
    }

    /// Leaves a slow command running. Input is exempt, because the program it
    /// went to never returns to the shell prompt.
    fn leave_running(
        &self,
        screen: &str,
        on_background: Option<OnBackground<'_>>,
    ) -> Option<String> {
        let on_background = on_background?;
        let limit = self.session.shared.timing.auto_background;
        let Submission {
            command, is_input, ..
        } = self.submission;
        if is_input || command.is_empty() || self.start.elapsed().as_secs_f64() < limit {
            return None;
        }
        on_background(&self.baseline, self.session.generation());
        let shown = truncate(&new_output(screen, &self.baseline));
        let preview = match strip(&shown) {
            "" => "(no output yet)",
            shown => tail(shown, 1000),
        };
        let name = &self.session.name;
        Some(format!(
            "[AUTO-BACKGROUND] Command running >{}s in session '{name}'.\n--- partial output ---\n{preview}\n--- end ---\nYou will be notified when it completes. Inspect early progress: bash_output(session=\"{name}\").",
            limit as i64
        ))
    }

    /// Tells a program that waits for input from one that may be hung. The
    /// pause grows only while there is no output, so prompts are seen quickly.
    fn silent(&mut self, screen: String) -> Option<String> {
        let timing = self.session.shared.timing;
        if screen != self.previous {
            self.changed = Instant::now();
            self.previous = screen;
            self.interval = timing.poll;
            return None;
        }
        if screen == self.baseline {
            self.interval = next_interval(self.interval, timing.poll);
            return None;
        }
        self.interval = timing.poll;
        let quiet = self.changed.elapsed().as_secs_f64();
        let name = &self.session.name;
        let note = if quiet >= timing.stall && looks_like_prompt(&screen) {
            format!("[session: {name} — interactive, send next command with is_input=True]")
        } else if quiet >= timing.hung {
            format!(
                "[session: {name} — no interactive prompt detected after {}s of silence; the program may be hung. Send input with is_input=True as an escape hatch, or terminate with bash_kill(session=\"{name}\").]",
                quiet as i64
            )
        } else {
            return None;
        };
        let shown = truncate(&new_output(&screen, &self.baseline));
        Some(format!("{}\n{note}", strip(&shown)))
    }

    async fn timed_out(&self) -> Reply {
        let screen = match self.session.capture().await {
            Err(error @ KernelError::Other(_)) => return Err(error),
            screen => screen.unwrap_or_default(),
        };
        let lines: Vec<_> = strip(&screen).split('\n').collect();
        let preview = lines[lines.len().saturating_sub(20)..].join("\n");
        let name = &self.session.name;
        Ok(format!(
            "[TIMEOUT] Command exceeded {}s limit.\nSession '{name}' is still running. Send input with bash(command=\"<input>\", is_input=True, session=\"{name}\", description=\"<what you are sending>\").\nRead partial output with bash_output(session=\"{name}\").\n--- screen preview ---\n{preview}{INCOMPLETE}",
            self.submission.timeout
        ))
    }
}
