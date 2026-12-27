use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use super::*;
use crate::internal::platform::go::Context;
use crate::internal::updater::recover::recover_from;

const TAG: &str = "v2.2.2";
const COMPOSE: &str = "services: {}\n";
const MODELS: &str = "model_list: []\n";

/// What differs from a proper release.
#[derive(Clone, Copy, Default)]
struct Fault {
    tampered: bool,
    no_manifest: bool,
    draft: bool,
    other_tag: bool,
    huge_manifest: bool,
    huge_file: bool,
}

struct Installation {
    home: tempfile::TempDir,
    server: String,
    requests: Arc<AtomicUsize>,
}

impl Installation {
    fn new(fault: Fault) -> Self {
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        let base = Arc::new(OnceLock::<String>::new());
        let own_base = Arc::clone(&base);
        let server = serve(move |request| {
            counter.fetch_add(1, Ordering::SeqCst);
            answer(fault, own_base.get().unwrap(), &path(request))
        });
        base.set(server.clone()).unwrap();
        Self {
            home: tempfile::tempdir().unwrap(),
            server,
            requests,
        }
    }

    fn recover(&self) -> std::result::Result<(), String> {
        let ctx = Context::background();
        recover_from(&ctx, self.home.path(), TAG, &self.server, &self.server)
            .map_err(|err| err.to_string())
    }

    fn file(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.home.path().join(name)).ok()
    }

    fn staged(&self) -> usize {
        let count = |dir: PathBuf| {
            let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
            entries
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(".release"))
                .count()
        };
        count(self.home.path().to_path_buf()) + count(self.home.path().join("config"))
    }
}

fn answer(fault: Fault, base: &str, path: &str) -> crate::internal::platform::testserver::Reply {
    match path {
        "/releases/tags/v2.2.2" => {
            let tag = if fault.other_tag { "v2.2.3" } else { TAG };
            let name = match fault.no_manifest {
                true => "something-else",
                false => CONFIG_MANIFEST_ASSET,
            };
            let draft = fault.draft;
            reply(
                200,
                format!(
                    r#"{{"tag_name":"{tag}","draft":{draft},"assets":[{{"name":"{name}","browser_download_url":"{base}/manifest"}}]}}"#
                ),
            )
        }
        "/manifest" => {
            let mut text = checksums(&[
                ("docker-compose.yml", COMPOSE),
                ("config/litellm.yaml", MODELS),
            ]);
            if fault.huge_manifest {
                text.push_str(&"\n".repeat(4 << 20));
            }
            reply(200, text)
        }
        "/v2.2.2/config/litellm.yaml" if fault.huge_file => reply(200, vec![b'x'; (4 << 20) + 1]),
        "/v2.2.2/config/litellm.yaml" => reply(200, MODELS),
        "/v2.2.2/docker-compose.yml" if fault.tampered => reply(200, "different release compose"),
        "/v2.2.2/docker-compose.yml" => reply(200, COMPOSE),
        _ => reply(404, ""),
    }
}

#[test]
fn missing_files_come_from_the_installed_release() {
    let installation = Installation::new(Fault::default());
    installation.recover().unwrap();
    assert_eq!(installation.file("docker-compose.yml").unwrap(), COMPOSE);
    assert_eq!(installation.file("config/litellm.yaml").unwrap(), MODELS);
    assert_eq!(installation.staged(), 0);
    assert_eq!(installation.requests.load(Ordering::SeqCst), 4);
    installation.recover().unwrap();
    assert_eq!(installation.requests.load(Ordering::SeqCst), 4);
}

#[test]
fn a_present_file_is_neither_requested_nor_changed() {
    let installation = Installation::new(Fault::default());
    std::fs::create_dir(installation.home.path().join("config")).unwrap();
    let models = installation.home.path().join("config/litellm.yaml");
    std::fs::write(&models, "model_list: [custom]\n").unwrap();
    installation.recover().unwrap();
    assert_eq!(installation.file("docker-compose.yml").unwrap(), COMPOSE);
    assert_eq!(
        std::fs::read_to_string(models).unwrap(),
        "model_list: [custom]\n"
    );
    assert_eq!(installation.requests.load(Ordering::SeqCst), 3);
}

#[test]
fn an_unusable_release_restores_nothing() {
    let unpublished = "no published configuration manifest for installed release v2.2.2";
    let fault = Fault::default();
    for (fault, want) in [
        (
            Fault {
                tampered: true,
                ..fault
            },
            "checksum mismatch for docker-compose.yml\n",
        ),
        (
            Fault {
                no_manifest: true,
                ..fault
            },
            unpublished,
        ),
        (
            Fault {
                draft: true,
                ..fault
            },
            unpublished,
        ),
        (
            Fault {
                other_tag: true,
                ..fault
            },
            unpublished,
        ),
        (
            Fault {
                huge_manifest: true,
                ..fault
            },
            "config-checksums.txt exceeds the download limit",
        ),
        (
            Fault {
                huge_file: true,
                ..fault
            },
            "config/litellm.yaml exceeds the download limit",
        ),
    ] {
        let installation = Installation::new(fault);
        let err = installation.recover().unwrap_err();
        assert!(err.starts_with(want), "{err}");
        assert_eq!(installation.file("docker-compose.yml"), None);
        assert_eq!(installation.file("config/litellm.yaml"), None);
        assert_eq!(installation.staged(), 0);
    }
}

#[test]
fn an_unknown_release_is_named() {
    let installation = Installation::new(Fault::default());
    let ctx = Context::background();
    let home = installation.home.path();
    let server = &installation.server;
    let err = recover_from(&ctx, home, "v9", server, server).unwrap_err();
    assert_eq!(err.to_string(), "fetch installed release v9: HTTP 404");
}
