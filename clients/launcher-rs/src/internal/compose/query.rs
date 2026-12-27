use serde_json::value::RawValue;

use super::{Compose, all_profiles, strings};
use crate::internal::platform::go::{Command, Context, Error, ErrorKind, Result};
use crate::internal::platform::gojson::{self, RawMessage};

impl Compose {
    fn query(&self, args: &[String]) -> Result<Vec<u8>> {
        let output = Command::new(&self.runtime.bin, &self.with_base(args))
            .env(self.compose_env()?)
            .output(&Context::background());
        let Err(err) = &output.result else {
            return Ok(output.stdout);
        };
        let err = err.clone().wrap(self.label(&args.join(" ")));
        if !matches!(err.kind(), ErrorKind::Exit(_)) {
            return Err(err);
        }
        let message = format!("{err}: {}", output.exit_stderr().trim());
        Err(Error::with_kind(err.kind(), message))
    }

    /// Includes services behind profiles and those of overlays.
    pub fn service_names(&self) -> Result<Vec<String>> {
        let mut args = all_profiles();
        args.extend(strings(&["config", "--services"]));
        let output = self.query(&args)?;
        let names = String::from_utf8_lossy(&output)
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect();
        Ok(names)
    }

    /// The JSON object of each container, as Compose wrote it.
    pub fn ps_json(&self) -> Result<Vec<String>> {
        parse_ps_rows(&self.query(&strings(&["ps", "--format", "json"]))?)
    }
}

/// Compose versions print either one object per line or one array.
pub(super) fn parse_ps_rows(output: &[u8]) -> Result<Vec<String>> {
    let output = output.trim_ascii();
    if output.first() == Some(&b'[') {
        return parse_ps_array(output);
    }
    output
        .split(|&byte| byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|line| !line.is_empty())
        .map(|line| {
            if line[0] != b'{' || gojson::unmarshal::<RawMessage>(line).is_err() {
                return Err(Error::new("parse Compose ps JSON row: invalid object"));
            }
            Ok(String::from_utf8_lossy(line).into_owned())
        })
        .collect()
}

fn parse_ps_array(output: &[u8]) -> Result<Vec<String>> {
    const WHAT: &str = "parse Compose ps JSON array";
    // Checked first for Go's error text; the other parser keeps each row's text.
    gojson::unmarshal::<Vec<RawMessage>>(output).map_err(|err| err.wrap(WHAT))?;
    let text = String::from_utf8_lossy(output);
    let rows: Vec<&RawValue> =
        serde_json::from_str(&text).map_err(|err| Error::new(err.to_string()).wrap(WHAT))?;
    if rows.iter().any(|row| !row.get().starts_with('{')) {
        return Err(Error::new(format!("{WHAT}: expected objects")));
    }
    Ok(rows.iter().map(|row| row.get().to_string()).collect())
}
