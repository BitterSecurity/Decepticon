//! Reading times as strictly as Go does.

use std::sync::LazyLock;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use regex::Regex;

static RFC3339: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{1,2}):([0-9]{2}):([0-9]{2})(?:[.,]([0-9]+))?(?:Z|([+-])([0-9]{2}):([0-9]{2}))$",
    )
    .expect("the pattern is a constant")
});

/// `time.Parse(time.RFC3339, text)`. Unlike the reader of chrono, it takes no
/// lower-case letters and no leap seconds, but hours of one digit, a comma
/// before the fraction and offsets of up to a day.
pub fn parse_rfc3339(text: &str) -> Option<DateTime<Utc>> {
    let parts = RFC3339.captures(text)?;
    let number = |index: usize| -> Option<u32> {
        let part = parts.get(index).map_or("0", |part| part.as_str());
        part.parse().ok()
    };
    let year = i32::try_from(number(1)?).ok()?;
    let second = Some(number(6)?).filter(|second| *second < 60)?;
    let digits = parts.get(7).map_or("", |part| part.as_str());
    let nanosecond = format!("{digits:0<9}").get(..9)?.parse().ok()?;
    let time = NaiveDate::from_ymd_opt(year, number(2)?, number(3)?)?
        .and_hms_nano_opt(number(4)?, number(5)?, second, nanosecond)?
        .and_utc();
    let (hours, minutes) = (number(9)?, number(10)?);
    if hours > 24 || minutes > 60 {
        return None;
    }
    let offset = TimeDelta::minutes(i64::from(hours * 60 + minutes));
    let is_west = parts.get(8).is_some_and(|sign| sign.as_str() == "-");
    time.checked_add_signed(if is_west { offset } else { -offset })
}

#[cfg(test)]
mod tests {
    use chrono::SecondsFormat;

    use super::*;

    #[test]
    fn times_are_read_as_in_go() {
        let golden = include_str!("../../../tests/golden/platform/rfc3339.json");
        let golden: Vec<(String, Option<String>)> = serde_json::from_str(golden).unwrap();
        assert!(!golden.is_empty());
        for (text, want) in golden {
            let time = parse_rfc3339(&text);
            let time = time.map(|time| time.to_rfc3339_opts(SecondsFormat::Nanos, true));
            assert_eq!(time, want, "{text}");
        }
    }
}
