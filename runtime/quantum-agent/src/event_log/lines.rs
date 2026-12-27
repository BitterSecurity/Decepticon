//! The lines of an engagement's `events.jsonl`, and how long a writer waits
//! for the file's lock.

use std::io;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::cli::argparse::float;
use crate::python_json::{dumps, loads};
use crate::python_tool::{strip, truthy};
use crate::python_value::text;

const DEFAULT_LOCK_TIMEOUT: f64 = 10.0;
const FIRST_RETRY: f64 = 0.01;
const LONGEST_RETRY: f64 = 1.0;

/// One event of an engagement.
#[derive(Clone, Debug, PartialEq)]
pub struct EngagementEvent {
    /// Seconds since the epoch.
    pub ts: f64,
    pub kind: String,
    /// The agent that emitted the event, or null.
    pub agent: Value,
    /// The type-specific data, normally a map.
    pub payload: Value,
}

impl EngagementEvent {
    /// Reads one line. Lines that hold no event are skipped, so a torn write
    /// does not hide the rest of the log.
    pub fn from_json_line(line: &[u8]) -> Option<Self> {
        let line = strip(std::str::from_utf8(line).ok()?);
        let Value::Object(mut fields) = loads(line).ok()? else {
            return None;
        };
        let ts = match fields.get("ts") {
            None => 0.0,
            Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
            Some(Value::Number(number)) => number.as_f64()?,
            Some(Value::String(text)) => float(text)?,
            Some(_) => return None,
        };
        let mut take = |name: &str| fields.get_mut(name).map(Value::take);
        let empty = || Value::Object(Map::new());
        Some(Self {
            ts,
            kind: take("type").map_or_else(String::new, |kind| text(&kind)),
            agent: take("agent").unwrap_or_default(),
            payload: take("payload").filter(truthy).unwrap_or_else(empty),
        })
    }

    pub fn to_json_line(&self) -> String {
        let mut line = json!({"ts": self.ts, "type": self.kind, "payload": self.payload});
        if !self.agent.is_null() {
            line["agent"] = self.agent.clone();
        }
        dumps(&line)
    }
}

/// The events of a whole log.
pub fn parse_events(log: &[u8]) -> impl Iterator<Item = EngagementEvent> + '_ {
    log.split(|byte| *byte == b'\n')
        .filter_map(EngagementEvent::from_json_line)
}

/// The events in `path`, in the order they were appended. A log that does not
/// exist has none.
pub fn read_events(path: &Path) -> io::Result<Vec<EngagementEvent>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(parse_events(&std::fs::read(path)?).collect())
}

/// `DECEPTICON_EVENT_LOG_LOCK_TIMEOUT_S`, in seconds.
pub(super) fn lock_timeout() -> f64 {
    positive_seconds(std::env::var("DECEPTICON_EVENT_LOG_LOCK_TIMEOUT_S").ok())
}

fn positive_seconds(raw: Option<String>) -> f64 {
    raw.and_then(|raw| float(&raw))
        .filter(|seconds| *seconds > 0.0)
        .unwrap_or(DEFAULT_LOCK_TIMEOUT)
}

/// Calls `acquire` until it succeeds, waiting longer between tries, and fails
/// once `timeout` seconds have passed.
pub(super) fn retry_lock(
    mut acquire: impl FnMut() -> io::Result<()>,
    timeout: f64,
    mut sleep: impl FnMut(f64),
    clock: impl Fn() -> f64,
) -> io::Result<()> {
    let deadline = clock() + timeout;
    let mut delay = FIRST_RETRY;
    while acquire().is_err() {
        let remaining = deadline - clock();
        if remaining <= 0.0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("event-log lock not acquired within {timeout:.3}s"),
            ));
        }
        sleep(delay.min(remaining));
        delay = (delay * 2.0).min(LONGEST_RETRY);
    }
    Ok(())
}

/// Locks the log for one writer. As in Python, only Windows gives up after the
/// timeout; elsewhere a writer waits for its turn.
pub(super) fn lock(file: &std::fs::File) -> io::Result<()> {
    if !cfg!(windows) {
        return file.lock();
    }
    let started = std::time::Instant::now();
    retry_lock(
        || Ok(file.try_lock()?),
        lock_timeout(),
        |seconds| std::thread::sleep(Duration::from_secs_f64(seconds)),
        || started.elapsed().as_secs_f64(),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::research::recon_replay::each_unit;

    const UNITS: &str = include_str!("../../fixtures/parity-units/internals_runtime.json");

    #[test]
    fn lines_match_recorded_python_events() {
        each_unit(UNITS, "event_line", |args, expected| {
            let event = EngagementEvent::from_json_line(args[0].as_str().unwrap().as_bytes());
            let actual = event.map(|event| {
                json!([
                    event.ts,
                    event.kind,
                    event.agent,
                    event.payload,
                    event.to_json_line()
                ])
            });
            assert_eq!(json!(actual), *expected, "{}", args[0]);
        });
    }

    #[test]
    fn a_log_is_read_in_order_and_a_missing_log_is_empty() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        assert_eq!(read_events(&path).unwrap(), []);
        each_unit(UNITS, "read_events", |args, expected| {
            let mut log = Vec::new();
            for line in args[0].as_array().unwrap() {
                match line.as_str().unwrap() {
                    "<not utf-8>" => log.extend_from_slice(b"\xff\xfe\n"),
                    line => log.extend_from_slice(line.as_bytes()),
                }
            }
            std::fs::write(&path, log).unwrap();
            let kinds: Vec<_> = read_events(&path)
                .unwrap()
                .into_iter()
                .map(|event| event.kind)
                .collect();
            assert_eq!(json!(kinds), *expected, "{}", args[0]);
        });
        assert!(read_events(root.path()).is_err());
    }

    #[test]
    fn the_timeout_setting_matches_recorded_python_values() {
        each_unit(UNITS, "lock_timeout", |args, expected| {
            let seconds = positive_seconds(args[0].as_str().map(str::to_owned));
            let expected = expected.as_f64().unwrap_or(f64::INFINITY);
            assert_eq!(seconds, expected, "{}", args[0]);
        });
    }

    #[test]
    fn retries_match_recorded_python_waits() {
        each_unit(UNITS, "retry_lock", |args, expected| {
            let (failures, timeout) = (args[0].as_u64().unwrap(), args[1].as_f64().unwrap());
            let calls = Cell::new(0);
            let now = Cell::new(0.0);
            let sleeps = RefCell::new(Vec::new());
            let result = retry_lock(
                || {
                    calls.set(calls.get() + 1);
                    if calls.get() <= failures {
                        return Err(io::ErrorKind::WouldBlock.into());
                    }
                    Ok(())
                },
                timeout,
                |seconds| {
                    sleeps.borrow_mut().push(seconds);
                    now.set(now.get() + seconds);
                },
                || now.get(),
            );
            let error = result.err().map(|error| error.to_string());
            let actual = json!([calls.get(), sleeps.take(), error]);
            assert_eq!(actual, *expected, "{args:?}");
        });
    }
}
