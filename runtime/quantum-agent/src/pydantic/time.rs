//! Python `datetime` fields.

use std::sync::LazyLock;

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, Timelike};
use regex::{Captures, Regex};
use serde::{Serialize, Serializer};
use serde_json::Value;

use super::Field;

/// A larger number of seconds is read as milliseconds.
const LARGEST_SECONDS: f64 = 2e10;

static DATETIME: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let time = "([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:[.,]([0-9]+))?)?";
    let offset = "(?:([Zz])|([+\u{2212}-])([0-9]{2}):?([0-9]{2}))?";
    let date = "([0-9]{4}-[0-9]{2}-[0-9]{2})";
    Regex::new(&format!(r"\A{date}(?:[Tt _]{time}{offset})?\z")).ok()
});

/// A Python `datetime`, with an offset from UTC or without one (naive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timestamp {
    local: NaiveDateTime,
    offset_minutes: Option<i32>,
}

impl Timestamp {
    fn text(&self, utc: &str) -> String {
        let format = if self.local.nanosecond() == 0 {
            "%Y-%m-%dT%H:%M:%S"
        } else {
            "%Y-%m-%dT%H:%M:%S%.6f"
        };
        let offset = match self.offset_minutes {
            None => String::new(),
            Some(0) => utc.to_owned(),
            Some(minutes) => {
                let sign = if minutes < 0 { '-' } else { '+' };
                let minutes = minutes.abs();
                format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
            }
        };
        format!("{}{offset}", self.local.format(format))
    }

    /// Python `datetime.isoformat()`.
    pub fn isoformat(&self) -> String {
        self.text("+00:00")
    }

    fn from_text(text: &str) -> Option<Self> {
        let found = DATETIME.as_ref()?.captures(text)?;
        let date = NaiveDate::parse_from_str(&found[1], "%Y-%m-%d").ok()?;
        let number = |index| number(&found, index);
        let fraction = found.get(5).map_or("", |digits| digits.as_str());
        let micros: u32 = format!("{fraction:0<6}").get(..6)?.parse().ok()?;
        let (hour, minute, second) = (number(2)?, number(3)?, number(4)?);
        // Chrono would take a leap second, which Python does not have.
        let local = date.and_hms_micro_opt(hour, minute, second, micros)?;
        let offset_minutes = match (found.get(6), found.get(7)) {
            (Some(_), _) => Some(0),
            (None, None) => None,
            (None, Some(sign)) => {
                let (hours, minutes) = (number(8)?, number(9)?);
                if hours > 23 || minutes > 59 {
                    return None;
                }
                let minutes = i32::try_from(hours * 60 + minutes).ok()?;
                Some(if sign.as_str() == "+" {
                    minutes
                } else {
                    -minutes
                })
            }
        };
        Some(Self {
            local,
            offset_minutes,
        })
    }

    /// Reads a Unix time in seconds or, when it is large, in milliseconds.
    fn from_unix(number: f64) -> Option<Self> {
        let micros_per_unit = if number.abs() > LARGEST_SECONDS {
            1_000
        } else {
            1_000_000
        };
        let whole = number.floor();
        if !(-1e15..1e15).contains(&whole) {
            return None;
        }
        // Pydantic adds the fraction's size, so -0.25 is 0.75 before the epoch.
        let fraction = (number.fract().abs() * micros_per_unit as f64).round();
        let micros = whole as i64 * micros_per_unit + fraction as i64;
        Some(Self {
            local: DateTime::from_timestamp_micros(micros)?.naive_utc(),
            offset_minutes: Some(0),
        })
    }
}

/// A captured number, or 0 when that part is absent.
fn number(found: &Captures, index: usize) -> Option<u32> {
    match found.get(index) {
        Some(digits) => digits.as_str().parse().ok(),
        None => Some(0),
    }
}

/// `1`, `+1.5`, `-.5` or `1.`, without exponent, spaces or names.
fn unix_text(text: &str) -> Option<f64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let plain = digits
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.');
    text.parse().ok().filter(|_| plain)
}

impl From<DateTime<FixedOffset>> for Timestamp {
    fn from(time: DateTime<FixedOffset>) -> Self {
        Self {
            local: time.naive_local(),
            offset_minutes: Some(time.offset().local_minus_utc() / 60),
        }
    }
}

impl Field for Timestamp {
    fn read(value: &Value) -> Result<Self, String> {
        let read = match value {
            Value::String(text) => unix_text(text)
                .and_then(Self::from_unix)
                .or_else(|| Self::from_text(text)),
            Value::Number(number) => number.as_f64().and_then(Self::from_unix),
            _ => None,
        };
        read.filter(|time| (1..=9999).contains(&time.local.year()))
            .ok_or_else(|| "Input should be a valid datetime".into())
    }
}

/// The JSON form of pydantic, which writes UTC as `Z`.
impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text("Z"))
    }
}
