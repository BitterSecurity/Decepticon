use crate::cobra::{Args, Command, Failure, Flag, Invocation};
use crate::internal::compose::Compose;
use crate::internal::platform::gojson::json_html_escape;
use crate::internal::ui;

pub fn command() -> Command {
    Command::new("status")
        .short("Show Decepticon service status")
        .long("Show services in the current Decepticon Compose stack. Use --json for a JSON array suitable for scripts, including [] when no services are running.")
        .example("  decepticon status\n  decepticon status --json")
        .args(Args::None)
        .flag(Flag::bool("json", "Print service rows as a JSON array"))
        .run(run)
}

fn run(call: &Invocation<'_>) -> Result<(), Failure> {
    let compose = Compose::new();
    if !call.bool("json") {
        return Ok(compose.ps()?);
    }
    let rows: Vec<String> = compose.ps_json()?.iter().map(|row| compact(row)).collect();
    ui::print_raw(&json_html_escape(&format!("[{}]\n", rows.join(","))));
    Ok(())
}

/// Valid JSON without the space between its tokens.
fn compact(json: &str) -> String {
    let mut quoted = false;
    let mut escaped = false;
    let keep = |c: &char| {
        let kept = quoted || !c.is_ascii_whitespace();
        quoted ^= *c == '"' && !escaped;
        escaped = quoted && *c == '\\' && !escaped;
        kept
    };
    json.chars().filter(keep).collect()
}
