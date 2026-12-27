//! `/model` against a LiteLLM inventory; ported from `model.test.ts` and
//! `model-catalog.test.ts`.

use std::rc::Rc;
use std::time::Duration;

use decepticon_tui::commands::registry::find_command;
use serde_json::{Value, json};

use crate::common::{Server, reply, reply_json};
use crate::host;
use crate::screen::{Screen, run};

const NO_FILE: (&str, &str) = (
    "DECEPTICON_COMPOSE_ENV_FILE",
    "/nonexistent/decepticon-test.env",
);
const KEY: (&str, &str) = ("LITELLM_MASTER_KEY", "fixture-master-key");
const CHATGPT: (&str, &str) = ("DECEPTICON_AUTH_CHATGPT", "true");
const ACTIVE: &str = "auth/gpt-6-astra";
const OTHER: &str = "auth/gpt-6.1-sol";

fn inventory(ids: &[&str]) -> Value {
    json!({ "data": ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() })
}

async fn proxy(ids: &[&str]) -> Server {
    let models = inventory(ids);
    Server::start(move |_| reply_json(200, &models)).await
}

fn screen(url: &str, env: &[(&str, &str)]) -> Rc<Screen> {
    let mut pairs = vec![NO_FILE, KEY, ("DECEPTICON_LITELLM_URL", url)];
    pairs.extend(env);
    Rc::new(Screen::new(host(&pairs)))
}

#[tokio::test]
async fn selects_a_registered_ollama_model() {
    let id = "ollama_chat/qwen3-coder:30b";
    let server = proxy(&[id]).await;
    let env = [
        ("OLLAMA_API_BASE", "http://localhost:11434"),
        ("OLLAMA_MODEL", "qwen3-coder:30b"),
    ];
    let mut screen = Screen::new(screen(&server.url, &env).host.clone());
    screen.has_picker = false;
    let screen = Rc::new(screen);
    run(&screen, "/model").await;
    assert!(screen.last_event().contains(id));
    run(&screen, &format!("/model {id}")).await;
    assert_eq!(screen.host.model_override(), id);
    assert!(!screen.events().contains("not in the built-in catalog"));
}

#[tokio::test]
async fn offers_only_registered_configured_routes() {
    let empty = proxy(&[]).await;
    let bare = screen(&empty.url, &[]);
    run(&bare, "/model").await;
    let only = json!([["Default credential chain", "clear", null]]);
    assert_eq!(bare.calls.borrow()[0][2], only);

    let server = proxy(&["anthropic/claude-sonnet-4-6"]).await;
    let key = format!("sk-ant-{}", "a".repeat(40));
    let screen = screen(&server.url, &[("ANTHROPIC_API_KEY", &key)]);
    run(&screen, "/model").await;
    let picker = screen.picker.borrow().clone().expect("picker");
    let values: Vec<_> = picker
        .options
        .iter()
        .map(|option| option.value.as_str())
        .collect();
    assert_eq!(values, ["clear", "anthropic/claude-sonnet-4-6"]);
    let complete = find_command("model")
        .and_then(|command| command.complete)
        .expect("completion");
    let suggested = complete(&screen.host, "anthropic/claude-sonnet");
    assert!(suggested.contains(&"anthropic/claude-sonnet-4-6".to_owned()));
    assert!(complete(&screen.host, "openai/").is_empty());
}

#[tokio::test]
async fn rejects_unconfigured_ids_without_replacing_the_active_model() {
    let server = proxy(&[]).await;
    let screen = screen(
        &server.url,
        &[
            ("OPENAI_API_KEY", ""),
            ("DECEPTICON_AUTH_CLAUDE_CODE", "true"),
        ],
    );
    screen.host.set_model_override("openai/gpt-5.4");
    for id in [
        "unknown/not-registered",
        "custom/new-model",
        "openai/gpt-5.5",
        "auth/claude-not-registered",
    ] {
        run(&screen, &format!("/model {id}")).await;
        assert!(screen.last_event().contains("no configured route"), "{id}");
        assert_eq!(screen.host.model_override(), "openai/gpt-5.4");
    }
}

#[tokio::test]
async fn keeps_configured_dynamic_ids_and_clear_available() {
    let server = proxy(&["custom/new-model"]).await;
    let key = "x".repeat(24);
    let screen = screen(
        &server.url,
        &[
            ("DECEPTICON_LITELLM_MODELS", "custom/new-model"),
            ("CUSTOM_OPENAI_API_BASE", "http://localhost:8000/v1"),
            ("CUSTOM_OPENAI_API_KEY", &key),
        ],
    );
    run(&screen, "/model custom/new-model").await;
    assert!(
        screen
            .last_event()
            .contains("Model override set: custom/new-model")
    );
    assert_eq!(screen.host.model_override(), "custom/new-model");
    run(&screen, "/model clear").await;
    assert_eq!(screen.host.model_override(), "");
}

#[tokio::test]
async fn keeps_the_active_model_when_the_lookup_fails() {
    let absent = proxy(&[ACTIVE]).await;
    let failing = Server::start(|_| reply(503, "text/plain", "unavailable".into())).await;
    let invalid = Server::start(|_| reply_json(200, &json!({ "models": [OTHER] }))).await;
    for (server, expected) in [
        (absent, "not registered on the LiteLLM proxy"),
        (failing, "HTTP 503"),
        (invalid, "invalid model list"),
    ] {
        let screen = screen(&server.url, &[CHATGPT]);
        screen.host.set_model_override(ACTIVE);
        run(&screen, &format!("/model {OTHER}")).await;
        assert!(screen.last_event().contains(expected), "{expected}");
        assert_eq!(screen.host.model_override(), ACTIVE);
    }
}

#[tokio::test]
async fn does_not_contact_litellm_without_a_master_key() {
    let server = proxy(&[ACTIVE, OTHER]).await;
    let screen = screen(&server.url, &[CHATGPT, ("LITELLM_MASTER_KEY", "   ")]);
    screen.host.set_model_override(ACTIVE);
    for input in ["/model".to_owned(), format!("/model {OTHER}")] {
        run(&screen, &input).await;
        let event = screen.last_event();
        assert!(event.contains("LITELLM_MASTER_KEY is required for LiteLLM route lookup"));
        assert!(event.contains("Current model is unchanged"));
        assert!(screen.picker.borrow().is_none());
        assert_eq!(screen.host.model_override(), ACTIVE);
    }
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn hides_the_address_of_a_failed_connection() {
    let screen = screen("http://user:secret-test-key@127.0.0.1:1", &[CHATGPT]);
    run(&screen, &format!("/model {ACTIVE}")).await;
    assert!(screen.last_event().contains("network or timeout error"));
    assert!(!screen.events().contains("secret-test-key"));
    assert_eq!(screen.host.model_override(), "");
}

#[tokio::test]
async fn sends_the_master_key_to_the_configured_proxy_or_the_host_port() {
    let server = proxy(&[ACTIVE]).await;
    let port = server.url.rsplit(':').next().expect("port").to_owned();
    let url: [&[(&str, &str)]; 2] = [
        &[("DECEPTICON_LITELLM_URL", &server.url)],
        &[
            ("DECEPTICON_LITELLM_URL", ""),
            ("DECEPTICON_LLM__PROXY_URL", ""),
            ("LITELLM_PORT", &port),
        ],
    ];
    for env in url {
        let screen = screen("", &[&[CHATGPT], env].concat());
        run(&screen, &format!("/model {ACTIVE}")).await;
        assert_eq!(screen.host.model_override(), ACTIVE);
    }
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(
            (request.method.as_str(), request.url.as_str()),
            ("GET", "/v1/models")
        );
        assert_eq!(
            request.header("authorization"),
            Some("Bearer fixture-master-key")
        );
    }
}

/// The first lookup answers after the second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_slower_selection_never_replaces_a_newer_one() {
    let models = inventory(&[ACTIVE, OTHER]);
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let server = Server::start(move |_| {
        if calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .is_multiple_of(2)
        {
            std::thread::sleep(Duration::from_millis(300));
        }
        reply_json(200, &models)
    })
    .await;
    let url = server.url.clone();
    let test = async move {
        for (second, expected) in [
            (format!("/model {OTHER}"), OTHER),
            ("/model clear".to_owned(), ""),
        ] {
            let screen = screen(&url, &[CHATGPT]);
            let first = format!("/model {ACTIVE}");
            let slow = run(&screen, &first);
            let fast = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                run(&screen, &second).await;
            };
            tokio::join!(slow, fast);
            assert_eq!(screen.host.model_override(), expected);
        }
    };
    tokio::task::LocalSet::new().run_until(test).await;
}
