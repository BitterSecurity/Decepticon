//! The hidden command that the shell's completion script calls for each word.

use std::io::Write;

use super::find::find;
use super::flags::sorted;
use super::{Args, Command, Directive, Failure, Flag, Invocation, Parsed, list};
use crate::internal::platform::go;
use crate::internal::ui::print_raw;

const WITHOUT_DESCRIPTIONS: &str = "__completeNoDesc";

pub(super) fn complete_command() -> Command {
    let mut command = Command::new("__complete [command-line]")
        .aliases(&[WITHOUT_DESCRIPTIONS])
        .short("Request shell completion choices for the specified command-line")
        .long(
            "__complete is a special command that is used by the shell completion logic\n\
             to request completion choices for the specified command-line.",
        )
        .args(Args::AtLeast(1))
        .run(run);
    command.hidden = true;
    command.raw_args = true;
    command.plain_use_line = true;
    command
}

fn run(call: &Invocation<'_>) -> Result<(), Failure> {
    let (names, directive) = completions(call.root(), call.args()).unwrap_or_else(|message| {
        report(&message);
        (Vec::new(), Directive::Default)
    });
    let plain = call.called_as == WITHOUT_DESCRIPTIONS || !wants_descriptions(call);
    for name in names {
        let end = if plain { ['\t', '\n'] } else { ['\n', '\n'] };
        let shown = name.split(end).next().unwrap_or_default();
        print_raw(&format!("{}\n", shown.trim()));
    }
    print_raw(&format!(":{}\n", directive as u8));
    super::print(&format!(
        "Completion ended with directive: ShellCompDirective{directive:?}\n"
    ));
    Ok(())
}

fn wants_descriptions(call: &Invocation<'_>) -> bool {
    let own = format!("{}_COMPLETION_DESCRIPTIONS", call.root().name());
    let value = match go::getenv(&own.to_uppercase()) {
        value if value.is_empty() => go::getenv("COBRA_COMPLETION_DESCRIPTIONS"),
        value => value,
    };
    !matches!(
        value.as_str(),
        "0" | "f" | "F" | "FALSE" | "false" | "False"
    )
}

/// Tells the user, and the log that the completion scripts share.
fn report(message: &str) {
    let line = format!("[Debug] [Error] {message}\n");
    let log = go::getenv("BASH_COMP_DEBUG_FILE");
    if !log.is_empty() {
        let file = std::fs::File::options().append(true).create(true).open(log);
        // The log only helps whoever set the variable.
        let _ = file.and_then(|mut file| file.write_all(line.as_bytes()));
    }
    super::print(&line);
}

type Completions = (Vec<String>, Directive);

fn completions(root: &Command, args: &[String]) -> Result<Completions, String> {
    let Some((word, before)) = args.split_last() else {
        return Ok((Vec::new(), Directive::Default));
    };
    let found = find(root, before);
    let chain = found.chain;
    let builtin = chain.builtin_flags();
    let flags: Vec<&Flag> = chain.flags().into_iter().chain(&builtin).collect();
    let last = LastWord::new(&flags, &found.args, word);

    let mut parsed = Parsed::new(&flags);
    parsed.parse(&flags, &last.args).map_err(|err| {
        let args = list(&last.args);
        format!("Error while parsing flags from args {args}: {err}")
    })?;
    let only_words = is_after_dashes(&flags, &last.args, parsed.args.len());
    if let Some(name) = last.unknown.filter(|_| !only_words) {
        let command = chain.command().name();
        return Err(format!(
            "Subcommand '{command}' does not support flag '{name}'"
        ));
    }
    if parsed.changed.contains("help") || parsed.changed.contains("version") {
        return Ok((Vec::new(), Directive::NoFileComp));
    }
    let call = Invocation {
        chain,
        called_as: found.called_as,
        parsed,
    };
    let is_name = last.word.starts_with('-') && !last.word.contains('=');
    Ok(match last.flag.filter(|_| !only_words) {
        Some(flag) => flag_values(flag),
        None if is_name && !only_words => flag_names(&call, &builtin, &last.word),
        None => words(&call, &last.word, last.flag.is_none()),
    })
}

/// After a `--`, one more of them counts as an argument.
fn is_after_dashes(flags: &[&Flag], args: &[String], count: usize) -> bool {
    let mut probe = Parsed::new(flags);
    let args = [args, &["--".to_string()]].concat();
    probe.parse(flags, &args).is_ok() && probe.args.len() > count
}

/// The word to complete and what comes before it.
struct LastWord<'a> {
    /// The flag whose value the word is.
    flag: Option<&'a Flag>,
    /// The name of such a flag that does not exist.
    unknown: Option<String>,
    /// The arguments before the word, without that flag.
    args: Vec<String>,
    word: String,
}

impl<'a> LastWord<'a> {
    fn new(flags: &[&'a Flag], args: &[String], word: &str) -> Self {
        let mut last = Self {
            flag: None,
            unknown: None,
            args: args.to_vec(),
            word: word.to_string(),
        };
        let (name, attached) = match (word.strip_prefix('-'), word.split_once('=')) {
            (Some(_), Some((name, value))) => (name, Some(value)),
            (Some(_), None) => return last,
            (None, _) => match args.last() {
                Some(arg) if is_flag(arg) && !arg.contains('=') => (arg.as_str(), None),
                _ => return last,
            },
        };
        let name = flag_name(name);
        let matches = |flag: &&&Flag| match name.as_bytes() {
            [letter] => flag.short == Some(char::from(*letter)),
            _ => flag.name == name,
        };
        let Some(flag) = flags.iter().find(matches) else {
            last.unknown = Some(name.to_string());
            return last;
        };
        if let Some(value) = attached {
            last.word = value.to_string();
        } else if flag.implied.is_some() {
            return last;
        } else {
            last.args.pop();
        }
        last.flag = Some(flag);
        last
    }
}

fn is_flag(arg: &str) -> bool {
    arg.strip_prefix('-')
        .is_some_and(|rest| !rest.is_empty() && rest != "-")
}

/// The name after `--`, or the last letter after `-`.
fn flag_name(arg: &str) -> &str {
    let last = arg.char_indices().last().map_or(0, |(at, _)| at);
    arg.strip_prefix("--").unwrap_or(&arg[last..])
}

fn flag_values(flag: &Flag) -> Completions {
    if flag.extensions.is_empty() {
        return (Vec::new(), Directive::Default);
    }
    let extensions = flag.extensions.iter().map(ToString::to_string);
    (extensions.collect(), Directive::FilterFileExt)
}

fn flag_names(call: &Invocation<'_>, builtin: &[Flag], word: &str) -> Completions {
    let excluded = |flag: &Flag| {
        let mut groups = call.chain.exclusive();
        groups.any(|group| {
            let mut others = group.iter().filter(|other| **other != flag.name);
            group.contains(&flag.name) && others.any(|other| call.changed(other))
        })
    };
    let inherited = sorted(call.chain.inherited_flags());
    let local = sorted(call.chain.local_flags().chain(builtin));
    let mut names = Vec::new();
    for flag in inherited.into_iter().chain(local) {
        if call.changed(flag.name) || excluded(flag) {
            continue;
        }
        let long = format!("--{}", flag.name);
        let short = flag.short.map(|letter| format!("-{letter}"));
        let forms = std::iter::once(long).chain(short);
        let forms = forms.filter(|name| name.starts_with(word));
        names.extend(forms.map(|name| format!("{name}\t{}", flag.usage)));
    }
    (names, Directive::NoFileComp)
}

pub(super) fn child_names(command: &Command, word: &str) -> Vec<String> {
    let children = command.children().into_iter();
    children
        .filter(|child| child.is_listed() && child.name().starts_with(word))
        .map(|child| format!("{}\t{}", child.name(), child.short))
        .collect()
}

fn words(call: &Invocation<'_>, word: &str, can_be_command: bool) -> Completions {
    let command = call.chain.command();
    let has_local = command.flags.iter().any(|flag| call.changed(flag.name));
    let has_children = command.children.iter().any(Command::is_listed);
    let (mut names, mut directive) = (Vec::new(), Directive::Default);
    if can_be_command && has_children && call.args().is_empty() && !has_local {
        names = child_names(command, word);
        directive = Directive::NoFileComp;
    }
    if let Some(complete) = command.complete {
        let (more, last) = complete(call, word);
        names.extend(more);
        directive = last;
    }
    (names, directive)
}
