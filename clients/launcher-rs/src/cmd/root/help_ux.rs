use crate::cobra::{Command, Invocation};
use crate::internal::platform::go::{Error, Result, quote};

const MAX_TYPOS: usize = 3;

/// With `--resume` alone, one argument is the thread to resume. Any other must
/// fail before the start has side effects.
pub fn validate_root_args(call: &Invocation<'_>) -> Result<()> {
    let args = call.args();
    let Some(word) = args.first() else {
        return Ok(());
    };
    if args.len() == 1 && call.string("resume") == "picker" {
        return Ok(());
    }
    let typed = word.to_lowercase();
    let commands = call.root().children().into_iter();
    let distances = commands.flat_map(|command| {
        let names = command.names();
        names.map(|name| (edit_distance(&typed, name), command.name()))
    });
    // The first of several equally close names wins.
    let closest = distances.min_by_key(|(distance, _)| *distance);
    Err(Error::new(match closest {
        Some((distance, name)) if distance <= MAX_TYPOS => format!(
            "unknown command {}; did you mean {}? Run 'decepticon help' for the command list",
            quote(word),
            quote(name)
        ),
        _ => "unexpected arguments; use --resume=THREAD_ID, --resume to pick a session, or --continue"
            .to_string(),
    }))
}

fn edit_distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut prior: Vec<usize> = (0..=right.len()).collect();
    for (row, c) in left.chars().enumerate() {
        let mut next = vec![row + 1];
        for (column, d) in right.iter().enumerate() {
            let replaced = prior[column] + usize::from(c != *d);
            next.push(replaced.min(next[column] + 1).min(prior[column + 1] + 1));
        }
        prior = next;
    }
    prior[right.len()]
}

/// The long text and example of commands that have none of their own. It goes by
/// the name alone, so `infracontrol install` gets the example of `skill
/// install`, as in every earlier release.
pub(super) fn describe(command: &Command, depth: usize) -> Option<(&'static str, &'static str)> {
    Some(match command.name() {
        "doctor" => (
            "Check the local installation and services without changing them. The --json flag prints a machine-readable report with recovery hints.",
            "  decepticon doctor\n  decepticon doctor --json",
        ),
        "update" => (
            "Update the installed Decepticon application and stack assets after checking the selected release channel.",
            "  decepticon update",
        ),
        "stop" => (
            "Stop the Compose stack and its local supervisor while preserving installed configuration and data.",
            "  decepticon stop",
        ),
        "remove" => (
            "Remove the local Decepticon installation. Review its flags before deleting stack data.",
            "  decepticon remove --help",
        ),
        "onboard" => (
            "Prepare a local Decepticon installation and configure authentication and stack assets.",
            "  decepticon onboard",
        ),
        "skill" => (
            "Install guidance for coding agents. Use skill install to select Claude Code, Codex, or both.",
            "  decepticon skill install --client both",
        ),
        "install" => (
            "Install the Decepticon Agent Skill for selected coding agents; --from selects a local source and --force backs up a modified installation.",
            "  decepticon skill install --client claude\n  decepticon skill install --client codex",
        ),
        "mcp" => (
            "Expose the running Decepticon stack to an MCP client through standard input and output.",
            "  decepticon mcp serve",
        ),
        "serve" if depth == 1 => (
            "Start the Desktop adapter for an existing local engagement. Run --help to inspect its required engagement and runtime flags.",
            "  decepticon serve --engagement NAME",
        ),
        "serve" => (
            "Serve the running Decepticon stack as an MCP stdio endpoint for a configured client.",
            "  decepticon mcp serve",
        ),
        "infracontrol" => (
            "Manage the host supervisor that owns container lifecycle operations. Existing service units and sockets retain their names; opscontrol remains an alias.",
            "  decepticon infracontrol status",
        ),
        "kg-health" => (
            "Check the knowledge graph endpoint after the stack is running.",
            "  decepticon kg-health",
        ),
        _ => return None,
    })
}
