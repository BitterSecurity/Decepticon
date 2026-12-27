use std::time::Duration;

use super::*;
use crate::internal::platform::http::HttpClient;
use crate::internal::platform::{goarch, goos};
use crate::internal::updater::config_files::{download_file, sync_from};
use crate::internal::updater::self_update::{binary_asset_name, self_update_at};

fn mode(path: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0
    }
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn a_download_makes_its_directories() {
    let client = HttpClient::new(Duration::from_secs(5));
    let server = serve(|request| match path(request).as_str() {
        "/ok" => reply(200, "nested content"),
        _ => reply(500, ""),
    });
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("a/b/c/out.txt");
    let err = download_file(&client, &format!("{server}/no"), &target).unwrap_err();
    assert_eq!(err.to_string(), "download: HTTP 500");
    assert!(!dir.path().join("a").exists());
    download_file(&client, &format!("{server}/ok"), &target).unwrap();
    assert_eq!(read(&target), "nested content");
    if cfg!(unix) {
        assert_eq!(mode(&target), 0o600);
    }
    let err = download_file(&client, &closed_url(), &target).unwrap_err();
    assert!(err.to_string().starts_with("download: Get "), "{err}");
}

const COMPOSE: (&str, &str) = ("docker-compose.yml", "services: {}\n");
const LITELLM: (&str, &str) = ("config/litellm.yaml", "model_list: []\n");

/// Serves the configuration under `/v2.0.0` and `/next`, and checksums under
/// `/good` and `/bad`.
fn config_server() -> String {
    serve(|request| {
        let path = path(request);
        match path.as_str() {
            "/good" => reply(200, checksums(&[COMPOSE, LITELLM])),
            "/bad" => reply(200, checksums(&[COMPOSE, (LITELLM.0, "other")])),
            _ if path.ends_with(COMPOSE.0) => reply(200, COMPOSE.1),
            _ if path.ends_with(LITELLM.0) => reply(200, LITELLM.1),
            _ => reply(404, ""),
        }
    })
}

#[test]
fn synced_files_have_to_match_the_release() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path());
    let server = config_server();
    let models = home.path().join(LITELLM.0);
    std::fs::create_dir(home.path().join("config")).unwrap();
    std::fs::write(&models, "mine").unwrap();
    let pinned = |manifest: &str| {
        let asset = asset(CONFIG_MANIFEST_ASSET, &format!("{server}/{manifest}"));
        let release = release("v2.0.0", vec![asset]);
        sync_from(&server, "v2.0.0", Some(&release)).map_err(|err| err.to_string())
    };
    let err = pinned("bad").unwrap_err();
    let want = "config/litellm.yaml: checksum mismatch for config/litellm.yaml\n";
    assert!(err.starts_with(want), "{err}");
    assert_eq!(read(&models), "mine");
    let err = pinned("missing").unwrap_err();
    assert_eq!(err, "download config-checksums.txt: HTTP 404");

    pinned("good").unwrap();
    for (name, content) in [COMPOSE, LITELLM] {
        assert_eq!(read(home.path().join(name)), content);
        assert!(!home.path().join(format!("{name}.tmp")).exists());
    }
    // A release without checksums and a branch are used as they are.
    sync_from(&server, "v2.0.0", Some(&release("v2.0.0", vec![]))).unwrap();
    sync_from(&server, "next", None).unwrap();
}

#[cfg(unix)]
#[test]
fn a_refresh_syncs_and_then_pulls_the_version() {
    use crate::internal::platform::testenv::write_script;
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let log = home.path().join("log");
    let script = format!(
        "#!/bin/sh\necho \"$DECEPTICON_VERSION $*\" >> '{}'\nexit ${{PULL_EXIT:-0}}\n",
        log.display()
    );
    write_script(bin.path(), "docker", &script);
    env.set("DECEPTICON_HOME", home.path())
        .set("PATH", bin.path())
        .unset("DECEPTICON_CONTAINER_RUNTIME");
    let server = config_server();
    let release = release(
        "v2.0.0",
        vec![asset(CONFIG_MANIFEST_ASSET, &format!("{server}/bad"))],
    );
    for reference in ["v2.0.0", "2.0.0"] {
        let err = refresh_from(&server, &release, reference).unwrap_err();
        let want = "config sync (some configuration files may have changed; binary and version stamp unchanged): config/litellm.yaml: checksum mismatch";
        assert!(err.to_string().starts_with(want), "{err}");
        assert!(!log.exists(), "pulled images of an unverified release");
    }
    // The checksums belong to the tag, so a branch does not use them.
    refresh_from(&server, &release, "next").unwrap();
    let calls = read(&log);
    let last = calls.lines().last().unwrap();
    assert!(last.starts_with("2.0.0 compose "), "{calls}");
    assert!(last.ends_with(" pull"), "{calls}");

    env.set("PULL_EXIT", "3");
    let err = refresh_from(&server, &release, "next").unwrap_err();
    let want = "configuration refreshed; image pull (some images may have downloaded; binary and version stamp unchanged): ";
    assert!(err.to_string().starts_with(want), "{err}");
}

#[test]
fn a_failed_update_neither_restarts_nor_changes_the_version() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path());
    let stamp = home.path().join(".version");
    std::fs::write(&stamp, "1.0.0").unwrap();
    let server = serve(|_| reply(503, ""));
    let release = release("v9.9.9", vec![asset(CONFIG_MANIFEST_ASSET, &server)]);
    let cause = "config sync (some configuration files may have changed; binary and version stamp unchanged): download config-checksums.txt: HTTP 503";
    let err = apply_update(&release, &release.tag_name).unwrap_err();
    assert_eq!(err.to_string(), cause);
    let err = apply_and_reexec(&release, "1.0.0").unwrap_err();
    let want = format!("update incomplete; running launcher is still v1.0.0: {cause}");
    assert_eq!(err.to_string(), want);
    assert_eq!(read(stamp), "1.0.0");
}

#[test]
fn binaries_have_their_published_names() {
    for (goos, goarch, want) in [
        ("windows", "amd64", "decepticon-windows-amd64.exe"),
        ("windows", "arm64", "decepticon-windows-arm64.exe"),
        ("linux", "amd64", "decepticon-linux-amd64"),
        ("linux", "arm64", "decepticon-linux-arm64"),
        ("darwin", "amd64", "decepticon-darwin-amd64"),
        ("darwin", "arm64", "decepticon-darwin-arm64"),
    ] {
        assert_eq!(binary_asset_name(goos, goarch), want);
    }
}

/// A launcher in a directory of its own, which updates replace.
struct Launcher {
    dir: tempfile::TempDir,
    server: String,
}

impl Launcher {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let temporary = dir.path().join("decepticon.tmp");
        let server = serve(move |request| {
            let name = binary_asset_name(goos(), goarch());
            match path(request).as_str() {
                "/binary" => reply(200, "new launcher"),
                "/empty" => reply(200, ""),
                "/good" => {
                    if cfg!(unix) {
                        assert_eq!(mode(&temporary), 0o600, "usable before it is verified");
                    }
                    reply(200, checksums(&[(&name, "new launcher")]))
                }
                "/bad" => reply(200, checksums(&[(&name, "another launcher")])),
                "/other" => reply(200, checksums(&[("other", "new launcher")])),
                _ => reply(403, ""),
            }
        });
        std::fs::write(dir.path().join("decepticon"), "old launcher").unwrap();
        Self { dir, server }
    }

    fn update(&self, binary: &str, manifest: Option<&str>) -> std::result::Result<(), String> {
        let url = |path: &str| format!("{}/{path}", self.server);
        let mut assets = vec![asset(&binary_asset_name(goos(), goarch()), &url(binary))];
        assets.extend(manifest.map(|path| asset(BINARY_CHECKSUMS_ASSET, &url(path))));
        let executable = self.dir.path().join("decepticon");
        self_update_at(&release("v9.9.9", assets), || Ok(executable)).map_err(|err| err.to_string())
    }

    fn content(&self) -> String {
        read(self.dir.path().join("decepticon"))
    }

    fn has_temporary(&self) -> bool {
        self.dir.path().join("decepticon.tmp").exists()
    }
}

#[test]
fn a_verified_binary_replaces_the_launcher() {
    for manifest in [Some("good"), None] {
        let launcher = Launcher::new();
        launcher.update("binary", manifest).unwrap();
        assert_eq!(launcher.content(), "new launcher");
        assert!(!launcher.has_temporary());
        if cfg!(unix) {
            assert_eq!(mode(&launcher.dir.path().join("decepticon")), 0o755);
        }
        if cfg!(windows) {
            let backup = launcher.dir.path().join("decepticon.old");
            assert_eq!(read(backup), "old launcher");
        }
    }
}

#[test]
fn an_unverified_binary_leaves_the_launcher() {
    let launcher = Launcher::new();
    let name = binary_asset_name(goos(), goarch());
    for (manifest, want) in [
        (
            "bad",
            format!("verify binary: checksum mismatch for {name}\n"),
        ),
        (
            "other",
            format!("verify binary: no checksum entry for \"{name}\" in manifest"),
        ),
        (
            "missing",
            "fetch binary checksums: download checksums.txt: HTTP 403".to_string(),
        ),
    ] {
        let err = launcher.update("binary", Some(manifest)).unwrap_err();
        assert!(err.starts_with(&want), "{err}");
        assert_eq!(launcher.content(), "old launcher");
        assert!(!launcher.has_temporary());
    }
    let err = launcher.update("empty", Some("good")).unwrap_err();
    assert!(err.starts_with("verify binary: checksum mismatch"), "{err}");
}

#[test]
fn a_failed_download_leaves_the_launcher() {
    let launcher = Launcher::new();
    let temporary = launcher.dir.path().join("decepticon.tmp");
    std::fs::write(&temporary, "of someone else").unwrap();
    let err = launcher.update("missing", Some("good")).unwrap_err();
    assert_eq!(err, "download binary: HTTP 403");
    assert_eq!(read(&temporary), "of someone else");
    std::fs::remove_file(&temporary).unwrap();
    std::fs::create_dir(&temporary).unwrap();
    let err = launcher.update("binary", Some("good")).unwrap_err();
    let want = format!("create temp file: open {}: ", temporary.display());
    assert!(err.starts_with(&want), "{err}");
    assert_eq!(launcher.content(), "old launcher");

    let failure = |release: &Release| {
        let result = self_update_at(release, || Err(Error::new("lost")));
        result.unwrap_err().to_string()
    };
    let other = release(
        "v9.9.9",
        vec![asset("decepticon-plan9-mips", "http://localhost/")],
    );
    let want = format!(
        "no binary found for {}/{} in release v9.9.9",
        goos(),
        goarch()
    );
    assert_eq!(failure(&other), want);
    let url = format!("{}/binary", launcher.server);
    let mine = release(
        "v9.9.9",
        vec![asset(&binary_asset_name(goos(), goarch()), &url)],
    );
    assert_eq!(failure(&mine), "get executable path: lost");
}

#[cfg(windows)]
#[test]
fn a_failed_install_brings_the_launcher_back() {
    use crate::internal::updater::self_update::replace_executable;
    let launcher = Launcher::new();
    let missing = launcher.dir.path().join("missing.tmp");
    let executable = launcher.dir.path().join("decepticon");
    assert!(replace_executable(&missing, &executable).is_err());
    assert_eq!(launcher.content(), "old launcher");
    assert!(!launcher.dir.path().join("decepticon.old").exists());
}

/// The test program becomes another one, so this part runs in a process of its
/// own, which `the_new_launcher_takes_over` starts.
#[cfg(unix)]
#[test]
fn reexec_child() {
    use crate::internal::updater::reexec::become_child;
    if std::env::var_os("DECEPTICON_TEST_REEXEC").is_none() {
        return;
    }
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", "echo \"pid $$\"; echo \"name $0\"; exit 7"]);
    let name = std::ffi::OsStr::new("decepticon");
    println!("own {}", std::process::id());
    let (action, err) = become_child(command, name);
    panic!("{action}: {err}");
}

#[cfg(unix)]
#[test]
fn the_new_launcher_takes_over() {
    let name = "internal::updater::tests::install::reexec_child";
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env("DECEPTICON_TEST_REEXEC", "1")
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let number = |label: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(label));
        line.unwrap_or_else(|| panic!("no {label}in {text}"))
            .to_string()
    };
    assert_eq!(number("own "), number("pid "));
    assert_eq!(number("name "), "decepticon");
    assert_eq!(output.status.code(), Some(7));
}
