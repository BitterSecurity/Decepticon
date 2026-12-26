//! What each caller makes of a server's reply, compared with Go.

use serde_json::{Value, json};

use super::super::discovery::{DiscoveryConfig, fetch_ct_subdomains, fetch_passive_dns};
use super::super::transcript::{latest_run_engagement_name, search_thread_ids};
use super::super::{
    ThreadState, cancel_run, fetch_thread_state, find_active_run, find_busy_thread,
};
use super::{latin, rows};
use crate::internal::platform::go::{Context, Error};
use crate::internal::platform::http::HttpClient;
use crate::internal::platform::testserver::{reply, serve};

const THREAD: &str = "01a16679-e6af-4d09-a238-57ae6af4e79c";

fn check<T>(row: &Value, name: &str, found: Result<T, Error>, shown: impl Fn(T) -> Value) {
    let expected = &row[format!("{name}_err")];
    match found {
        Ok(value) => {
            assert!(expected.is_null(), "{name}: {row}");
            assert_eq!(shown(value), row[name], "{name}: {row}");
        }
        Err(error) => assert_eq!(error.to_string(), *expected, "{name}: {row}"),
    }
}

fn state_json(state: ThreadState) -> Value {
    let messages = state.messages.iter();
    let messages: Vec<_> = messages.map(|m| json!([m.role, m.content])).collect();
    json!({
        "name": state.engagement_name,
        "messages": messages,
        "revision": state.plan_revision,
        "plan": state.has_workflow_plan,
    })
}

#[test]
fn replies_are_read_as_in_go() {
    let (ctx, client) = (Context::background(), HttpClient::default());
    for row in rows("replies.json") {
        let status = u16::try_from(row["status"].as_u64().unwrap()).unwrap();
        let body = latin(&row["body"]);
        let base = serve(move |_| reply(status, body.clone()));
        let config = DiscoveryConfig {
            ct_base_url: format!("{base}/"),
            dns_base_url: format!("{base}/"),
            client: client.clone(),
        };
        check(
            &row,
            "run",
            find_active_run(&ctx, &client, &base, THREAD),
            |run| run.map_or(json!([]), |r| json!([r.run_id, r.status, r.assistant])),
        );
        let cancelled = cancel_run(&ctx, &client, &base, THREAD, "r");
        check(&row, "cancel", cancelled, |()| Value::Null);
        check(
            &row,
            "busy",
            find_busy_thread(&ctx, &client, &base),
            Value::from,
        );
        let ids = search_thread_ids(&ctx, &client, &base, "{}");
        check(&row, "ids", ids, Value::from);
        let name = latest_run_engagement_name(&ctx, &client, &base, THREAD);
        check(&row, "name", name, Value::from);
        let state = fetch_thread_state(&ctx, &client, &base, THREAD);
        check(&row, "state", state, state_json);
        let hosts = fetch_ct_subdomains(&ctx, &config, "example.com");
        check(&row, "ct", hosts, Value::from);
        let hosts = fetch_passive_dns(&ctx, &config, "example.com");
        check(&row, "dns", hosts, Value::from);
    }
}
