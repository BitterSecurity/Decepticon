//! `/agent` and `/plugins` against their HTTP catalogs; ported from
//! `agent.test.ts` and `plugins.test.ts`.

use std::rc::Rc;
use std::time::{Duration, Instant};

use axum::response::Response;
use serde_json::{Value, json};

use crate::common::{Seen, Server, reply, reply_json};
use crate::host;
use crate::screen::{Screen, run};

struct Catalog {
    server: Server,
    screen: Rc<Screen>,
}

fn page(graphs: &[String], request: &Seen) -> Response {
    let body = request.json();
    let number = |name: &str| body[name].as_u64().unwrap_or_default() as usize;
    let (offset, limit) = (number("offset"), number("limit"));
    let rows: Vec<Value> = graphs
        .iter()
        .enumerate()
        .skip(offset)
        .take(limit)
        .map(|(index, graph)| {
            json!({ "assistant_id": format!("assistant-{index}"), "graph_id": graph, "name": graph })
        })
        .collect();
    reply_json(200, &rows.into())
}

impl Catalog {
    async fn new(graphs: Vec<String>, failing_offset: Option<u64>) -> Self {
        let server = Server::start(move |request| {
            assert_eq!(
                (request.method.as_str(), request.url.as_str()),
                ("POST", "/assistants/search")
            );
            if failing_offset.is_some_and(|offset| request.json()["offset"] == offset) {
                return reply(503, "text/plain", "catalog unavailable".into());
            }
            page(&graphs, request)
        })
        .await;
        let host = host(&[
            ("DECEPTICON_API_URL", &server.url),
            ("DECEPTICON_ASSISTANT_ID", "launcher-default"),
        ]);
        host.set_assistant_override("previous");
        Self {
            server,
            screen: Rc::new(Screen::new(host)),
        }
    }

    async fn run(&self, args: &str) -> String {
        run(&self.screen, &format!("/agent {args}")).await;
        self.screen.last_event()
    }

    fn offsets(&self) -> Vec<Value> {
        self.server
            .requests()
            .iter()
            .map(|request| request.json()["offset"].clone())
            .collect()
    }

    fn assert_unchanged(&self) {
        assert_eq!(self.screen.host.assistant_override(), "previous");
        assert!(self.screen.texts("assistant").is_empty());
    }
}

fn graphs(count: usize) -> Vec<String> {
    (0..count).map(|index| format!("graph-{index}")).collect()
}

#[tokio::test]
async fn lists_and_selects_a_graph_beyond_the_first_page() {
    let catalog = Catalog::new(graphs(101), None).await;
    assert!(catalog.run("").await.contains("graph-100"));
    assert!(
        catalog
            .run("graph-100")
            .await
            .contains("Active orchestrator: graph-100")
    );
    assert_eq!(catalog.screen.host.assistant_override(), "graph-100");
    assert_eq!(catalog.screen.texts("assistant"), ["graph-100"]);
    let before = catalog.offsets().len();
    let cleared = catalog.run("clear").await;
    assert!(cleared.contains("Orchestrator override cleared (was 'graph-100')"));
    assert_eq!(catalog.screen.host.assistant_override(), "");
    assert_eq!(
        catalog.screen.texts("assistant"),
        ["graph-100", "launcher-default"]
    );
    assert_eq!(catalog.offsets().len(), before);
}

#[tokio::test]
async fn deduplicates_graphs_without_stopping_at_duplicate_only_pages() {
    let mut graphs = vec!["shared-graph".to_owned(); 200];
    graphs.push("later-graph".into());
    let listing = Catalog::new(graphs, None).await.run("").await;
    assert_eq!(listing.matches("shared-graph").count(), 1);
    assert!(listing.contains("later-graph"));
}

#[tokio::test]
async fn a_failing_later_page_changes_and_lists_nothing() {
    let catalog = Catalog::new(graphs(101), Some(100)).await;
    let failure = catalog.run("graph-0").await;
    assert!(failure.contains("Failed to switch orchestrator: assistants/search HTTP 503"));
    let listing = catalog.run("").await;
    assert!(listing.contains("Could not list orchestrators: assistants/search HTTP 503"));
    assert!(!listing.contains("Available orchestrators:"));
    catalog.assert_unchanged();
}

#[tokio::test]
async fn reads_the_empty_page_after_a_full_final_page() {
    let catalog = Catalog::new(graphs(200), None).await;
    assert!(catalog.run("").await.contains("graph-199"));
    assert_eq!(catalog.offsets(), [0, 100, 200]);
}

#[tokio::test]
async fn rejects_an_unregistered_graph_with_the_complete_catalog() {
    let catalog = Catalog::new(graphs(101), None).await;
    let rejection = catalog.run("missing-graph").await;
    assert!(rejection.contains("isn't currently registered") && rejection.contains("graph-100"));
    catalog.assert_unchanged();
}

/// Runs for the ten real seconds of the deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_deadline_bounds_the_whole_catalog_read() {
    let all = graphs(101);
    let server = Server::start(move |request| {
        tokio::task::block_in_place(|| std::thread::sleep(Duration::from_secs(8)));
        page(&all, request)
    })
    .await;
    let started = Instant::now();
    let local = tokio::task::LocalSet::new();
    let url = server.url.clone();
    let failure = local
        .run_until(async move {
            let host = host(&[("DECEPTICON_API_URL", &url)]);
            let screen = Rc::new(Screen::new(host));
            run(&screen, "/agent graph-0").await;
            assert!(screen.texts("assistant").is_empty());
            screen.last_event()
        })
        .await;
    assert!(
        failure.contains("Failed to switch orchestrator:") && failure.contains("timeout"),
        "{failure}"
    );
    assert!(started.elapsed() < Duration::from_secs(14));
    assert_eq!(server.requests().len(), 2);
}

async fn plugins(toggles: Option<bool>, steps: &[&str]) -> (Vec<String>, Vec<String>) {
    let server = Server::start(move |request| match request.method.as_str() {
        "GET" => {
            let mut body = json!({ "bundles": [
                { "name": "standard", "enabled": true, "graphs": ["decepticon"] },
                { "name": "plugins", "enabled": false, "graphs": ["vulnresearch"] },
            ] });
            if let Some(toggles) = toggles {
                body["toggle_supported"] = toggles.into();
            }
            reply_json(200, &body)
        }
        _ => reply_json(
            200,
            &json!({ "bundle": "plugins", "enabled": true, "graphs": ["vulnresearch"], "skipped": [] }),
        ),
    })
    .await;
    let screen = Rc::new(Screen::new(host(&[("DECEPTICON_API_URL", &server.url)])));
    for step in steps {
        run(&screen, step).await;
    }
    let requests = server
        .requests()
        .iter()
        .map(|seen| format!("{} {}", seen.method, seen.url))
        .collect();
    (screen.texts("event"), requests)
}

#[tokio::test]
async fn shows_the_bundle_inventory_without_unavailable_toggles() {
    let steps = [
        "/plugins",
        "/plugins enable plugins",
        "/plugins disable plugins",
    ];
    let (events, requests) = plugins(Some(false), &steps).await;
    for text in [
        "[on]  standard",
        "[off] plugins",
        "Bundle changes are unavailable",
    ] {
        assert!(events[0].contains(text), "{text}");
    }
    assert!(!events[0].contains("/plugins enable <name>"));
    assert!(
        events[1..]
            .iter()
            .all(|event| event.contains("Bundle changes are unavailable"))
    );
    assert_eq!(requests, ["GET /_decepticon/bundles"; 3]);
}

#[tokio::test]
async fn keeps_bundle_toggles_when_the_capability_field_is_absent() {
    let (events, requests) = plugins(None, &["/plugins", "/plugins enable plugins"]).await;
    assert!(events[0].contains("/plugins enable <name>"));
    assert!(events[1].contains("Bundle 'plugins' enabled."));
    let list = "GET /_decepticon/bundles";
    assert_eq!(
        requests,
        [list, list, "POST /_decepticon/bundles/plugins/enable"]
    );
}
