//! Exports the masked trajectories from PostHog, one JSON object per engagement.

mod rows;
mod timestamp;

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use quantum_agent_harness::prelude::Fail;
use reqwest::Method;

use super::http::Http;
use super::{POSTHOG, finish, written};
use crate::cli::Console;
use crate::cli::argparse::{Argument, Kind, Parsed, Parser, int};
use crate::python_file::os_fail;
use crate::python_object::codec::{loads, loads_bytes, one_line};
use crate::python_object::{Py, dict, type_error};
use crate::python_tool::python_error;

use rows::Seen;
pub(super) use rows::group_trajectories;
pub(super) use timestamp::bump_ms;

/// Rows of one query. HogQL caps a query well below the size of the corpus.
const PAGE: usize = 10_000;
const TIMEOUT: Duration = Duration::from_secs(180);

/// Leaves out the events of gateway and deploy verification, like the
/// dashboard does.
const WHERE: &str = "event = 'trajectory.step' \
    AND coalesce(toString(properties.decepticon_version),'') \
    NOT IN ('deploy-verify', 'live-verify') \
    AND distinct_id NOT IN ('00000000-0000-4000-8000-000000000001', \
    '11111111-1111-4111-8111-111111111111', \
    'ce9fffea-a87a-4375-a2dd-f6217f743959', \
    '2e953b6e-bf01-4140-bc6d-26a6ec2c82f2', \
    '6b49be5b-459c-4332-a2f6-30787d8bd479', \
    '28bcd7df-a74e-4489-859d-ed6a8d912add')";

static PARSER: Parser = Parser {
    prog: "telemetry_export_corpus",
    help: include_str!("export/help.txt"),
    arguments: &[
        Argument::option("out", &["--out"]),
        Argument::option("since_hours", &["--since-hours"]).kind(Kind::Int),
        Argument::flag("self_test", &["--self-test"]),
    ],
    commands: None,
};

/// Runs one command line and gives its exit code.
pub async fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    run_paged(args, console, PAGE).await
}

pub(super) async fn run_paged(
    args: &[String],
    console: &mut Console<'_>,
    page: usize,
) -> io::Result<u8> {
    let args = match console.parse(&PARSER, args)? {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    if args.is_set("self_test") {
        let result = self_test(console);
        return finish(result, console);
    }
    let key = console.variable("POSTHOG_CLI_API_KEY").map(str::to_owned);
    let project = console.variable("POSTHOG_CLI_PROJECT_ID");
    let (Some(key), Some(project)) = (key, project) else {
        let message =
            "set POSTHOG_CLI_API_KEY and POSTHOG_CLI_PROJECT_ID (see the deploy creds file).";
        return console.fail(message, 2);
    };
    let host = console
        .env
        .get("POSTHOG_HOST")
        .map_or(POSTHOG, String::as_str);
    let url = format!(
        "{}/api/projects/{project}/query/",
        host.trim_end_matches('/')
    );
    let result = export(&args, console, &key, &url, page).await;
    finish(result, console)
}

async fn export(
    args: &Parsed,
    console: &mut Console<'_>,
    key: &str,
    url: &str,
    page: usize,
) -> Result<u8, Fail> {
    let since_hours = args.get("since_hours").and_then(int);
    let http = Http::new(key, TIMEOUT)?;
    let rows = query(&http, url, since_hours, page, console).await?;
    let trajectories = group_trajectories(&rows)?;
    let mut lines = String::new();
    for trajectory in &trajectories {
        lines.push_str(&one_line(&trajectory.to_py(), false));
        lines.push('\n');
    }
    let out = args.get("out").unwrap_or("-");
    let target = if out == "-" {
        written(console.out.write_all(lines.as_bytes()))?;
        String::new()
    } else {
        File::create(out)
            .and_then(|mut file| file.write_all(lines.as_bytes()))
            .map_err(|error| os_fail(&error, Path::new(out)))?;
        format!(" -> {out}")
    };
    let steps: usize = trajectories.iter().map(rows::Trajectory::len).sum();
    let count = trajectories.len();
    written(writeln!(
        console.err,
        "exported {count} trajectories / {steps} steps{target}"
    ))?;
    Ok(0)
}

fn hogql(since_hours: Option<i64>, cursor: &str, page: usize) -> String {
    let since = match since_hours.filter(|hours| *hours != 0) {
        Some(hours) => format!(" AND timestamp > now() - INTERVAL {hours} HOUR"),
        None => String::new(),
    };
    format!(
        "SELECT properties.session_id, properties.step, properties.role, properties.agent, \
         properties.tool, properties.text, properties.args_text, properties.observation, \
         distinct_id, timestamp \
         FROM events WHERE {WHERE}{since} AND timestamp >= toDateTime('{cursor}') \
         ORDER BY timestamp LIMIT {page}"
    )
}

/// Reads all rows page by page. PostHog refuses OFFSET for personal keys, so
/// every page starts at the timestamp where the last one ended, and rows seen
/// before are dropped. An unstated LIMIT would silently mean 100 rows.
async fn query(
    http: &Http,
    url: &str,
    since_hours: Option<i64>,
    page_size: usize,
    console: &mut Console<'_>,
) -> Result<Vec<Py>, Fail> {
    let mut rows: Vec<Py> = Vec::new();
    let mut seen = Seen::default();
    let mut cursor = "1970-01-01 00:00:00".to_owned();
    loop {
        let query = hogql(since_hours, &cursor, page_size);
        let query = dict([("kind", "HogQLQuery".into()), ("query", query.into())]);
        let body = dict([("query", query)]);
        let reply = loads_bytes(&http.send(Method::POST, url, Some(&body)).await?)?;
        let page = reply.get_or("results", Py::List(Vec::new()))?;
        if !page.truthy() {
            return Ok(rows);
        }
        let page = page.items()?;
        let before = rows.len();
        for row in &page {
            if seen.is_new(row)? {
                rows.push(row.clone());
            }
        }
        if page.len() < page_size {
            return Ok(rows);
        }
        let last = last_cell(page.last())?;
        // A whole page at one timestamp: step past it or ask for it forever.
        cursor = if rows.len() == before {
            bump_ms(&last)
        } else {
            last
        };
        written(writeln!(console.err, "  fetched {} rows…", rows.len()))?;
    }
}

/// `str(page[-1][-1])`
fn last_cell(row: Option<&Py>) -> Result<String, Fail> {
    match row {
        Some(Py::List(cells)) => cells
            .last()
            .map(Py::text)
            .ok_or_else(|| python_error("IndexError", "list index out of range")),
        Some(Py::Str(text)) => Ok(text.chars().last().map(String::from).unwrap_or_default()),
        Some(Py::Dict(_)) => Err(python_error("KeyError", "-1")),
        _ => Err(type_error("object is not subscriptable")),
    }
}

/// Step, role, agent, tool, text, arguments and observation after the session.
const SELF_TEST_ROWS: &str = r#"[
["s1", "1", "agent", "recon", "", "Recon <HOST_1>", "", "", "inst-a"],
["s1", "0", "human", "recon", "", "Objective: own <HOST_1>", "", "", "inst-a"],
["s1", "2", "tool", "recon", "bash", "", "nmap <HOST_1>", "445 open", "inst-a"],
["s2", "0", "agent", "exploit", "", "different engagement", "", "", "inst-a"]]"#;

/// Groups four rows of two engagements, without any request.
fn self_test(console: &mut Console<'_>) -> Result<u8, Fail> {
    let grouped = group_trajectories(&loads(SELF_TEST_ROWS)?.items()?)?;
    let lines: Vec<String> = grouped
        .iter()
        .map(|trajectory| one_line(&trajectory.to_py(), false))
        .collect();
    let expected: Vec<&str> = include_str!("export/self_test.jsonl").lines().collect();
    if lines != expected {
        let message = "the test rows were not grouped as expected";
        return Err(python_error("AssertionError", message));
    }
    written(writeln!(
        console.out,
        "self-test OK: trajectories reconstructed, ordered, role-labeled"
    ))?;
    Ok(0)
}
