//! Resume Quantum Agent threads paused outside their engagement time window.

use std::error::Error;
use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, NaiveDateTime, Utc};
use quantum_agent_sdk::runs::RunOptions;
use quantum_agent_sdk::threads::ThreadSearch;
use quantum_agent_sdk::{ApiKey, Client, Command, Thread, ThreadStatus, get_client};
use serde_json::{Value, json};

const PAGE: usize = 100;
const PAUSE_KIND: &str = "decepticon.time_window";

#[derive(Clone, Debug)]
struct PausedRun {
    thread_id: String,
    assistant_id: String,
    resume_at: Option<DateTime<Utc>>,
    code: Option<Value>,
}

impl PausedRun {
    fn is_due(&self, now: DateTime<Utc>) -> bool {
        self.resume_at.as_ref().is_some_and(|at| at <= &now)
    }
}

fn parse_resume_at(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let text = value?.as_str()?;
    if text.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(text)
        .map(|at| at.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
                .iter()
                .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
                .map(|at| at.and_utc())
        })
}

fn paused_run(thread: Thread) -> Option<PausedRun> {
    let assistant_id = ["assistant_id", "graph_id"]
        .iter()
        .find_map(|key| {
            thread
                .metadata
                .get(key)
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
        })?
        .to_owned();
    let payload = thread
        .interrupts
        .values()
        .flat_map(|items| items.iter())
        .filter_map(|item| item.value.as_object())
        .rfind(|value| value.get("kind").and_then(Value::as_str) == Some(PAUSE_KIND))?;
    Some(PausedRun {
        thread_id: thread.thread_id,
        assistant_id,
        resume_at: parse_resume_at(payload.get("resume_at")),
        code: payload.get("code").cloned(),
    })
}

async fn scan_pages<F, Fut, E>(mut fetch: F) -> Result<Vec<PausedRun>, E>
where
    F: FnMut(i64) -> Fut,
    Fut: Future<Output = Result<Vec<Thread>, E>>,
{
    let mut paused = Vec::new();
    let mut offset = 0;
    loop {
        let page = fetch(offset).await?;
        let count = page.len();
        paused.extend(page.into_iter().filter_map(paused_run));
        if count < PAGE {
            return Ok(paused);
        }
        offset += PAGE as i64;
    }
}

async fn list_paused(client: &Client) -> quantum_agent_sdk::Result<Vec<PausedRun>> {
    scan_pages(|offset| {
        client.threads.search(ThreadSearch {
            status: Some(ThreadStatus::Interrupted),
            limit: Some(PAGE as i64),
            offset: Some(offset),
            ..Default::default()
        })
    })
    .await
}

async fn resume_due(client: &Client, now: DateTime<Utc>) -> quantum_agent_sdk::Result<Vec<String>> {
    let mut resumed = Vec::new();
    for run in list_paused(client).await? {
        if !run.is_due(now) {
            continue;
        }
        client
            .runs
            .create(
                Some(&run.thread_id),
                &run.assistant_id,
                RunOptions {
                    command: Some(Command::resume(json!({"resumed_at": now.to_rfc3339()}))),
                    ..Default::default()
                },
            )
            .await?;
        eprintln!(
            "time window: resumed thread {} ({})",
            run.thread_id, run.assistant_id
        );
        resumed.push(run.thread_id);
    }
    Ok(resumed)
}

#[derive(Debug)]
struct Cli {
    url: String,
    mode: Mode,
    interval: Duration,
}

#[derive(Debug, PartialEq)]
enum Mode {
    List,
    Once,
    Watch,
    Help,
}

fn cli_args(args: impl IntoIterator<Item = String>) -> Result<Cli, String> {
    let mut args = args.into_iter();
    let mut cli = Cli {
        url: std::env::var("DECEPTICON_API_URL").unwrap_or_else(|_| "http://localhost:2024".into()),
        mode: Mode::Once,
        interval: Duration::from_secs(30),
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--url" => cli.url = args.next().ok_or("--url requires a URL")?,
            "--interval" => {
                let value = args.next().ok_or("--interval requires positive seconds")?;
                let seconds: f64 = value
                    .parse()
                    .map_err(|_| "--interval requires positive seconds")?;
                if !seconds.is_finite() || seconds <= 0.0 {
                    return Err("--interval requires positive seconds".into());
                }
                cli.interval = Duration::try_from_secs_f64(seconds)
                    .map_err(|_| "--interval requires positive seconds")?;
            }
            "--list" if cli.mode == Mode::Once => cli.mode = Mode::List,
            "--watch" if cli.mode == Mode::Once => cli.mode = Mode::Watch,
            "--help" | "-h" => cli.mode = Mode::Help,
            "--list" | "--watch" => return Err("--list and --watch are mutually exclusive".into()),
            _ => return Err(format!("unknown argument: {arg}")),
        }
    }
    Ok(cli)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args = cli_args(std::env::args().skip(1)).map_err(|error| {
        eprintln!("{error}\nUse --help for usage.");
        error
    })?;
    if args.mode == Mode::Help {
        println!(
            "Usage: time_window_resume [--url URL] [--list | --watch] [--interval SECONDS]\nResume engagement runs paused outside their RoE time window."
        );
        return Ok(());
    }
    let api_key = decepticon_quantum_runtime::api_auth::client_token_for_url(&args.url)
        .map_or(ApiKey::None, ApiKey::Key);
    let client = get_client(Some(&args.url), api_key, None, None)?;
    match args.mode {
        Mode::List => {
            let paused = list_paused(&client).await?;
            let output: Vec<Value> = paused
                .iter()
                .map(|run| {
                    json!({
                        "thread_id": &run.thread_id,
                        "assistant_id": &run.assistant_id,
                        "resume_at": run.resume_at.as_ref().map(DateTime::to_rfc3339),
                        "code": &run.code,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&output)?);
        }
        Mode::Once => println!(
            "{}",
            json!({"resumed": resume_due(&client, Utc::now()).await?})
        ),
        Mode::Watch => loop {
            if let Err(error) = resume_due(&client, Utc::now()).await {
                eprintln!("time window resume pass failed: {error}");
            }
            tokio::time::sleep(args.interval).await;
        },
        Mode::Help => unreachable!(),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::cell::RefCell;

    fn thread(id: &str, metadata: Value, interrupts: Value) -> Thread {
        Thread::from_value(json!({
            "thread_id": id,
            "metadata": metadata,
            "interrupts": interrupts,
        }))
    }

    #[test]
    fn selects_last_time_window_interrupt_and_preferred_assistant() {
        let run = paused_run(thread(
            "t1",
            json!({"assistant_id": "primary", "graph_id": "fallback"}),
            json!({"task": [
                {"id": "a", "value": {"kind": PAUSE_KIND, "resume_at": "2026-12-05T12:00:00+00:00"}},
                {"id": "b", "value": {"kind": "human_review"}},
                {"id": "c", "value": {"kind": PAUSE_KIND, "resume_at": "2026-12-05T13:00:00+00:00", "code": "WINDOW_CLOSED"}}
            ]}),
        ))
        .unwrap();
        assert_eq!(run.assistant_id, "primary");
        assert_eq!(
            run.resume_at,
            Utc.with_ymd_and_hms(2026, 12, 5, 13, 0, 0).single()
        );
        assert_eq!(run.code, Some(json!("WINDOW_CLOSED")));
    }

    #[test]
    fn only_due_time_window_pauses_can_resume() {
        let now = Utc
            .with_ymd_and_hms(2026, 12, 5, 12, 0, 0)
            .single()
            .unwrap();
        let cases = [
            ("due", "2026-12-05T12:00:00", PAUSE_KIND, true),
            ("future", "2026-12-05T13:00:00Z", PAUSE_KIND, false),
            ("invalid", "invalid", PAUSE_KIND, false),
            ("other", "2026-12-05T11:00:00Z", "human_review", false),
        ];
        for (id, timestamp, kind, expected) in cases {
            let run = paused_run(thread(
                id,
                json!({"graph_id": "recon"}),
                json!({"task": [{"id": "i", "value": {"kind": kind, "resume_at": timestamp}}]}),
            ));
            assert_eq!(run.is_some_and(|run| run.is_due(now)), expected, "{id}");
        }
    }

    #[tokio::test]
    async fn scans_past_full_pages_even_when_early_threads_are_unrelated() {
        let offsets = RefCell::new(Vec::new());
        let found = scan_pages(|offset| {
            offsets.borrow_mut().push(offset);
            async move {
                let count = if offset == 0 { 100 } else { 1 };
                Ok::<_, ()>(
                    (0..count)
                        .map(|index| {
                            let kind = if offset == 100 && index == 0 { PAUSE_KIND } else { "human_review" };
                            thread(
                                &format!("t{}", offset + index),
                                json!({"graph_id": "recon"}),
                                json!({"task": [{"id": "i", "value": {"kind": kind, "resume_at": "2026-12-05T12:00:00Z"}}]}),
                            )
                        })
                        .collect(),
                )
            }
        })
        .await
        .unwrap();
        assert_eq!(offsets.into_inner(), vec![0, 100]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].thread_id, "t100");
    }

    #[test]
    fn watch_interval_must_be_positive_and_finite() {
        for value in ["0", "-1", "NaN", "inf", "1e100"] {
            assert!(cli_args(["--watch".into(), "--interval".into(), value.into()]).is_err());
        }
        let cli = cli_args(["--watch".into(), "--interval".into(), "0.5".into()]).unwrap();
        assert_eq!(cli.mode, Mode::Watch);
        assert_eq!(cli.interval, Duration::from_millis(500));
    }
}
