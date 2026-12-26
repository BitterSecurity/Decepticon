use std::fmt;

use crate::internal::platform::go::{Error, Output};

pub const NOT_INSTALLED: &str =
    "infracontrol: service is not installed; run `decepticon infracontrol install` first";

/// Go's `fmt.Errorf("context: %w", err)` for a cause of any type.
pub fn wrap(context: &str, cause: impl fmt::Display) -> Error {
    Error::new(format!("{context}: {cause}"))
}

/// Success, or `what: <error>: <trimmed output>` as every manager call reports it.
pub fn check_output(output: &Output, what: &str) -> Result<(), Error> {
    output.result.as_ref().map(|_| ()).map_err(|error| {
        let printed = String::from_utf8_lossy(&output.stdout);
        Error::new(format!("{what}: {error}: {}", printed.trim()))
    })
}
