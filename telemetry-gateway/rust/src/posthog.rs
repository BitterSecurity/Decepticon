//! The request that forwards a batch to PostHog's `/batch/` endpoint.
//!
//! Every telemetry event becomes one PostHog event under the anonymous install
//! identifier. PostHog sees only the gateway's own address, and the properties
//! also turn off its location lookup.

use crate::json::{Json, utf16, write_text, write_value};
use crate::schema::{Batch, Fields};

const DEFAULT_HOST: &str = "https://us.i.posthog.com";

const MS_PER_DAY: i64 = 86_400_000;

/// The furthest time from 1970 that a JavaScript `Date` can hold.
const MAX_TIME_MS: f64 = 8.64e15;

/// The address that batches are sent to.
pub fn endpoint(host: Option<&str>) -> String {
    let host = host.unwrap_or(DEFAULT_HOST).trim_end_matches('/');
    format!("{host}/batch/")
}

/// The time of an event is outside what a date can express.
#[derive(Debug, PartialEq)]
pub struct InvalidTime;

/// JavaScript `new Date(seconds * 1000).toISOString()`.
fn iso_time(seconds: f64) -> Result<String, InvalidTime> {
    let ms = seconds * 1000.0;
    if !ms.is_finite() || ms.abs() > MAX_TIME_MS {
        return Err(InvalidTime);
    }
    let ms = ms.trunc() as i64;
    let (year, month, day) = date(ms.div_euclid(MS_PER_DAY));
    let ms = ms.rem_euclid(MS_PER_DAY);
    let (hour, minute) = (ms / 3_600_000, ms / 60_000 % 60);
    let (second, ms) = (ms / 1000 % 60, ms % 1000);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{year:+07}")
    };
    Ok(format!(
        "{year}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z"
    ))
}

/// Year, month and day of a count of days since 1970, by the usual method that
/// starts years in March and groups them into 400-year eras.
fn date(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let (era, day_of_era) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12 + 1;
    let year = era * 400 + year_of_era + i64::from(month <= 2);
    (year, month, day)
}

/// An object under construction.
struct Members<'a> {
    out: &'a mut String,
    first: bool,
}

impl<'a> Members<'a> {
    fn open(out: &'a mut String) -> Self {
        out.push('{');
        Self { out, first: true }
    }

    fn name(&mut self, name: &str) -> &mut String {
        if !self.first {
            self.out.push(',');
        }
        self.first = false;
        write_text(self.out, &utf16(name));
        self.out.push(':');
        self.out
    }

    fn add(&mut self, name: &str, value: Option<&Json>) {
        if let Some(value) = value {
            write_value(self.name(name), value);
        }
    }

    fn close(self) {
        self.out.push('}');
    }
}

/// The body for `batch`. A missing project key is left out, as in JavaScript.
pub fn body(batch: &Batch, key: Option<&str>) -> Result<String, InvalidTime> {
    let mut out = String::new();
    let mut members = Members::open(&mut out);
    if let Some(key) = key {
        write_text(members.name("api_key"), &utf16(key));
    }
    members.name("batch").push('[');
    for (index, event) in batch.events.iter().enumerate() {
        if index > 0 {
            members.out.push(',');
        }
        write_event(members.out, batch, event)?;
    }
    members.out.push(']');
    members.close();
    Ok(out)
}

fn write_event(out: &mut String, batch: &Batch, event: &Fields) -> Result<(), InvalidTime> {
    let seconds = match event.get("ts") {
        Some(Json::Number(seconds)) => *seconds,
        _ => return Err(InvalidTime),
    };
    let mut members = Members::open(out);
    members.add("event", event.get("type"));
    members.add("distinct_id", batch.envelope.get("install_id"));
    write_text(members.name("timestamp"), &utf16(&iso_time(seconds)?));
    write_properties(members.name("properties"), batch, event);
    members.close();
    Ok(())
}

fn write_properties(out: &mut String, batch: &Batch, event: &Fields) {
    let telemetry = Json::Text(utf16("telemetry"));
    let source = event.get("source");
    let mut members = Members::open(out);
    for (name, value) in event.iter() {
        match name {
            "type" | "ts" => {}
            // The project also receives events of other products, so `source`
            // always names this one and a client cannot choose it.
            "source" => members.add(name, Some(&telemetry)),
            _ => members.add(name, Some(value)),
        }
    }
    members.add("schema_version", batch.envelope.get("schema_version"));
    for name in ["decepticon_version", "os", "arch", "py"] {
        members.add(name, batch.client.get(name));
    }
    members.add("tier", batch.envelope.get("tier"));
    if source.is_none() {
        members.add("source", Some(&telemetry));
    }
    // A drop tally keeps which part of the client discarded the record.
    if event.get("type") == Some(&Json::Text(utf16("telemetry.drop"))) {
        members.add("drop_source", source);
    }
    members.add("$geoip_disable", Some(&Json::Bool(true)));
    members.add("$process_person_profile", Some(&Json::Bool(false)));
    members.close();
}
