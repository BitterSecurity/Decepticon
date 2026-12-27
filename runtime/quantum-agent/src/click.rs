//! The command line rules of Python's `click`, for commands that only have
//! long options.

use std::collections::HashMap;

/// The options of one command.
pub(crate) struct Command {
    pub(crate) name: &'static str,
    /// Names an unknown option as the `click` inside recent `typer` does.
    pub(crate) typer: bool,
    /// Options that take a value.
    pub(crate) values: &'static [&'static str],
    /// Options that also have a `--no-` form.
    pub(crate) switches: &'static [&'static str],
}

/// The options that were given; the last one of each counts.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Given {
    pub(crate) help: bool,
    values: HashMap<&'static str, String>,
    switches: HashMap<&'static str, bool>,
}

impl Given {
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    pub(crate) fn is_on(&self, name: &str) -> bool {
        self.switches.get(name).copied().unwrap_or(false)
    }
}

impl Command {
    /// The text for standard error when the command line cannot be used.
    pub(crate) fn usage(&self, message: &str) -> String {
        let name = self.name;
        format!("Usage: {name} [OPTIONS]\nTry '{name} --help' for help.\nError: {message}\n")
    }

    pub(crate) fn parse(&self, args: &[String]) -> Result<Given, String> {
        let mut given = Given::default();
        let mut extra = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                extra.extend(args.by_ref().map(String::as_str));
            } else if !arg.starts_with('-') || arg == "-" {
                extra.push(arg);
            } else {
                self.read_option(arg, &mut args, &mut given)?;
            }
        }
        if !given.help && !extra.is_empty() {
            let extra = extra.join(" ");
            return Err(format!("Got unexpected extra argument(s) ({extra})"));
        }
        Ok(given)
    }

    fn read_option<'a>(
        &self,
        arg: &str,
        rest: &mut impl Iterator<Item = &'a String>,
        given: &mut Given,
    ) -> Result<(), String> {
        let (name, joined) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg, None),
        };
        if let Some(option) = self.values.iter().find(|option| **option == name) {
            let value = joined.or_else(|| rest.next().cloned());
            let value = value.ok_or_else(|| format!("Option '{name}' requires an argument."))?;
            given.values.insert(option, value);
            return Ok(());
        }
        let positive = name.strip_prefix("--no-").map(|name| format!("--{name}"));
        let switch = |name: &str| self.switches.iter().find(|option| **option == name);
        let found = match (switch(name), positive.as_deref().and_then(switch)) {
            (Some(option), _) => Some((*option, true)),
            (None, Some(option)) => Some((*option, false)),
            _ => None,
        };
        if found.is_none() && name != "--help" {
            return Err(self.unknown(name));
        }
        if joined.is_some() {
            return Err(format!("Option '{name}' does not take a value."));
        }
        match found {
            Some((option, on)) => {
                given.switches.insert(option, on);
            }
            None => given.help = true,
        }
        Ok(())
    }

    fn unknown(&self, name: &str) -> String {
        let shown = if name.starts_with("--") {
            usize::MAX
        } else {
            2
        };
        let name: String = name.chars().take(shown).collect();
        if self.typer {
            format!("No such option: {name}")
        } else {
            format!("No such option '{name}'.")
        }
    }
}
