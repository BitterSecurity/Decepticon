use crate::cobra::{self, Args, Command, Directive, Failure, Flag, Invocation};
use crate::internal::compose::Compose;
use crate::internal::config::{self, Env};
use crate::internal::engagement::{
    default_logs_client, fetch_thread_state, replay_limit, resolve_thread_id,
};
use crate::internal::platform::go::{Context, Error, Result, quote};

#[cfg(test)]
mod tests;

const DOCUMENTED_SERVICES: [&str; 5] = ["langgraph", "litellm", "postgres", "neo4j", "sandbox"];
const DEFAULT_PORT: &str = "2024";

const LONG: &str = "Two modes:

Service mode (default): follow logs for one service in the current Compose
stack. The default service is langgraph. Documented services: langgraph,
litellm, postgres, neo4j, sandbox. Additional stack services (such as
cli or c2-sliver) are accepted when present in Compose configuration.

Engagement mode (--engagement): replay the conversation transcript of a
(possibly background) engagement from its LangGraph thread state — the same
surface the MCP decepticon_transcript tool reads. Read-only; the engagement
does not need to be running.";

const EXAMPLE: &str = "  decepticon logs
  decepticon logs litellm
  decepticon logs cli
  decepticon logs --engagement my-engagement
  decepticon logs --engagement my-engagement --limit 20
  decepticon logs --engagement 01a16679-e6af-4d09-a238-57ae6af4e79c";

pub fn command() -> Command {
    Command::new("logs [service]")
        .short("Follow service logs, or replay an engagement transcript")
        .long(LONG)
        .example(EXAMPLE)
        .args(Args::AtMost(1))
        .flag(
            Flag::string(
                "engagement",
                "",
                "Replay an engagement's transcript (name or thread id) instead of following service logs",
            )
            .file_extensions(&[""]),
        )
        .flag(Flag::int(
            "limit",
            50,
            "Print the trailing N messages (engagement mode)",
        ))
        .complete(complete)
        .run(run)
}

fn complete(call: &Invocation<'_>, _word: &str) -> (Vec<String>, Directive) {
    if !call.args().is_empty() {
        return (Vec::new(), Directive::NoFileComp);
    }
    let names = Compose::new()
        .service_names()
        .unwrap_or_else(|_| DOCUMENTED_SERVICES.map(str::to_owned).to_vec());
    (names, Directive::NoFileComp)
}

fn run(call: &Invocation<'_>) -> std::result::Result<(), Failure> {
    let engagement = call.string("engagement");
    let service = call.args().first();
    if !engagement.is_empty() {
        if service.is_some() {
            let message = "a service argument and --engagement are mutually exclusive";
            return Err(Error::from(message).into());
        }
        return Ok(replay(engagement, call.int("limit"))?);
    }
    let service = service.map_or("langgraph", String::as_str);
    check_service(service)?;
    Ok(Compose::new().logs(service)?)
}

fn check_service(service: &str) -> Result<()> {
    if DOCUMENTED_SERVICES.contains(&service) {
        return Ok(());
    }
    let shown = quote(service);
    let names = Compose::new()
        .service_names()
        .map_err(|err| err.wrap(format!("validate service {shown}")))?;
    if names.iter().any(|name| name == service) {
        return Ok(());
    }
    Err(Error::new(format!(
        "unknown service {shown}; documented services: {}",
        DOCUMENTED_SERVICES.join(", ")
    )))
}

/// Prints the last messages of the engagement's LangGraph thread.
fn replay(target: &str, limit: i64) -> Result<()> {
    let env = config::load_env(config::env_path()).unwrap_or_default();
    let base = langgraph_base_url(&env);
    let client = default_logs_client();
    let ctx = Context::background();
    let thread = resolve_thread_id(&ctx, &client, &base, target)?;
    let state = fetch_thread_state(&ctx, &client, &base, &thread)?;
    let mut text = format!(
        "engagement {} (thread {}) — {} message(s), plan revision {}\n\n",
        state.engagement_name,
        state.thread_id,
        state.messages.len(),
        state.plan_revision
    );
    for message in replay_limit(&state.messages, limit) {
        let content = message.content.replace('\n', "\n  ");
        text.push_str(&format!("[{}] {content}\n", message.role));
    }
    cobra::print(&text);
    Ok(())
}

/// Where LangGraph answers on the host. As in Compose, the process environment
/// wins over `.env`, and an empty value there selects the default.
pub fn langgraph_base_url(env: &Env) -> String {
    let port = match std::env::var_os("LANGGRAPH_PORT") {
        Some(port) if port.is_empty() => DEFAULT_PORT.to_owned(),
        Some(port) => port.to_string_lossy().into_owned(),
        None => config::get(env, "LANGGRAPH_PORT", DEFAULT_PORT),
    };
    format!("http://127.0.0.1:{port}")
}
