use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use crate::internal::platform::go::{Error, Result, quote};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    String,
    Int,
}

#[derive(Debug, Clone)]
pub struct Flag {
    pub(super) name: &'static str,
    pub(super) short: Option<char>,
    kind: Kind,
    default: String,
    pub(super) usage: Cow<'static, str>,
    /// The value of the flag when none is given with `=`.
    pub(super) implied: Option<&'static str>,
    pub(super) extensions: &'static [&'static str],
}

impl Flag {
    fn new(name: &'static str, kind: Kind, default: String, usage: Cow<'static, str>) -> Self {
        Self {
            name,
            short: None,
            kind,
            default,
            usage,
            implied: None,
            extensions: &[],
        }
    }

    pub fn bool(name: &'static str, usage: impl Into<Cow<'static, str>>) -> Self {
        Self::new(name, Kind::Bool, "false".to_string(), usage.into()).implied("true")
    }

    pub fn string(name: &'static str, default: &str, usage: &'static str) -> Self {
        Self::new(name, Kind::String, default.to_string(), usage.into())
    }

    pub fn int(name: &'static str, default: i64, usage: &'static str) -> Self {
        Self::new(name, Kind::Int, default.to_string(), usage.into())
    }

    pub fn short(mut self, letter: char) -> Self {
        self.short = Some(letter);
        self
    }

    /// Makes the value optional: `--flag` alone means this one.
    pub fn implied(mut self, value: &'static str) -> Self {
        self.implied = Some(value);
        self
    }

    /// Completes the value with the names of files that end like this.
    pub fn file_extensions(mut self, extensions: &'static [&'static str]) -> Self {
        self.extensions = extensions;
        self
    }

    /// The left column of the help.
    fn label(&self) -> String {
        let name = match self.short {
            Some(letter) => format!("  -{letter}, --{}", self.name),
            None => format!("      --{}", self.name),
        };
        match (self.kind, self.implied) {
            (Kind::Bool, _) => name,
            (Kind::Int, _) => format!("{name} int"),
            (Kind::String, None) => format!("{name} string"),
            (Kind::String, Some(value)) => format!("{name} string[=\"{value}\"]"),
        }
    }

    fn default_note(&self) -> String {
        match (self.kind, self.default.as_str()) {
            (Kind::Bool, "false") | (Kind::String, "") | (Kind::Int, "0") => String::new(),
            (Kind::String, value) => format!(" (default {})", quote(value)),
            (_, value) => format!(" (default {value})"),
        }
    }

    /// The value in its usual form.
    fn accept(&self, value: &str) -> Result<String> {
        let parsed = match self.kind {
            Kind::String => return Ok(value.to_string()),
            Kind::Bool => parse_bool(value).map(|value| value.to_string()),
            Kind::Int => parse_int(value).map(|value| value.to_string()),
        };
        parsed.map_err(|cause| {
            let short = self.short.map(|letter| format!("-{letter}, "));
            let name = format!("{}--{}", short.unwrap_or_default(), self.name);
            let (value, name) = (quote(value), quote(&name));
            Error::new(format!("invalid argument {value} for {name} flag: {cause}"))
        })
    }
}

fn parse_bool(text: &str) -> std::result::Result<bool, String> {
    match text {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(false),
        _ => Err(format!(
            "strconv.ParseBool: parsing {}: invalid syntax",
            quote(text)
        )),
    }
}

/// `strconv.ParseInt` with base 0: a prefix decides the base, and then `_` can
/// separate digits.
fn parse_int(text: &str) -> std::result::Result<i64, String> {
    let failed = |what| format!("strconv.ParseInt: parsing {}: {what}", quote(text));
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let lower = digits.to_ascii_lowercase();
    let (radix, rest) = match lower.as_bytes() {
        [b'0', b'x', ..] => (16, &lower[2..]),
        [b'0', b'b', ..] => (2, &lower[2..]),
        [b'0', b'o', ..] => (8, &lower[2..]),
        [b'0', _, ..] => (8, &lower[1..]),
        _ => (10, lower.as_str()),
    };
    // One `_` can also follow the prefix.
    let groups = match rest.len() < lower.len() {
        true => rest.strip_prefix('_').unwrap_or(rest),
        false => rest,
    };
    let is_number = |group: &str| !group.is_empty() && group.chars().all(|c| c.is_digit(radix));
    if !groups.split('_').all(is_number) {
        return Err(failed("invalid syntax"));
    }
    let number = i128::from_str_radix(&groups.replace('_', ""), radix);
    let number = number.map_err(|_| failed("value out of range"))?;
    let signed = if text.starts_with('-') {
        -number
    } else {
        number
    };
    i64::try_from(signed).map_err(|_| failed("value out of range"))
}

pub(super) fn sorted<'a>(flags: impl IntoIterator<Item = &'a Flag>) -> Vec<&'a Flag> {
    let mut flags: Vec<&Flag> = flags.into_iter().collect();
    flags.sort_by_key(|flag| flag.name);
    flags
}

/// The table of flags in a help text.
pub(super) fn usages(flags: &[&Flag]) -> String {
    let rows: Vec<(String, &Flag)> = flags.iter().map(|flag| (flag.label(), *flag)).collect();
    let width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0);
    let lines = rows.iter().map(|(label, flag)| {
        let usage = format!("{}{}", flag.usage, flag.default_note());
        format!("{label:width$}   {usage}\n")
    });
    lines.collect()
}

/// Go's `%q` for the byte that names a flag.
fn quote_letter(byte: u8) -> String {
    match byte {
        b'"' => "'\"'".to_string(),
        b'\'' => "'\\''".to_string(),
        _ => {
            let quoted = quote(&char::from(byte).to_string());
            format!("'{}'", quoted.trim_matches('"'))
        }
    }
}

/// The values of all flags, and the arguments that are none.
#[derive(Debug, Clone, Default)]
pub(super) struct Parsed {
    pub values: BTreeMap<&'static str, String>,
    pub changed: BTreeSet<&'static str>,
    pub args: Vec<String>,
}

type Rest<'a> = std::slice::Iter<'a, String>;

impl Parsed {
    pub fn new(flags: &[&Flag]) -> Self {
        let values = flags.iter().map(|flag| (flag.name, flag.default.clone()));
        Self {
            values: values.collect(),
            ..Self::default()
        }
    }

    fn set(&mut self, flag: &Flag, value: &str) -> Result<()> {
        self.values.insert(flag.name, flag.accept(value)?);
        self.changed.insert(flag.name);
        Ok(())
    }

    /// Flags can come before, between and after the arguments.
    pub fn parse(&mut self, flags: &[&Flag], args: &[String]) -> Result<()> {
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if arg == "--" {
                self.args.extend(rest.cloned());
                break;
            } else if let Some(name) = arg.strip_prefix("--") {
                self.parse_long(flags, name, &mut rest)?;
            } else if let Some(letters) = arg.strip_prefix('-').filter(|l| !l.is_empty()) {
                self.parse_short(flags, letters, &mut rest)?;
            } else {
                self.args.push(arg.clone());
            }
        }
        Ok(())
    }

    fn parse_long(&mut self, flags: &[&Flag], text: &str, rest: &mut Rest<'_>) -> Result<()> {
        if text.starts_with(['-', '=']) {
            return Err(Error::new(format!("bad flag syntax: --{text}")));
        }
        let (name, value) = match text.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (text, None),
        };
        let flag = flags
            .iter()
            .find(|flag| flag.name == name)
            .ok_or_else(|| Error::new(format!("unknown flag: --{name}")))?;
        let value = value
            .or(flag.implied)
            .or_else(|| rest.next().map(String::as_str))
            .ok_or_else(|| Error::new(format!("flag needs an argument: --{name}")))?;
        self.set(flag, value)
    }

    /// Several letters can share one `-`; the last can have a value.
    fn parse_short(
        &mut self,
        flags: &[&Flag],
        mut letters: &str,
        rest: &mut Rest<'_>,
    ) -> Result<()> {
        // Go ignores the flags of its test programs.
        while !letters.is_empty() && !letters.starts_with("test.") {
            let byte = letters.as_bytes()[0];
            let failed = |what| {
                let letter = quote_letter(byte);
                Error::new(format!("{what}: {letter} in -{letters}"))
            };
            let named = |flag: &&&Flag| byte.is_ascii() && flag.short == Some(char::from(byte));
            let flag = flags
                .iter()
                .find(named)
                .ok_or_else(|| failed("unknown shorthand flag"))?;
            let others = &letters[1..];
            let attached = others.strip_prefix('=').filter(|value| !value.is_empty());
            if let (None, Some(value)) = (attached, flag.implied) {
                self.set(flag, value)?;
                letters = others;
                continue;
            }
            let value = attached
                .or(Some(others).filter(|others| !others.is_empty()))
                .or_else(|| rest.next().map(String::as_str))
                .ok_or_else(|| failed("flag needs an argument"))?;
            return self.set(flag, value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_as_in_go() {
        let golden = include_str!("../../tests/golden/cobra/integers.json");
        let golden: Vec<(String, String)> = serde_json::from_str(golden).unwrap();
        assert!(!golden.is_empty());
        for (text, want) in golden {
            let got = parse_int(&text).map_or_else(|err| err, |number| number.to_string());
            assert_eq!(got, want, "{text}");
        }
    }
}
