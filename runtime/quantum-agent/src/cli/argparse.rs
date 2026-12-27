//! The command line rules of Python 3.13's `argparse`, for the features that
//! `decepticon-cli` uses: abbreviated options, `--name=value`, joined short
//! options, `--`, subcommands, and errors with their usual wording.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::python_value::python_repr_str as str_repr;

/// How an argument text is checked.
#[derive(Clone, Copy)]
pub enum Kind {
    Text,
    Int,
    Float,
    Choice(&'static [&'static str]),
}

/// What an option does when it is given.
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Help,
    Flag,
    /// Takes one value. All given values are kept, in order.
    Value,
}

/// One option or positional argument.
#[derive(Clone, Copy)]
pub struct Argument {
    name: &'static str,
    options: &'static [&'static str],
    action: Action,
    kind: Kind,
    required: bool,
}

impl Argument {
    pub const fn positional(name: &'static str) -> Self {
        Self {
            name,
            options: &[],
            action: Action::Value,
            kind: Kind::Text,
            required: true,
        }
    }

    pub const fn option(name: &'static str, options: &'static [&'static str]) -> Self {
        Self {
            options,
            required: false,
            ..Self::positional(name)
        }
    }

    pub const fn flag(name: &'static str, options: &'static [&'static str]) -> Self {
        Self {
            action: Action::Flag,
            ..Self::option(name, options)
        }
    }

    pub const fn kind(self, kind: Kind) -> Self {
        Self { kind, ..self }
    }

    pub const fn required(self, required: bool) -> Self {
        Self { required, ..self }
    }

    fn display(&self) -> String {
        if self.options.is_empty() {
            self.name.to_owned()
        } else {
            self.options.join("/")
        }
    }

    fn error(&self, message: &str) -> String {
        format!("argument {}: {message}", self.display())
    }

    fn check(&self, text: &str) -> Result<(), String> {
        let invalid =
            |kind: &str| Err(self.error(&format!("invalid {kind} value: {}", str_repr(text))));
        match self.kind {
            Kind::Int if int(text).is_none() => invalid("int"),
            Kind::Float if float(text).is_none() => invalid("float"),
            Kind::Choice(choices) if !choices.contains(&text) => {
                Err(self.error(&invalid_choice(text, choices)))
            }
            _ => Ok(()),
        }
    }
}

fn invalid_choice(text: &str, choices: &[&str]) -> String {
    let choices: Vec<_> = choices.iter().map(|choice| str_repr(choice)).collect();
    let (text, choices) = (str_repr(text), choices.join(", "));
    format!("invalid choice: {text} (choose from {choices})")
}

/// Removes the `_` separators that Python allows between digits.
fn digits(text: &str) -> Option<String> {
    let text = crate::python_tool::strip(text);
    let bytes = text.as_bytes();
    let digit = |at: Option<usize>| {
        at.and_then(|at| bytes.get(at))
            .is_some_and(u8::is_ascii_digit)
    };
    let separated = bytes
        .iter()
        .enumerate()
        .all(|(at, byte)| *byte != b'_' || (digit(at.checked_sub(1)) && digit(Some(at + 1))));
    separated.then(|| text.replace('_', ""))
}

/// Python `int(text)`, limited to 64 bits.
pub fn int(text: &str) -> Option<i64> {
    digits(text)?.parse().ok()
}

/// Python `float(text)`.
pub fn float(text: &str) -> Option<f64> {
    digits(text)?.parse().ok()
}

pub struct Parser {
    pub prog: &'static str,
    /// The help text, whose first paragraph is the usage.
    pub help: &'static str,
    pub arguments: &'static [Argument],
    /// The name that errors use for the subcommand, and the subcommands.
    pub commands: Option<(&'static str, &'static [(&'static str, Parser)])>,
}

/// The parsed command line.
#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    values: HashMap<&'static str, Vec<String>>,
    pub command: Option<&'static str>,
}

impl Parsed {
    /// The last value given for `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.all(name).last().map(String::as_str)
    }

    pub fn all(&self, name: &str) -> &[String] {
        self.values.get(name).map_or(&[], Vec::as_slice)
    }

    /// The names of the arguments that were given.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.values.keys().copied()
    }

    pub fn is_set(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }
}

/// Why parsing ended the program.
#[derive(Debug, PartialEq)]
pub enum Stop {
    /// The help text, for standard output.
    Help(&'static str),
    /// Usage and message, for standard error.
    Usage(String),
}

const HELP: Argument = Argument {
    action: Action::Help,
    ..Argument::flag("help", &["-h", "--help"])
};

/// One reading of an argument that looks like an option.
#[derive(Clone)]
struct Found<'a> {
    argument: Option<Argument>,
    option: String,
    /// The separator and the value written in the same argument.
    explicit: Option<(&'a str, &'a str)>,
}

struct Run<'a> {
    parser: &'static Parser,
    args: &'a [String],
    /// `A` for arguments, `O` for options and `-` for `--`.
    pattern: String,
    found: HashMap<usize, Vec<Found<'a>>>,
    positionals: Vec<Slot>,
    parsed: Parsed,
    seen: HashSet<&'static str>,
    extras: Vec<String>,
    nested_extras: Vec<String>,
}

#[derive(Clone, Copy)]
enum Slot {
    Argument(Argument),
    /// The subcommand with all the arguments after it.
    Command(&'static str, &'static [(&'static str, Parser)]),
}

impl Slot {
    fn pattern(&self) -> &'static str {
        match self {
            Self::Argument(argument) if argument.required => "(-*A-*)",
            Self::Argument(_) => "(-*A?-*)",
            Self::Command(..) => "(-*A[-AO]*)",
        }
    }
}

impl Parser {
    /// Python `parse_args`.
    pub fn parse(&'static self, args: &[String]) -> Result<Parsed, Stop> {
        let (parsed, extras) = self.parse_known(args)?;
        if extras.is_empty() {
            return Ok(parsed);
        }
        Err(self.error(&format!("unrecognized arguments: {}", extras.join(" "))))
    }

    fn error(&self, message: &str) -> Stop {
        let usage = self.help.split("\n\n").next().unwrap_or_default();
        Stop::Usage(format!("{usage}\n{}: error: {message}\n", self.prog))
    }

    fn parse_known(&'static self, args: &[String]) -> Result<(Parsed, Vec<String>), Stop> {
        let mut run = Run::new(self, args);
        run.consume_all()?;
        run.check_required()?;
        run.extras.append(&mut run.nested_extras);
        Ok((run.parsed, run.extras))
    }

    fn options(&self) -> impl Iterator<Item = (Argument, &'static str)> {
        let arguments = std::iter::once(HELP).chain(self.arguments.iter().copied());
        arguments.flat_map(|argument| argument.options.iter().map(move |name| (argument, *name)))
    }

    fn option(&self, name: &str) -> Option<Argument> {
        let mut options = self.options();
        options
            .find(|(_, option)| *option == name)
            .map(|(argument, _)| argument)
    }

    /// The options that `arg` may mean, or nothing when it is an argument.
    fn read_option<'a>(&self, arg: &'a str) -> Option<Vec<Found<'a>>> {
        let found = |argument, option: &str, explicit| {
            let option = option.to_owned();
            Found {
                argument,
                option,
                explicit,
            }
        };
        if !arg.starts_with('-') {
            return None;
        }
        if let Some(argument) = self.option(arg) {
            return Some(vec![found(Some(argument), arg, None)]);
        }
        if arg.len() == 1 {
            return None;
        }
        let split = arg.split_once('=');
        if let Some((name, value)) = split
            && let Some(argument) = self.option(name)
        {
            return Some(vec![found(Some(argument), name, Some(("=", value)))]);
        }
        let prefix = split.map_or(arg, |(name, _)| name);
        let explicit = split.map(|(_, value)| ("=", value));
        let short = if arg.starts_with("--") {
            None
        } else {
            short_option(arg)
        };
        let matches: Vec<_> = self
            .options()
            .filter_map(|(argument, name)| match short {
                Some((option, value)) if option == name => {
                    Some(found(Some(argument), name, Some(("", value))))
                }
                _ if name.starts_with(prefix) => Some(found(Some(argument), name, explicit)),
                _ => None,
            })
            .collect();
        if !matches.is_empty() {
            return Some(matches);
        }
        if is_negative_number(arg) || arg.contains(' ') {
            return None;
        }
        Some(vec![found(None, arg, None)])
    }
}

/// Splits `-xvalue` into `-x` and `value`.
fn short_option(arg: &str) -> Option<(&str, &str)> {
    let end = arg.char_indices().nth(2).map_or(arg.len(), |(at, _)| at);
    arg.split_at_checked(end)
}

fn is_negative_number(arg: &str) -> bool {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^-(?:\d+(?:_\d+)*(?:\.\d+(?:_\d+)*)?|\.\d+(?:_\d+)*)$").expect("fixed pattern")
    });
    NUMBER.is_match(arg)
}

impl<'a> Run<'a> {
    fn new(parser: &'static Parser, args: &'a [String]) -> Self {
        let mut pattern = String::new();
        let mut found = HashMap::new();
        for (at, arg) in args.iter().enumerate() {
            if pattern.contains('-') {
                pattern.push('A');
            } else if arg == "--" {
                pattern.push('-');
            } else if let Some(options) = parser.read_option(arg) {
                pattern.push('O');
                found.insert(at, options);
            } else {
                pattern.push('A');
            }
        }
        let positionals = parser.arguments.iter().copied();
        let mut positionals: Vec<_> = positionals
            .filter(|argument| argument.options.is_empty())
            .map(Slot::Argument)
            .collect();
        if let Some((name, commands)) = parser.commands {
            positionals.push(Slot::Command(name, commands));
        }
        Self {
            parser,
            args,
            pattern,
            found,
            positionals,
            parsed: Parsed::default(),
            seen: HashSet::new(),
            extras: Vec::new(),
            nested_extras: Vec::new(),
        }
    }

    fn stop(&self, message: String) -> Stop {
        self.parser.error(&message)
    }

    fn consume_all(&mut self) -> Result<(), Stop> {
        let mut at = 0;
        while let Some(next) = self.pattern[at..].find('O').map(|offset| at + offset) {
            if next > at {
                let end = self.consume_positionals(at)?;
                if end > at {
                    at = end;
                    continue;
                }
                self.extras.extend_from_slice(&self.args[at..next]);
            }
            at = self.consume_option(next)?;
        }
        let end = self.consume_positionals(at)?;
        self.extras.extend_from_slice(&self.args[end..]);
        Ok(())
    }

    fn consume_option(&mut self, at: usize) -> Result<usize, Stop> {
        let mut options = self.found.remove(&at).unwrap_or_default();
        if options.len() > 1 {
            let names: Vec<_> = options.iter().map(|found| found.option.as_str()).collect();
            let (arg, names) = (&self.args[at], names.join(", "));
            return Err(self.stop(format!("ambiguous option: {arg} could match {names}")));
        }
        let Some(found) = options.pop() else {
            return Ok(at + 1);
        };
        // A mistake in the last of several joined options is reported before
        // the first one acts.
        let mut given = Vec::new();
        let end = self.read_given(found, at, &mut given)?;
        for (argument, value) in given {
            self.take(argument, value)?;
        }
        Ok(end)
    }

    /// Collects the options in the argument at `at`, with their values, and
    /// gives the position of the next argument.
    fn read_given(
        &mut self,
        found: Found<'a>,
        at: usize,
        given: &mut Vec<(Argument, Option<String>)>,
    ) -> Result<usize, Stop> {
        let Some(argument) = found.argument else {
            self.extras.push(self.args[at].clone());
            return Ok(at + 1);
        };
        let takes_value = argument.action == Action::Value;
        let Some((separator, value)) = found.explicit else {
            if !takes_value {
                given.push((argument, None));
                return Ok(at + 1);
            }
            if !self.pattern[at + 1..].starts_with('A') {
                return Err(self.stop(argument.error("expected one argument")));
            }
            given.push((argument, Some(self.args[at + 1].clone())));
            return Ok(at + 2);
        };
        if takes_value {
            given.push((argument, Some(value.to_owned())));
            return Ok(at + 1);
        }
        let ignored = found.option.starts_with("--")
            || separator == "="
            || value.is_empty()
            || value.starts_with('-');
        if ignored {
            let message = format!("ignored explicit argument {}", str_repr(value));
            return Err(self.stop(argument.error(&message)));
        }
        given.push((argument, None));
        match self.joined_option(value) {
            Some(next) => self.read_given(next, at, given),
            None => {
                self.extras.push(format!("-{value}"));
                Ok(at + 1)
            }
        }
    }

    /// The short option that starts the rest of a joined argument.
    fn joined_option<'b>(&self, rest: &'b str) -> Option<Found<'b>> {
        let first = rest.chars().next()?;
        let option = format!("-{first}");
        let argument = self.parser.option(&option)?;
        let rest = &rest[first.len_utf8()..];
        let explicit = match rest.strip_prefix('=') {
            Some(value) => Some(("=", value)),
            None => (!rest.is_empty()).then_some(("", rest)),
        };
        Some(Found {
            argument: Some(argument),
            option,
            explicit,
        })
    }

    fn take(&mut self, argument: Argument, value: Option<String>) -> Result<(), Stop> {
        self.seen.insert(argument.name);
        if argument.action == Action::Help {
            return Err(Stop::Help(self.parser.help));
        }
        let values = self.parsed.values.entry(argument.name).or_default();
        if let Some(value) = value {
            values.push(value.clone());
            argument
                .check(&value)
                .map_err(|message| self.stop(message))?;
        }
        Ok(())
    }

    fn consume_positionals(&mut self, mut at: usize) -> Result<usize, Stop> {
        let counts = self.match_positionals(at);
        let slots: Vec<_> = self.positionals.drain(..counts.len()).collect();
        for (slot, count) in slots.into_iter().zip(counts) {
            let mut args = self.args[at..at + count].to_vec();
            let separator = self.pattern[at..at + count].find('-');
            at += count;
            match slot {
                Slot::Argument(argument) => {
                    if let Some(separator) = separator {
                        args.remove(separator);
                    }
                    if args.is_empty() {
                        self.seen.insert(argument.name);
                    }
                    for value in args {
                        self.take(argument, Some(value))?;
                    }
                }
                Slot::Command(name, commands) => {
                    if separator == Some(0) {
                        args.remove(0);
                    }
                    self.run_command(name, commands, &args)?;
                }
            }
        }
        Ok(at)
    }

    /// How many arguments each of the next positionals takes.
    fn match_positionals(&self, at: usize) -> Vec<usize> {
        let rest = &self.pattern[at..];
        for count in (1..=self.positionals.len()).rev() {
            let pattern: String = self.positionals[..count]
                .iter()
                .map(Slot::pattern)
                .collect();
            let captures = Regex::new(&format!("^{pattern}"))
                .ok()
                .and_then(|pattern| pattern.captures(rest));
            let Some(captures) = captures else {
                continue;
            };
            let mut counts: Vec<_> = captures
                .iter()
                .skip(1)
                .flatten()
                .map(|group| group.len())
                .collect();
            if rest[captures[0].len()..].starts_with('O') {
                while counts.last() == Some(&0) {
                    counts.pop();
                }
            }
            return counts;
        }
        Vec::new()
    }

    fn run_command(
        &mut self,
        name: &'static str,
        commands: &'static [(&'static str, Parser)],
        args: &[String],
    ) -> Result<(), Stop> {
        self.seen.insert(name);
        let Some((given, rest)) = args.split_first() else {
            return Ok(());
        };
        let Some((command, parser)) = commands.iter().find(|(command, _)| command == given) else {
            let names: Vec<_> = commands.iter().map(|(command, _)| *command).collect();
            let message = invalid_choice(given, &names);
            return Err(self.stop(format!("argument {name}: {message}")));
        };
        let (parsed, mut extras) = parser.parse_known(rest)?;
        self.parsed.values.extend(parsed.values);
        self.parsed.command = Some(command);
        self.nested_extras.append(&mut extras);
        Ok(())
    }

    fn check_required(&self) -> Result<(), Stop> {
        let arguments = self.parser.arguments.iter();
        let mut missing: Vec<_> = arguments
            .filter(|argument| argument.required && !self.seen.contains(argument.name))
            .map(Argument::display)
            .collect();
        if let Some((name, _)) = self.parser.commands
            && !self.seen.contains(name)
        {
            missing.push(name.to_owned());
        }
        if missing.is_empty() {
            return Ok(());
        }
        let missing = missing.join(", ");
        Err(self.stop(format!("the following arguments are required: {missing}")))
    }
}
