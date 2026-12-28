//! When an engagement may run: authorized windows and blackouts.

use std::sync::LazyLock;

use chrono::{DateTime, Datelike, FixedOffset, SubsecRound, Utc};
use regex::Regex;
use serde_json::{Map, Value};

use super::Decision;

type Window = (DateTime<Utc>, DateTime<Utc>);

const FIELDS: [&str; 2] = ["authorized_windows", "blackout_windows"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Windows {
    pub authorized: Vec<Window>,
    pub blackout: Vec<Window>,
}

impl Windows {
    /// Reads both lists of a `machine_enforcement` block, or says which one is
    /// malformed. A restriction that cannot be read is never dropped.
    pub(crate) fn parse(block: &Map<String, Value>) -> Result<Self, String> {
        let mut lists = [Vec::new(), Vec::new()];
        for (name, list) in FIELDS.iter().zip(&mut lists) {
            if let Some(windows) = block.get(*name) {
                *list = read_windows(name, windows)?;
            }
        }
        for (name, list) in FIELDS.iter().zip(&lists) {
            if let Some(index) = list.iter().position(|(start, end)| end <= start) {
                return Err(format!(
                    "machine_enforcement.{name}[{index}] end must be later than start"
                ));
            }
        }
        let [authorized, blackout] = lists;
        Ok(Self {
            authorized,
            blackout,
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.authorized.is_empty() && self.blackout.is_empty()
    }

    /// Whether work is allowed at `now`. A blackout comes before an
    /// authorized window, and without windows every time is allowed.
    pub fn evaluate<Tz: chrono::TimeZone>(&self, now: DateTime<Tz>) -> Decision
    where
        Tz::Offset: std::fmt::Display,
    {
        let shown = isoformat(&now);
        let now = now.with_timezone(&Utc);
        if let Some(window) = self.blackout.iter().find(|window| within(now, window)) {
            let (start, end) = (isoformat(&window.0), isoformat(&window.1));
            return Decision::refuse(
                "BLACKOUT_WINDOW",
                format!("{shown} falls inside blackout window {start}..{end}"),
            )
            .matching(&format!("{start}/{end}"));
        }
        if self.authorized.is_empty() {
            return Decision::allow("OK", "no rules matched".into());
        }
        match self.authorized.iter().find(|window| within(now, window)) {
            Some((start, end)) => Decision::allow(
                "IN_TESTING_WINDOW",
                format!(
                    "{shown} is inside authorized window {}..{}",
                    isoformat(start),
                    isoformat(end)
                ),
            ),
            None => Decision::refuse(
                "OUTSIDE_TESTING_WINDOW",
                format!("{shown} is outside all authorized testing windows"),
            )
            .risk("medium"),
        }
    }

    /// The first time from `now` on at which work is allowed, if there is one.
    pub fn next_allowed_at(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let starts = self.authorized.iter().map(|(start, _)| *start);
        let ends = self.blackout.iter().map(|(_, end)| *end);
        let mut candidates: Vec<_> = starts.chain(ends).filter(|time| *time > now).collect();
        candidates.push(now);
        candidates.sort_unstable();
        candidates
            .into_iter()
            .find(|candidate| self.evaluate(*candidate).allow)
    }
}

fn within(now: DateTime<Utc>, (start, end): &Window) -> bool {
    *start <= now && now < *end
}

fn read_windows(name: &str, windows: &Value) -> Result<Vec<Window>, String> {
    let path = format!("machine_enforcement.{name}");
    let windows = windows
        .as_array()
        .ok_or_else(|| format!("{path} must be a list of time intervals"))?;
    let windows = windows.iter().enumerate();
    windows
        .map(|(index, window)| {
            read_window(window).ok_or_else(|| {
                format!(
                    "{path}[{index}] requires ISO datetime start and end with explicit UTC offsets"
                )
            })
        })
        .collect()
}

fn read_window(window: &Value) -> Option<Window> {
    let (start, end) = match window {
        Value::Object(window) => (window.get("start")?, window.get("end")?),
        Value::Array(pair) if pair.len() == 2 => (&pair[0], &pair[1]),
        _ => return None,
    };
    Some((parse_time(start)?, parse_time(end)?))
}

/// A time with an explicit offset that Python can also express in UTC. This
/// is a subset of what `datetime.fromisoformat` takes; the rest, such as
/// `20260102T030405Z`, counts as malformed and so refuses.
fn parse_time(value: &Value) -> Option<DateTime<Utc>> {
    let text = value.as_str()?;
    let text = match text.strip_suffix('Z') {
        Some(local) => format!("{local}+00:00"),
        None => text.to_owned(),
    };
    // chrono also takes one-digit fields and a 60th second; Python does not.
    static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\d{4}-\d\d-\d\d[T ]\d\d:\d\d(:[0-5]\d(\.\d+)?)?[+-]\d\d:\d\d$")
            .expect("valid regex")
    });
    if !SHAPE.is_match(&text) {
        return None;
    }
    [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M%:z",
        "%Y-%m-%d %H:%M%:z",
    ]
    .iter()
    .find_map(|format| DateTime::<FixedOffset>::parse_from_str(&text, format).ok())
    .filter(|time| time.year() >= 1)
    .map(|time| time.with_timezone(&Utc).trunc_subsecs(6))
    .filter(|time| (1..=9999).contains(&time.year()))
}

/// Python `datetime.isoformat()`, which has microseconds or no fraction.
pub fn isoformat<Tz: chrono::TimeZone>(time: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let format = if time.timestamp_subsec_micros() == 0 {
        "%Y-%m-%dT%H:%M:%S%:z"
    } else {
        "%Y-%m-%dT%H:%M:%S%.6f%:z"
    };
    time.format(format).to_string()
}
