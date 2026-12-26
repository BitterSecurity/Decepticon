//! Cron schedules (`croniter` semantics) and the scheduler that turns due crons into runs.
//!
//! A schedule has five fields (`minute hour day_of_month month day_of_week`) or six, the sixth
//! being seconds as `croniter` reads it; `@yearly`/`@annually`, `@monthly`, `@weekly`, `@daily`/
//! `@midnight` and `@hourly` are accepted. Fields take `*`, numbers, `a-b` ranges, `/step`, lists
//! and month/weekday names; when both day fields are restricted a day matching either runs
//! (`croniter`'s `day_or`). Times are computed in the cron's IANA timezone (UTC by default).

use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};

use crate::model::Cron;
use crate::runs::{RunRequest, create_run};
use crate::state::App;

/// A parsed schedule: the allowed values of each field.
#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    seconds: Vec<u32>,
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days: Vec<u32>,
    months: Vec<u32>,
    /// 0 = Sunday.
    weekdays: Vec<u32>,
    day_star: bool,
    weekday_star: bool,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn field(text: &str, min: u32, max: u32, names: &[&str], name_base: u32) -> Result<Vec<u32>, String> {
    let value = |s: &str| -> Result<u32, String> {
        let l = s.to_ascii_lowercase();
        if let Some(i) = names.iter().position(|n| *n == l) {
            return Ok(i as u32 + name_base);
        }
        s.parse::<u32>().map_err(|_| format!("bad value {s:?}"))
    };
    let mut out = Vec::new();
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, s.parse::<u32>().ok().filter(|s| *s > 0).ok_or_else(|| format!("bad step in {part:?}"))?),
            None => (part, 1),
        };
        let (lo, hi) = if range == "*" || range == "?" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (value(a)?, value(b)?)
        } else {
            let v = value(range)?;
            // `5/15` runs from 5 to the end of the range
            (v, if step > 1 { max } else { v })
        };
        if lo < min || hi > max || lo > hi {
            return Err(format!("{part:?} out of range {min}-{max}"));
        }
        out.extend((lo..=hi).step_by(step as usize));
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

impl FromStr for Schedule {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let expanded = match text.trim().to_ascii_lowercase().as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *".to_string(),
            "@monthly" => "0 0 1 * *".to_string(),
            "@weekly" => "0 0 * * 0".to_string(),
            "@daily" | "@midnight" => "0 0 * * *".to_string(),
            "@hourly" => "0 * * * *".to_string(),
            _ => text.trim().to_string(),
        };
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        if parts.len() != 5 && parts.len() != 6 {
            return Err(format!("expected 5 or 6 fields, got {}", parts.len()));
        }
        let mut weekdays = field(parts[4], 0, 7, &WEEKDAYS, 0)?;
        if weekdays.contains(&7) {
            weekdays.retain(|d| *d != 7);
            if !weekdays.contains(&0) {
                weekdays.insert(0, 0);
            }
        }
        Ok(Schedule {
            seconds: match parts.get(5) {
                Some(s) => field(s, 0, 59, &[], 0)?,
                None => vec![0],
            },
            minutes: field(parts[0], 0, 59, &[], 0)?,
            hours: field(parts[1], 0, 23, &[], 0)?,
            days: field(parts[2], 1, 31, &[], 0)?,
            months: field(parts[3], 1, 12, &MONTHS, 1)?,
            weekdays,
            day_star: matches!(parts[2], "*" | "?"),
            weekday_star: matches!(parts[4], "*" | "?"),
        })
    }
}

impl Schedule {
    fn day_matches(&self, d: NaiveDate) -> bool {
        let dom = self.days.contains(&d.day());
        let dow = self.weekdays.contains(&d.weekday().num_days_from_sunday());
        match (self.day_star, self.weekday_star) {
            (true, true) => true,
            (false, true) => dom,
            (true, false) => dow,
            (false, false) => dom || dow,
        }
    }

    /// The first matching local time strictly after `after`.
    fn next_local(&self, after: NaiveDateTime) -> Option<NaiveDateTime> {
        let mut t = after.with_nanosecond(0)? + chrono::Duration::seconds(1);
        let limit = after + chrono::Duration::days(366 * 5);
        while t <= limit {
            if !self.months.contains(&t.month()) {
                let (y, m) = if t.month() == 12 { (t.year() + 1, 1) } else { (t.year(), t.month() + 1) };
                t = NaiveDate::from_ymd_opt(y, m, 1)?.and_hms_opt(0, 0, 0)?;
                continue;
            }
            if !self.day_matches(t.date()) {
                t = t.date().succ_opt()?.and_hms_opt(0, 0, 0)?;
                continue;
            }
            if !self.hours.contains(&t.hour()) {
                t = t.with_minute(0)?.with_second(0)? + chrono::Duration::hours(1);
                continue;
            }
            if !self.minutes.contains(&t.minute()) {
                t = t.with_second(0)? + chrono::Duration::minutes(1);
                continue;
            }
            if !self.seconds.contains(&t.second()) {
                t += chrono::Duration::seconds(1);
                continue;
            }
            return Some(t);
        }
        None
    }

    /// `next_cron_date(schedule, after, timezone)`: the next run time, in UTC.
    pub fn next_after(&self, after: DateTime<Utc>, tz: Option<Tz>) -> Option<DateTime<Utc>> {
        let tz = tz.unwrap_or(Tz::UTC);
        let mut local = after.with_timezone(&tz).naive_local();
        loop {
            let n = self.next_local(local)?;
            // a local time skipped by a DST change does not exist: look further
            match tz.from_local_datetime(&n).earliest() {
                Some(t) => return Some(t.with_timezone(&Utc)),
                None => local = n,
            }
        }
    }
}

/// The reference's message for a schedule it cannot parse.
pub fn invalid_schedule(schedule: &str) -> String {
    format!(
        "Invalid cron schedule: '{schedule}'. Reason: Invalid cron schedule. Ensure the schedule uses the standard cron format \
         (minute hour day_of_month month day_of_week). Example: '*/5 * * * *' for every 5 minutes."
    )
}

/// An IANA timezone name, or the reference's 422 message.
pub fn parse_tz(name: Option<&str>) -> Result<Option<Tz>, String> {
    match name {
        None => Ok(None),
        Some(n) => n
            .parse::<Tz>()
            .map(Some)
            .map_err(|_| format!("Invalid timezone: '{n}'. Use IANA timezone format (e.g. 'America/New_York').")),
    }
}

/// `datetime.isoformat()` of a UTC time, as the reference prints datetimes.
pub fn iso(t: DateTime<Utc>) -> String {
    isoformat(&t.fixed_offset())
}

/// `datetime.isoformat()`: microseconds only when there are some, the offset as `+HH:MM`.
pub fn isoformat(t: &DateTime<chrono::FixedOffset>) -> String {
    let frac = if t.timestamp_subsec_micros() == 0 { "" } else { ".%6f" };
    t.format(&format!("%Y-%m-%dT%H:%M:%S{frac}%:z")).to_string()
}

pub fn parse_iso(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
}

/// The next run date of `schedule` after now, as stored on a cron.
pub fn next_run_date(schedule: &str, tz: Option<&str>) -> Result<String, String> {
    let s: Schedule = schedule.parse().map_err(|_| invalid_schedule(schedule))?;
    let tz = parse_tz(tz)?;
    s.next_after(Utc::now(), tz).map(iso).ok_or_else(|| invalid_schedule(schedule))
}

/// Fire every due cron once: create its run, then move `next_run_date` past now.
pub async fn tick(app: &App) -> crate::meta::DbResult<()> {
    let at = Utc::now();
    for cron in app.meta.cron_list().await? {
        if !cron.enabled {
            continue;
        }
        if cron.end_time.as_deref().and_then(parse_iso).is_some_and(|e| e < at) {
            continue;
        }
        if parse_iso(&cron.next_run_date).is_none_or(|n| n > at) {
            continue;
        }
        let next = cron
            .schedule
            .parse::<Schedule>()
            .ok()
            .and_then(|s| s.next_after(at, parse_tz(cron.timezone.as_deref()).ok().flatten()))
            .map(iso);
        let Some(next) = next else { continue };
        // claim the firing (another server instance may have taken it)
        if !app.meta.cron_claim(&cron.cron_id, &cron.next_run_date, &next).await? {
            continue;
        }
        fire(app, &cron).await;
    }
    Ok(())
}

/// Create the run of one due cron (the scheduler's `create_valid_run`).
async fn fire(app: &App, cron: &Cron) {
    let mut body: Map<String, Value> = cron.payload.clone();
    if cron.on_run_completed.as_deref() == Some("keep") {
        body.entry("on_completion").or_insert(json!("keep"));
    }
    // the cron's metadata under the payload's own
    let mut md = cron.metadata.clone();
    if let Some(Value::Object(p)) = body.get("metadata") {
        md.extend(p.clone());
    }
    body.insert("metadata".into(), Value::Object(md));
    if body.get("context").is_some_and(|c| c.as_object().is_some_and(|m| !m.is_empty()))
        && let Some(Value::Object(cfg)) = body.get_mut("config")
        && let Some(Value::Object(c)) = cfg.get_mut("configurable")
    {
        c.remove("cron_id");
    }
    // the run is made as the cron's user (`set_auth_ctx_for_run(user_id=cron.user_id)`)
    let auth = if app.auth.is_some() && !cron.user_id.is_empty() {
        crate::auth::ReqAuth(Some(std::sync::Arc::new(crate::auth::AuthUser::new(cron.user_id.clone()))))
    } else {
        crate::auth::ReqAuth::default()
    };
    let req = RunRequest { body, cron_id: Some(cron.cron_id.clone()), auth, headers: Map::new(), run_id: None };
    match create_run(app, cron.thread_id.as_deref(), req).await {
        Ok(c) => tracing::info!(cron_id = %cron.cron_id, run_id = %c.run.run_id, thread_id = %c.run.thread_id, "cron fired"),
        Err(e) => tracing::warn!(cron_id = %cron.cron_id, error = %e.detail, "cron run not created"),
    }
}

/// Run [`tick`] every `every` until `stop` turns true.
pub async fn scheduler(app: App, every: Duration, mut stop: tokio::sync::watch::Receiver<bool>) {
    tracing::info!(interval_s = every.as_secs_f64(), "cron scheduler started");
    loop {
        match tick(&app).await {
            Ok(()) => app.loops.beat("cron_scheduler"),
            Err(e) => app.loops.failed("cron_scheduler", e),
        }
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = crate::state::stopped(&mut stop) => break,
        }
    }
    tracing::info!("cron scheduler stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        parse_iso(s).unwrap()
    }

    #[test]
    fn datetimes_print_as_isoformat() {
        assert_eq!(iso(at("2027-01-01T00:00:00+00:00")), "2027-01-01T00:00:00+00:00");
        assert_eq!(iso(at("2027-01-01T00:00:00.5+00:00")), "2027-01-01T00:00:00.500000+00:00");
        assert_eq!(iso(at("2027-01-01T00:00:00.000001+00:00")), "2027-01-01T00:00:00.000001+00:00");
    }

    #[test]
    fn five_and_six_fields() {
        let s: Schedule = "*/5 * * * *".parse().unwrap();
        assert_eq!(iso(s.next_after(at("2026-01-01T10:02:30+00:00"), None).unwrap()), "2026-01-01T10:05:00+00:00");
        // croniter's sixth field is seconds
        let s: Schedule = "* * * * * */10".parse().unwrap();
        assert_eq!(iso(s.next_after(at("2026-01-01T10:02:31+00:00"), None).unwrap()), "2026-01-01T10:02:40+00:00");
        let s: Schedule = "0 0 1 1 *".parse().unwrap();
        assert_eq!(iso(s.next_after(at("2026-03-01T00:00:00+00:00"), None).unwrap()), "2027-01-01T00:00:00+00:00");
    }

    #[test]
    fn names_ranges_and_day_or() {
        let s: Schedule = "30 12 * * mon-fri".parse().unwrap();
        // 2026-11-21 is a Saturday
        assert_eq!(iso(s.next_after(at("2026-11-21T00:00:00+00:00"), None).unwrap()), "2026-11-23T12:30:00+00:00");
        // day 1 of the month or a Sunday, whichever comes first
        let s: Schedule = "0 0 1 * 0".parse().unwrap();
        assert_eq!(iso(s.next_after(at("2026-11-20T00:00:00+00:00"), None).unwrap()), "2026-11-22T00:00:00+00:00");
        assert!("not a cron".parse::<Schedule>().is_err());
        assert!("61 * * * *".parse::<Schedule>().is_err());
        assert_eq!("@daily".parse::<Schedule>().unwrap(), "0 0 * * *".parse::<Schedule>().unwrap());
    }

    #[test]
    fn timezone() {
        let s: Schedule = "0 9 * * *".parse().unwrap();
        let tz: Tz = "Asia/Seoul".parse().unwrap();
        // 09:00 in Seoul is 00:00 UTC; strictly after 2026-11-20 09:00 KST comes the next day
        assert_eq!(iso(s.next_after(at("2026-11-20T00:00:00+00:00"), Some(tz)).unwrap()), "2026-11-21T00:00:00+00:00");
        assert_eq!(iso(s.next_after(at("2026-11-19T23:00:00+00:00"), Some(tz)).unwrap()), "2026-11-20T00:00:00+00:00");
    }
}
