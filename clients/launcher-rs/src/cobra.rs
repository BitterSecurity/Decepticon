//! The part of the Go libraries cobra and pflag that the launcher's command
//! line uses. Its help, errors and rules for finding a command among flags are
//! what scripts and shell completions of earlier releases rely on.

mod complete;
mod completion_command;
mod execute;
mod find;
mod flags;
mod help;
#[cfg(windows)]
mod mousetrap;

use std::io::Write as _;

pub use execute::{Failure, execute};
pub use flags::Flag;

use crate::internal::platform::go;
use flags::Parsed;

/// What a command accepts besides flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Args {
    Any,
    None,
    Exact(usize),
    AtLeast(usize),
    AtMost(usize),
}

pub type Run = fn(&Invocation<'_>) -> Result<(), Failure>;

/// Completes the word that is typed last.
pub type Complete = fn(&Invocation<'_>, &str) -> (Vec<String>, Directive);

/// What the shell should do with the completions. The numbers are part of the
/// protocol of the completion scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Directive {
    Default = 0,
    NoFileComp = 4,
    FilterFileExt = 8,
}

#[derive(Debug, Clone)]
pub struct Command {
    usage: &'static str,
    aliases: &'static [&'static str],
    short: String,
    long: String,
    example: String,
    hidden: bool,
    raw_args: bool,
    plain_use_line: bool,
    args: Args,
    flags: Vec<Flag>,
    persistent: Vec<Flag>,
    exclusive: Vec<&'static [&'static str]>,
    run: Option<Run>,
    before: Option<Run>,
    complete: Option<Complete>,
    version: Option<String>,
    children: Vec<Command>,
}

impl Command {
    /// The usage line starts with the name of the command.
    pub fn new(usage: &'static str) -> Self {
        Self {
            usage,
            aliases: &[],
            short: String::new(),
            long: String::new(),
            example: String::new(),
            hidden: false,
            raw_args: false,
            plain_use_line: false,
            args: Args::Any,
            flags: Vec::new(),
            persistent: Vec::new(),
            exclusive: Vec::new(),
            run: None,
            before: None,
            complete: None,
            version: None,
            children: Vec::new(),
        }
    }

    pub fn aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    pub fn short(mut self, text: impl Into<String>) -> Self {
        self.short = text.into();
        self
    }

    pub fn long(mut self, text: impl Into<String>) -> Self {
        self.long = text.into();
        self
    }

    pub fn example(mut self, text: impl Into<String>) -> Self {
        self.example = text.into();
        self
    }

    pub fn args(mut self, args: Args) -> Self {
        self.args = args;
        self
    }

    pub fn flag(mut self, flag: Flag) -> Self {
        self.flags.push(flag);
        self
    }

    /// A flag that the subcommands have too.
    pub fn persistent_flag(mut self, flag: Flag) -> Self {
        self.persistent.push(flag);
        self
    }

    /// Flags of which only one can be given.
    pub fn exclusive(mut self, names: &'static [&'static str]) -> Self {
        self.exclusive.push(names);
        self
    }

    pub fn run(mut self, run: Run) -> Self {
        self.run = Some(run);
        self
    }

    /// Runs before this command and before each subcommand, once the arguments
    /// are known to be valid.
    pub fn before(mut self, before: Run) -> Self {
        self.before = Some(before);
        self
    }

    pub fn complete(mut self, complete: Complete) -> Self {
        self.complete = Some(complete);
        self
    }

    /// Adds `--version`, which prints this text.
    pub fn version(mut self, text: impl Into<String>) -> Self {
        self.version = Some(text.into());
        self
    }

    pub fn subcommand(mut self, command: Command) -> Self {
        self.children.push(command);
        self
    }

    pub fn name(&self) -> &'static str {
        self.usage.split(' ').next().unwrap_or(self.usage)
    }

    #[cfg(test)]
    pub fn long_and_example(&self) -> (&str, &str) {
        (&self.long, &self.example)
    }

    /// The name and the aliases.
    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        std::iter::once(self.name()).chain(self.aliases.iter().copied())
    }

    /// The subcommands, sorted by name.
    pub fn children(&self) -> Vec<&Command> {
        let mut children: Vec<&Command> = self.children.iter().collect();
        children.sort_by_key(|command| command.name());
        children
    }

    /// Fills in a missing long text or example of this command and of all
    /// commands below it. `texts` gets the command and its depth.
    pub fn describe(&mut self, texts: fn(&Command, usize) -> Option<(&'static str, &'static str)>) {
        self.describe_at(texts, 0);
    }

    fn describe_at(
        &mut self,
        texts: fn(&Command, usize) -> Option<(&'static str, &'static str)>,
        depth: usize,
    ) {
        if let Some((long, example)) = texts(self, depth) {
            if self.long.is_empty() {
                self.long = long.to_string();
            }
            if self.example.is_empty() {
                self.example = example.to_string();
            }
        }
        for child in &mut self.children {
            child.describe_at(texts, depth + 1);
        }
    }
}

/// A command and the commands above it, with the root first.
#[derive(Clone)]
struct Chain<'a>(Vec<&'a Command>);

impl<'a> Chain<'a> {
    fn command(&self) -> &'a Command {
        self.0[self.0.len() - 1]
    }

    fn root(&self) -> &'a Command {
        self.0[0]
    }

    fn path(&self) -> String {
        let names: Vec<&str> = self.0.iter().map(|command| command.name()).collect();
        names.join(" ")
    }

    fn local_flags(&self) -> impl Iterator<Item = &'a Flag> + use<'a> {
        let command = self.command();
        command.flags.iter().chain(&command.persistent)
    }

    fn inherited_flags(&self) -> Vec<&'a Flag> {
        let parents = &self.0[..self.0.len() - 1];
        parents
            .iter()
            .flat_map(|parent| &parent.persistent)
            .collect()
    }

    fn flags(&self) -> Vec<&'a Flag> {
        self.local_flags().chain(self.inherited_flags()).collect()
    }

    /// The flags that every command gets when it runs.
    fn builtin_flags(&self) -> Vec<Flag> {
        let name = self.command().name();
        let mut flags = vec![Flag::bool("help", format!("help for {name}")).short('h')];
        if self.command().version.is_some() {
            flags.push(Flag::bool("version", format!("version for {name}")).short('v'));
        }
        flags
    }

    fn exclusive(&self) -> impl Iterator<Item = &'static [&'static str]> + '_ {
        self.0
            .iter()
            .flat_map(|command| command.exclusive.iter().copied())
    }
}

/// One call of a command.
pub struct Invocation<'a> {
    chain: Chain<'a>,
    called_as: String,
    parsed: Parsed,
}

impl<'a> Invocation<'a> {
    /// The names from the root to the command, separated by spaces.
    pub fn path(&self) -> String {
        self.chain.path()
    }

    pub fn root(&self) -> &'a Command {
        self.chain.root()
    }

    pub fn args(&self) -> &[String] {
        &self.parsed.args
    }

    /// Whether the flag was given, even if with its default value.
    pub fn changed(&self, flag: &str) -> bool {
        self.parsed.changed.contains(flag)
    }

    /// A flag that this command does not have reads as `false`.
    pub fn bool(&self, flag: &str) -> bool {
        self.string(flag) == "true"
    }

    /// A flag that this command does not have reads as empty.
    pub fn string(&self, flag: &str) -> &str {
        self.parsed.values.get(flag).map_or("", String::as_str)
    }

    /// A flag that this command does not have reads as 0.
    pub fn int(&self, flag: &str) -> i64 {
        self.string(flag).parse().unwrap_or(0)
    }

    /// Parses arguments that must be valid, without running anything.
    #[cfg(test)]
    pub fn of(root: &'a Command, args: &[&str]) -> Self {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        execute::parse(find::find(root, &args)).unwrap()
    }
}

/// Cobra's `cmd.Printf`, which writes to standard error in this launcher.
pub fn print(text: &str) {
    // Output that cannot be written must not stop the launcher, as in Go.
    drop(go::stderr().write_all(text.as_bytes()));
}

/// Go's `%v` for a list of strings.
fn list(values: &[impl AsRef<str>]) -> String {
    let values: Vec<&str> = values.iter().map(AsRef::as_ref).collect();
    format!("[{}]", values.join(" "))
}
