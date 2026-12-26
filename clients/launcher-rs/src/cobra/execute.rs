use std::io::Write;

use super::complete::{child_names, complete_command};
use super::completion_command::completion_command;
use super::find::{Found, find};
use super::{Args, Chain, Command, Directive, Flag, Invocation, Parsed, list};
use crate::internal::platform::go::{Error, quote};
use crate::internal::ui;

/// Why a command did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Error(Error),
    /// The command already told the user.
    Reported,
}

impl From<Error> for Failure {
    fn from(err: Error) -> Self {
        Self::Error(err)
    }
}

/// Runs the command that the arguments name. A failure comes with the names
/// from the root to that command.
pub fn execute(root: Command, args: &[String]) -> Result<(), (String, Failure)> {
    #[cfg(windows)]
    super::mousetrap::check();
    let root = with_builtins(root, args);
    let found = find(&root, args);
    let path = found.chain.path();
    call(found).map_err(|failure| (path, failure))
}

pub(super) fn with_builtins(root: Command, args: &[String]) -> Command {
    let program = root.name();
    let root = root.subcommand(help_command(program));
    let answering = root.clone().subcommand(complete_command());
    // Only a request for completions makes this command appear.
    let requested = find(&answering, args).chain.command().raw_args;
    let root = if requested { answering } else { root };
    root.subcommand(completion_command(program))
}

fn help_command(program: &str) -> Command {
    Command::new("help [command]")
        .short("Help about any command")
        .long(format!(
            "Help provides help for any command in the application.\n\
             Simply type {program} help [path to command] for full details."
        ))
        .run(|call| {
            find(call.root(), call.args()).chain.print_help();
            Ok(())
        })
        .complete(|call, word| {
            let found = find(call.root(), call.args());
            let names = child_names(found.chain.command(), word);
            (names, Directive::NoFileComp)
        })
}

impl Chain<'_> {
    fn print_help(&self) {
        ui::printf(&self.help());
    }
}

/// Writes to standard output without styling.
pub(super) fn print(text: &str) {
    // A closed standard output must not stop the launcher, as in Go.
    let _ = std::io::stdout().write_all(text.as_bytes());
}

pub(super) fn parse(found: Found<'_>) -> Result<Invocation<'_>, Error> {
    let builtin = found.chain.builtin_flags();
    let flags: Vec<&Flag> = found.chain.flags().into_iter().chain(&builtin).collect();
    let mut parsed = Parsed::new(&flags);
    if found.chain.command().raw_args {
        parsed.args = found.args;
    } else {
        parsed.parse(&flags, &found.args)?;
    }
    Ok(Invocation {
        chain: found.chain,
        called_as: found.called_as,
        parsed,
    })
}

fn call(found: Found<'_>) -> Result<(), Failure> {
    let call = parse(found)?;
    let command = call.chain.command();
    if call.bool("help") {
        call.chain.print_help();
        return Ok(());
    }
    if let Some(version) = command.version.as_deref().filter(|_| call.bool("version")) {
        print(version);
        return Ok(());
    }
    let Some(run) = command.run else {
        call.chain.print_help();
        return Ok(());
    };
    check_args(&call)?;
    if let Some(before) = call.chain.0.iter().rev().find_map(|command| command.before) {
        before(&call)?;
    }
    check_exclusive(&call)?;
    run(&call)
}

fn check_args(call: &Invocation<'_>) -> Result<(), Error> {
    let args = call.args();
    let count = args.len();
    let text = match call.chain.command().args {
        Args::None if count > 0 => {
            let (word, path) = (quote(&args[0]), quote(&call.path()));
            format!("unknown command {word} for {path}")
        }
        Args::Exact(want) if count != want => format!("accepts {want} arg(s), received {count}"),
        Args::AtLeast(want) if count < want => {
            format!("requires at least {want} arg(s), only received {count}")
        }
        Args::AtMost(want) if count > want => {
            format!("accepts at most {want} arg(s), received {count}")
        }
        _ => return Ok(()),
    };
    Err(Error::new(text))
}

fn check_exclusive(call: &Invocation<'_>) -> Result<(), Error> {
    for group in call.chain.exclusive() {
        let given = group.iter().copied().filter(|name| call.changed(name));
        let mut given: Vec<&str> = given.collect();
        if given.len() > 1 {
            given.sort_unstable();
            let (group, given) = (list(group), list(&given));
            return Err(Error::new(format!(
                "if any flags in the group {group} are set none of the others can be; {given} were all set"
            )));
        }
    }
    Ok(())
}
