//! `/scope import`; ported from `scope.test.ts` and `roeValidation.test.ts`.

use std::path::Path;
use std::rc::Rc;

use axum::body::Body;
use axum::response::Response;
use decepticon_tui::commands::plan_mode::assert_red_approved;
use decepticon_tui::commands::roe::validate_roe;
use decepticon_tui::utils::sha256_hex;
use serde_json::json;

use crate::common::{Server, reply, reply_json};
use crate::host;
use crate::screen::{Screen, run};

const ROE: &str = include_str!("../fixtures/roe.json");
const VALIDATE: &str = "/_decepticon/roe/validate";

async fn validator() -> Server {
    Server::start(|request| {
        if request.url != VALIDATE || request.method != "POST" {
            return reply(404, "text/plain", Body::empty());
        }
        if request.body != ROE {
            return reply(422, "text/plain", Body::empty());
        }
        let name = "ACME Corp External Assessment 2026-Q1";
        reply_json(
            200,
            &json!({ "sha256": sha256_hex(ROE.as_bytes()), "engagement_name": name }),
        )
    })
    .await
}

struct Fixture {
    root: tempfile::TempDir,
    server: Server,
    screen: Screen,
}

impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().expect("directory");
        let server = validator().await;
        let host = host(&[
            ("DECEPTICON_API_URL", &server.url),
            ("DECEPTICON_ENGAGEMENT", "direct"),
            ("DECEPTICON_WORKSPACE_PATH", &root.path().to_string_lossy()),
        ]);
        std::fs::write(root.path().join("candidate.json"), ROE).expect("candidate");
        Self {
            root,
            server,
            screen: Screen::new(host),
        }
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.root.path().join(name)
    }

    async fn run(self, input: &str) -> (Self, String) {
        let Self {
            root,
            server,
            screen,
        } = self;
        let screen = Rc::new(screen);
        run(&screen, input).await;
        let message = screen.last_event();
        let screen = Rc::into_inner(screen).expect("no other user");
        (
            Self {
                root,
                server,
                screen,
            },
            message,
        )
    }
}

fn names(directory: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(directory).expect("directory");
    entries
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

#[tokio::test]
async fn imports_the_exact_bytes_privately_as_the_enforced_scope() {
    for absolute in [false, true] {
        let fixture = Fixture::new().await;
        let shown = fixture
            .path("candidate.json")
            .to_string_lossy()
            .into_owned();
        let input = if absolute {
            shown.as_str()
        } else {
            "candidate.json"
        };
        let (fixture, message) = fixture
            .run(&format!("/scope import {input} --confirm"))
            .await;
        assert_eq!(
            message,
            "Scope imported to plan/roe.json. Red enforces this scope."
        );
        let requests = fixture.server.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            (requests[0].url.as_str(), requests[0].body.as_str()),
            (VALIDATE, ROE)
        );
        assert_eq!(requests[0].header("content-type"), Some("application/json"));
        let installed = fixture.path("plan/roe.json");
        assert_eq!(std::fs::read_to_string(&installed).expect("scope"), ROE);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&installed)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(names(&fixture.path("plan")), ["roe.json"]);
        // Without a machine block Red stays gated.
        let gate = assert_red_approved(&fixture.screen.host.env).expect_err("gated");
        assert!(gate.message.contains("no enforced machine block"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn never_replaces_or_follows_an_installed_scope() {
    use std::os::unix::fs::symlink;
    for scenario in ["existing", "symlink destination", "symlink directory"] {
        let fixture = Fixture::new().await;
        let (outside, plan) = (fixture.path("outside"), fixture.path("plan"));
        std::fs::create_dir(&outside).expect("outside");
        if scenario == "symlink directory" {
            symlink(&outside, &plan).expect("link");
        } else {
            std::fs::create_dir(&plan).expect("plan");
            let target = if scenario == "existing" {
                plan.join("roe.json")
            } else {
                outside.join("roe.json")
            };
            std::fs::write(&target, "original").expect("scope");
            if scenario == "symlink destination" {
                symlink(&target, plan.join("roe.json")).expect("link");
            }
        }
        let (_fixture, message) = fixture.run("/scope import candidate.json --confirm").await;
        assert!(
            message.contains("Refusing") || message.contains("already exists"),
            "{message}"
        );
        if scenario == "symlink directory" {
            assert!(names(&outside).is_empty());
        } else {
            assert_eq!(
                std::fs::read_to_string(plan.join("roe.json")).expect("scope"),
                "original"
            );
        }
    }
}

#[tokio::test]
async fn does_not_publish_a_rejected_candidate() {
    for scenario in [
        "{}",
        "not json",
        "oversized",
        "pause failed",
        "no confirmation",
    ] {
        let mut fixture = Fixture::new().await;
        match scenario {
            "{}" | "not json" => {
                std::fs::write(fixture.path("candidate.json"), scenario).expect("candidate")
            }
            "oversized" => {
                std::fs::write(fixture.path("candidate.json"), vec![0; 1024 * 1024 + 1])
                    .expect("candidate");
            }
            "pause failed" => fixture.screen.accepts = false,
            _ => {}
        }
        let confirm = if scenario == "no confirmation" {
            ""
        } else {
            " --confirm"
        };
        let (fixture, _) = fixture
            .run(&format!("/scope import candidate.json{confirm}"))
            .await;
        assert!(!fixture.path("plan/roe.json").exists(), "{scenario}");
        assert!(
            !fixture.screen.events().contains("Scope imported"),
            "{scenario}"
        );
    }
}

#[tokio::test]
async fn rejects_a_validator_response_for_different_bytes() {
    let wrong = json!({ "sha256": "0".repeat(64), "engagement_name": "wrong" });
    let server = Server::start(move |_| reply_json(200, &wrong)).await;
    let host = host(&[("DECEPTICON_API_URL", &server.url)]);
    let error = validate_roe(&host, ROE.as_bytes())
        .await
        .expect_err("mismatch");
    assert!(error.message.contains("does not match"));
}

#[tokio::test]
async fn never_forwards_scope_bytes_to_a_redirect() {
    for status in [302, 307, 308] {
        let destination = validator().await;
        let location = format!("{}{VALIDATE}", destination.url);
        let redirector = Server::start(move |_| {
            let response = Response::builder()
                .status(status)
                .header("location", &location);
            response.body(Body::empty()).expect("response")
        })
        .await;
        let host = host(&[("DECEPTICON_API_URL", &redirector.url)]);
        let error = validate_roe(&host, ROE.as_bytes())
            .await
            .expect_err("redirect");
        assert!(
            error
                .message
                .contains(&format!("RoE validation failed ({status})"))
        );
        assert!(destination.requests().is_empty());
    }
}
