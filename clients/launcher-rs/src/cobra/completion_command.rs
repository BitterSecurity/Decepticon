//! `completion`: prints the scripts that make shells ask for completions.

use super::{Args, Command, Directive, Failure, Flag, Invocation};
use crate::internal::ui::print_raw;

/// The scripts as cobra writes them for the launcher.
const SCRIPTS: [(&str, &str); 4] = [
    ("bash", include_str!("completion/bash")),
    ("zsh", include_str!("completion/zsh")),
    ("fish", include_str!("completion/fish")),
    ("powershell", include_str!("completion/powershell")),
];

pub(super) fn completion_command(program: &str) -> Command {
    let mut command = Command::new("completion")
        .short("Generate the autocompletion script for the specified shell")
        .long(format!(
            "Generate the autocompletion script for {program} for the specified shell.\n\
             See each sub-command's help for details on how to use the generated script."
        ))
        .args(Args::None)
        .complete(no_files);
    command.hidden = true;
    let texts = [
        ("bash", include_str!("completion/bash.help")),
        ("zsh", include_str!("completion/zsh.help")),
        ("fish", include_str!("completion/fish.help")),
        ("powershell", include_str!("completion/powershell.help")),
    ];
    for (shell, long) in texts {
        command = command.subcommand(shell_command(shell, long));
    }
    command
}

fn shell_command(shell: &'static str, long: &str) -> Command {
    let mut command = Command::new(shell)
        .short(format!("Generate the autocompletion script for {shell}"))
        .long(long)
        .args(Args::None)
        .flag(Flag::bool(
            "no-descriptions",
            "disable completion descriptions",
        ))
        .complete(no_files)
        .run(run);
    command.plain_use_line = shell == "bash";
    command
}

fn no_files(_call: &Invocation<'_>, _word: &str) -> (Vec<String>, Directive) {
    (Vec::new(), Directive::NoFileComp)
}

fn run(call: &Invocation<'_>) -> Result<(), Failure> {
    let shell = call.chain.command().name();
    for (_, script) in SCRIPTS.iter().filter(|(name, _)| *name == shell) {
        match call.bool("no-descriptions") {
            true => print_raw(&script.replace("__complete ", "__completeNoDesc ")),
            false => print_raw(script),
        }
    }
    Ok(())
}
