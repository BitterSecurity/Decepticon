//! Log lines on stderr, with the two settings that Python's
//! `decepticon_core.utils.logging` reads:
//!
//! - `DECEPTICON_LOG_LEVEL`: `DEBUG`, `INFO` (default), `WARNING` or `ERROR`
//! - `DECEPTICON_LOG_FORMAT`: `text` (default) or `json`, one object per line

use std::fmt::Display;
use std::io::Write;
use std::sync::LazyLock;

use chrono::{DateTime, Local, TimeZone};
use serde_json::{Map, Value, json};

use crate::python_json::dumps;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
            Self::Critical => "CRITICAL",
        }
    }

    /// The level that Python's `setLevel` takes under this name.
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "DEBUG" => Self::Debug,
            "INFO" => Self::Info,
            // Without a level of its own, a logger has the root logger's WARNING.
            "WARNING" | "WARN" | "NOTSET" => Self::Warning,
            "ERROR" => Self::Error,
            "CRITICAL" | "FATAL" => Self::Critical,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogConfig {
    pub level: Level,
    pub json: bool,
}

impl LogConfig {
    /// Python raises on a level it does not know. A log setting must not stop
    /// a run, so here the default level stays.
    fn from_values(level: Option<&str>, format: Option<&str>) -> Self {
        Self {
            level: level.and_then(Level::parse).unwrap_or(Level::Info),
            json: format.is_some_and(|format| format.to_lowercase() == "json"),
        }
    }

    fn from_environment() -> Self {
        let value = |name| std::env::var(name).ok();
        Self::from_values(
            value("DECEPTICON_LOG_LEVEL").as_deref(),
            value("DECEPTICON_LOG_FORMAT").as_deref(),
        )
    }

    /// One line for a record, without its line end, or `None` below the level.
    pub fn render<Tz: TimeZone>(
        &self,
        at: &DateTime<Tz>,
        level: Level,
        logger: &str,
        message: &str,
        extra: &Map<String, Value>,
    ) -> Option<String>
    where
        Tz::Offset: Display,
    {
        if level < self.level {
            return None;
        }
        if !self.json {
            let time = at.format("%Y-%m-%d %H:%M:%S");
            let millis = at.timestamp_subsec_millis();
            let name = level.name();
            return Some(format!("{time},{millis:03} {name:<7} {logger}: {message}"));
        }
        let mut record = json!({
            "ts": at.format("%Y-%m-%dT%H:%M:%S%z").to_string(),
            "level": level.name(),
            "logger": logger,
            "msg": message,
        });
        for (key, value) in extra.iter().filter(|(key, _)| !key.starts_with('_')) {
            record[key.as_str()] = value.clone();
        }
        Some(dumps(&record))
    }
}

/// A logger under the `decepticon` name.
#[derive(Clone, Copy, Debug)]
pub struct Logger(&'static str);

pub const fn logger(name: &'static str) -> Logger {
    Logger(name)
}

impl Logger {
    pub fn log(self, level: Level, message: &str, extra: &Map<String, Value>) {
        static CONFIG: LazyLock<LogConfig> = LazyLock::new(LogConfig::from_environment);
        let name = format!("decepticon.{}", self.0);
        if let Some(line) = CONFIG.render(&Local::now(), level, &name, message, extra) {
            // As in Python, a closed stderr does not stop the caller.
            drop(writeln!(std::io::stderr().lock(), "{line}"));
        }
    }

    pub fn info(self, message: &str) {
        self.log(Level::Info, message, &Map::new());
    }

    pub fn warning(self, message: &str) {
        self.log(Level::Warning, message, &Map::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::recon_replay::each_unit;

    const UNITS: &str = include_str!("../fixtures/parity-units/internals_runtime.json");

    #[test]
    fn lines_match_recorded_python_records() {
        each_unit(UNITS, "log_line", |args, expected| {
            let config = LogConfig::from_values(args[0].as_str(), args[1].as_str());
            let at = DateTime::parse_from_rfc3339("2026-01-02T03:04:05.006+00:00").unwrap();
            let level = Level::parse(args[2].as_str().unwrap()).unwrap();
            let line = config.render(
                &at,
                level,
                "decepticon.test",
                args[3].as_str().unwrap(),
                args[4].as_object().unwrap(),
            );
            assert_eq!(json!(line), *expected, "{args:?}");
        });
    }

    #[test]
    fn an_unknown_level_keeps_the_default() {
        assert_eq!(
            LogConfig::from_values(Some("info"), None).level,
            Level::Info
        );
        assert_eq!(
            LogConfig::from_values(Some("loud"), None).level,
            Level::Info
        );
    }
}
