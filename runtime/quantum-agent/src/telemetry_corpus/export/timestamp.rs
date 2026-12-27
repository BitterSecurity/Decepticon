//! Python's `strptime` for the timestamps that PostHog sends.

use std::sync::LazyLock;

use chrono::{NaiveDate, NaiveDateTime, TimeDelta};
use regex::{Captures, Regex};

const DATE: &str = r"(\d{4})-(1[0-2]|0[1-9]|[1-9])-(3[01]|[12]\d|0[1-9]|[1-9]| [1-9])";
const TIME: &str = r"(2[0-3]|[01]\d|\d):([0-5]\d|\d):(6[01]|[0-5]\d|\d)";
/// The group is the hours of the offset.
const ZONE: &str = r"(?:[+-](\d\d)(?::[0-5]\d(?::[0-5]\d(?:\.\d{1,6})?)?|[0-5]\d(?:[0-5]\d(?:\.\d{1,6})?)?)|(?-i:Z))";

/// `%Y-%m-%dT%H:%M:%S.%f%z`, `%Y-%m-%dT%H:%M:%S%z` and `%Y-%m-%d %H:%M:%S`.
static FORMATS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        format!(r"(?i-u)^{DATE}T{TIME}(?:\.(\d{{1,6}}))?{ZONE}$"),
        format!(r"(?-u)^{DATE}[\s\x1c-\x1f]+{TIME}$"),
    ]
    .map(|pattern| Regex::new(&pattern).expect("static timestamp regex"))
});

/// The timestamp one millisecond later, without its offset. A text in no known
/// format comes back as it is.
pub(in crate::telemetry_corpus) fn bump_ms(text: &str) -> String {
    FORMATS
        .iter()
        .find_map(|format| moment(&format.captures(text)?))
        .and_then(|moment| moment.checked_add_signed(TimeDelta::milliseconds(1)))
        .map_or_else(
            || text.to_owned(),
            |moment| moment.format("%Y-%m-%d %H:%M:%S%.6f").to_string(),
        )
}

fn moment(found: &Captures<'_>) -> Option<NaiveDateTime> {
    let number = |group: usize| found.get(group)?.as_str().trim().parse::<u32>().ok();
    if found.get(8).is_some() && number(8)? >= 24 {
        return None;
    }
    let micros = match found.get(7) {
        Some(digits) => format!("{:0<6}", digits.as_str()).parse().ok()?,
        None => 0,
    };
    let year = i32::try_from(number(1)?).ok().filter(|year| *year > 0)?;
    NaiveDate::from_ymd_opt(year, number(2)?, number(3)?)?.and_hms_micro_opt(
        number(4)?,
        number(5)?,
        number(6)?,
        micros,
    )
}
