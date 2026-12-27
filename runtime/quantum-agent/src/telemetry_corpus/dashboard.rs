//! Rebuilds the PostHog dashboard on how the harness is used.

use std::io;
use std::sync::LazyLock;
use std::time::Duration;

use fancy_regex::Regex;
use quantum_agent_harness::prelude::Fail;
use reqwest::Method;
use serde::Deserialize;

use super::http::Http;
use super::{POSTHOG, finish, written};
use crate::cli::Console;
use crate::python_object::codec::loads_bytes;
use crate::python_object::{Py, dict, error_text, or_default};
use crate::python_text::{regex, regex_error};
use crate::python_tool::python_error;
use crate::python_value::python_repr_str;

const TIMEOUT: Duration = Duration::from_secs(60);

/// Events of gateway and deploy verification. PostHog cannot delete them, so
/// every query leaves them out.
pub(super) const NOT_TEST: &str = "coalesce(toString(properties.decepticon_version),'') NOT IN \
    ('deploy-verify', 'live-verify') \
    AND distinct_id NOT IN ('00000000-0000-4000-8000-000000000001', \
    '11111111-1111-4111-8111-111111111111', \
    'ce9fffea-a87a-4375-a2dd-f6217f743959', \
    '2e953b6e-bf01-4140-bc6d-26a6ec2c82f2', \
    '6b49be5b-459c-4332-a2f6-30787d8bd479', \
    '28bcd7df-a74e-4489-859d-ed6a8d912add')";

#[derive(Deserialize)]
pub(super) struct Insight {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) query: String,
}

/// In the order of the tiles: usage, tactics, corpus.
pub(super) static INSIGHTS: LazyLock<Vec<Insight>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("dashboard/insights.json")).expect("bundled insights")
});

/// Adds [`NOT_TEST`] to every `FROM events` of a query. A scope that it cannot
/// reach is an error, so that no new insight can forget the filter.
pub(super) fn exclude_test_data(sql: &str) -> Result<String, Fail> {
    static WITH_WHERE: LazyLock<Regex> = LazyLock::new(|| regex(r"FROM events\s+WHERE\s+"));
    static BARE: LazyLock<Regex> = LazyLock::new(|| regex(r"FROM events(?!\s+WHERE)(\s|$)"));
    let (text, with_where) = substitute(
        &WITH_WHERE,
        sql,
        &format!("FROM events WHERE {NOT_TEST} AND "),
    )?;
    let (text, bare) = substitute(&BARE, &text, &format!("FROM events WHERE {NOT_TEST}"))?;
    let (applied, expected) = (with_where + bare, sql.matches("FROM events").count());
    if applied != expected {
        return Err(python_error(
            "AssertionError",
            format!("test-data filter applied to {applied}/{expected} `FROM events` scopes"),
        ));
    }
    Ok(text)
}

/// Replaces each match but keeps the text of its first group, if there is one.
fn substitute(pattern: &Regex, text: &str, replacement: &str) -> Result<(String, usize), Fail> {
    let mut out = String::new();
    let (mut end, mut count) = (0, 0);
    for found in pattern.captures_iter(text) {
        let found = found.map_err(regex_error)?;
        let whole = found.get(0).map_or(end..end, |whole| whole.range());
        out.push_str(&text[end..whole.start]);
        out.push_str(replacement);
        out.push_str(found.get(1).map_or("", |kept| kept.as_str()));
        end = whole.end;
        count += 1;
    }
    out.push_str(&text[end..]);
    Ok((out, count))
}

struct Project<'a> {
    http: Http,
    host: &'a str,
    id: &'a str,
}

impl Project<'_> {
    async fn call(&self, method: Method, path: &str, body: Option<Py>) -> Result<Py, Fail> {
        let url = format!("{}/api/projects/{}{path}", self.host, self.id);
        let reply = self.http.send(method, &url, body.as_ref()).await?;
        if reply.is_empty() {
            return Ok(dict([]));
        }
        loads_bytes(&reply)
    }
}

/// Builds the dashboard and gives the exit code. Takes no arguments.
pub async fn run(console: &mut Console<'_>) -> io::Result<u8> {
    let env = console.env.clone();
    let result = build(&env, console).await;
    finish(result, console)
}

async fn build(
    env: &std::collections::HashMap<String, String>,
    console: &mut Console<'_>,
) -> Result<u8, Fail> {
    let needed = |name: &str| {
        env.get(name)
            .map(String::as_str)
            .ok_or_else(|| python_error("KeyError", python_repr_str(name)))
    };
    let host = env.get("POSTHOG_HOST").map_or(POSTHOG, String::as_str);
    let id = needed("POSTHOG_CLI_PROJECT_ID")?;
    let project = Project {
        http: Http::new(needed("POSTHOG_CLI_API_KEY")?, TIMEOUT)?,
        host: host.trim_end_matches('/'),
        id,
    };
    let old = env.get("OLD_DASHBOARD_ID").filter(|old| !old.is_empty());
    if let Some(old) = old {
        let line = match retire(&project, old).await {
            Ok(tiles) => format!("retired old dashboard {old} (+{tiles} insights)"),
            Err(error) => format!("(skip old-dashboard cleanup: {})", error_text(&error)),
        };
        written(writeln!(console.out, "{line}"))?;
    }
    let dashboard = create(&project, console).await?;
    verify(&project, &dashboard, console).await?;
    Ok(0)
}

/// Marks a previous dashboard and its insights as deleted.
async fn retire(project: &Project<'_>, id: &str) -> Result<usize, Fail> {
    let deleted = || Some(dict([("deleted", true.into())]));
    let path = format!("/dashboards/{id}/");
    let old = project.call(Method::GET, &path, None).await?;
    let tiles = old.get_or("tiles", Py::List(Vec::new()))?;
    for tile in tiles.items()? {
        let insight = or_default(tile.get("insight")?, dict([]));
        if let Some(insight) = insight.get("id")?.filter(|id| id.truthy()) {
            let path = format!("/insights/{}/", insight.text());
            project.call(Method::PATCH, &path, deleted()).await?;
        }
    }
    project.call(Method::PATCH, &path, deleted()).await?;
    tiles.len()
}

async fn create(project: &Project<'_>, console: &mut Console<'_>) -> Result<Py, Fail> {
    let description = "How OSS users use the red-team harness and what tactics they run. \
        Sections: Usage / Tactics / Corpus. Populates as opted-in telemetry arrives from \
        released clients.";
    let body = dict([
        ("name", "Decepticon — OSS Usage & Tactics".into()),
        ("description", description.into()),
    ]);
    let dashboard = project
        .call(Method::POST, "/dashboards/", Some(body))
        .await?;
    let id = dashboard.item("id")?;
    for insight in INSIGHTS.iter() {
        let body = dict([
            ("name", insight.name.as_str().into()),
            ("description", insight.description.as_str().into()),
            ("query", hogql(&insight.query)?),
            ("dashboards", Py::List(vec![id.clone()])),
        ]);
        let created = project.call(Method::POST, "/insights/", Some(body)).await?;
        let number = created.get_or("id", Py::None)?.text();
        written(writeln!(console.out, "  + [{number}] {}", insight.name))?;
    }
    Ok(id.clone())
}

fn hogql(sql: &str) -> Result<Py, Fail> {
    let source = dict([
        ("kind", "HogQLQuery".into()),
        ("query", exclude_test_data(sql)?.into()),
    ]);
    Ok(dict([
        ("kind", "DataVisualizationNode".into()),
        ("source", source),
    ]))
}

async fn verify(project: &Project<'_>, id: &Py, console: &mut Console<'_>) -> Result<(), Fail> {
    let id = id.text();
    let path = format!("/dashboards/{id}/");
    let found = project.call(Method::GET, &path, None).await?;
    let tiles = found.get_or("tiles", Py::List(Vec::new()))?.len()?;
    let name = found.get_or("name", Py::None)?.text();
    written(writeln!(
        console.out,
        "\ndashboard: {name}  (id={id})  tiles={tiles}\nURL: {}/project/{}/dashboard/{id}",
        project.host, project.id
    ))?;
    let expected = INSIGHTS.len();
    if tiles != expected {
        let message = format!("expected {expected} tiles, got {tiles}");
        return Err(python_error("AssertionError", message));
    }
    written(writeln!(console.out, "OK — all insights linked."))
}
