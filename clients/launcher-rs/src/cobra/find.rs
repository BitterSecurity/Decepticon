//! Finds the command among the arguments, before the flags are parsed.

use super::{Chain, Command, Flag};

pub(super) struct Found<'a> {
    pub chain: Chain<'a>,
    /// The arguments without the names of the commands.
    pub args: Vec<String>,
    /// The name or alias that was used.
    pub called_as: String,
}

pub(super) fn find<'a>(root: &'a Command, args: &[String]) -> Found<'a> {
    let mut found = Found {
        chain: Chain(vec![root]),
        args: args.to_vec(),
        called_as: root.name().to_string(),
    };
    while let Some(at) = first_word(&found.args, &found.chain.flags()) {
        let word = &found.args[at];
        let children = &found.chain.command().children;
        let Some(next) = children
            .iter()
            .find(|child| child.names().any(|name| name == word))
        else {
            break;
        };
        found.called_as = found.args.remove(at);
        found.chain.0.push(next);
    }
    found
}

/// Whether the argument is a flag that takes the next one as its value. Every
/// flag that is not known does.
fn takes_next(arg: &str, flags: &[&Flag]) -> bool {
    if arg.contains('=') {
        return false;
    }
    let mut implied = flags.iter().filter(|flag| flag.implied.is_some());
    if let Some(name) = arg.strip_prefix("--") {
        return !implied.any(|flag| flag.name == name);
    }
    match arg.as_bytes() {
        [b'-', letter] => !implied.any(|flag| flag.short == Some(char::from(*letter))),
        _ => false,
    }
}

/// The position of the first argument that is neither a flag nor the value of
/// one.
fn first_word(args: &[String], flags: &[&Flag]) -> Option<usize> {
    let mut at = 0;
    while let Some(arg) = args.get(at).filter(|arg| *arg != "--") {
        if takes_next(arg, flags) {
            at += 2;
        } else if arg.is_empty() || arg.starts_with('-') {
            at += 1;
        } else {
            return Some(at);
        }
    }
    None
}
