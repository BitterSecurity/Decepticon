//! Parse OS arguments without opening files or connecting to a database.
use std::ffi::OsString;

pub(super) const USAGE: &str =
    "usage: quantum_checkpoint_backup [-h] {backup,inspect,validate,restore} SOURCE [TARGET]";
pub(super) enum Action {
    Inspect(OsString),
    Backup(OsString, OsString),
    Validate(OsString, OsString),
    Restore(OsString, OsString),
}

pub(super) fn parse_args(
    args: impl IntoIterator<Item = OsString>,
) -> Result<Option<Action>, String> {
    let mut operands = Vec::new();
    let mut options = true;
    for arg in args {
        if options {
            match arg.as_encoded_bytes() {
                b"-h" | b"--help" => return Ok(None),
                b"--" => {
                    options = false;
                    continue;
                }
                bytes if bytes.len() > 1 && bytes.starts_with(b"-") => {
                    return Err(format!("unrecognized option {arg:?}"));
                }
                _ => {}
            }
        }
        operands.push(arg);
    }
    match operands.as_slice() {
        [a, s] if a == "inspect" => Ok(Some(Action::Inspect(s.clone()))),
        [a, s, t] if a == "backup" => Ok(Some(Action::Backup(s.clone(), t.clone()))),
        [a, s, t] if a == "validate" => Ok(Some(Action::Validate(s.clone(), t.clone()))),
        [a, s, t] if a == "restore" => Ok(Some(Action::Restore(s.clone(), t.clone()))),
        [] => Err("expected ACTION SOURCE [TARGET]".to_owned()),
        [a, ..] => Err(format!("invalid operands for {a:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_is_an_operand_after_the_separator() {
        assert!(
            parse_args(["inspect".into(), "--help".into()])
                .unwrap()
                .is_none()
        );
        let Some(Action::Inspect(path)) =
            parse_args(["inspect".into(), "--".into(), "--help".into()]).unwrap()
        else {
            panic!("expected inspect");
        };
        assert_eq!(path, "--help");
    }

    #[test]
    fn invalid_arity_omits_database_arguments() {
        let error = parse_args([
            "restore".into(),
            "snapshot".into(),
            "private-target".into(),
            "extra".into(),
        ])
        .err();
        assert_eq!(error.as_deref(), Some("invalid operands for \"restore\""));
    }
}
