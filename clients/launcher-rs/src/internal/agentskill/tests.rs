use super::*;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{reply, serve};

fn source(prefix: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in FILES {
        std::fs::write(dir.path().join(name), format!("{prefix} {name}")).unwrap();
    }
    dir
}

/// Installs and returns the directories in the order they were reported.
fn install(ctx: &Context, options: &Options) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    super::install(ctx, options, |path| paths.push(path.to_path_buf()))?;
    Ok(paths)
}

fn options(client: &str, source: &Path) -> Options {
    Options {
        client: client.to_string(),
        source: source.to_str().unwrap().to_string(),
        ..Options::default()
    }
}

fn assert_installed(path: &Path, prefix: &str) {
    for name in FILES {
        let text = std::fs::read_to_string(path.join(name)).unwrap();
        assert_eq!(text, format!("{prefix} {name}"));
    }
}

#[test]
fn install_keeps_and_backs_up_a_changed_skill() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set_home(home.path())
        .set("CODEX_HOME", home.path().join("custom-codex"));
    let source = source("original");
    let mut options = options("both", source.path());
    let ctx = Context::background();
    let paths = install(&ctx, &options).unwrap();
    let want = [
        "custom-codex/skills/decepticon",
        ".claude/skills/decepticon",
    ];
    assert_eq!(paths, want.map(|path| home.path().join(path)));
    for path in &paths {
        assert_installed(path, "original");
    }
    assert_eq!(install(&ctx, &options).unwrap(), paths);

    let changed = paths[0].join("SKILL.md");
    std::fs::write(&changed, "user changes").unwrap();
    let err = install(&ctx, &options).unwrap_err().to_string();
    let want = format!(
        "{} already differs; use --force to back it up and replace it",
        paths[0].display()
    );
    assert_eq!(err, want);
    assert_eq!(std::fs::read_to_string(&changed).unwrap(), "user changes");

    options.force = true;
    install(&ctx, &options).unwrap();
    assert_installed(&paths[0], "original");
    let entries: Vec<String> = std::fs::read_dir(paths[0].parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "decepticon")
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let time = entries[0].strip_prefix("decepticon.backup-").unwrap();
    assert_eq!(time.len(), "20060102T150405.000000000".len(), "{time}");
    let backup = paths[0].with_file_name(&entries[0]).join("SKILL.md");
    assert_eq!(std::fs::read_to_string(backup).unwrap(), "user changes");
}

#[cfg(unix)]
#[test]
fn a_link_in_place_of_the_skill_is_refused() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set_home(home.path());
    let source = source("linked");
    let skills = home.path().join(".claude/skills");
    std::fs::create_dir_all(&skills).unwrap();
    let link = skills.join("decepticon");
    std::os::unix::fs::symlink(source.path(), &link).unwrap();
    let mut options = options("claude", source.path());
    options.force = true;
    let err = install(&Context::background(), &options).unwrap_err();
    let want = format!("{} exists and is not a directory", link.display());
    assert_eq!(err.to_string(), want);
}

#[test]
fn opencode_uses_the_xdg_directory() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set_home(home.path());
    let source = source("opencode");
    let custom = home.path().join("custom-config");
    for (setting, base) in [
        (PathBuf::new(), home.path().join(".config")),
        (custom.clone(), custom),
    ] {
        env.set("XDG_CONFIG_HOME", &setting);
        let options = options("opencode", source.path());
        let paths = install(&Context::background(), &options).unwrap();
        assert_eq!(paths, [base.join("opencode/skills/decepticon")]);
        assert_installed(&paths[0], "opencode");
    }
}

#[test]
fn unusable_options_are_refused() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set_home(home.path());
    let failure = |options: &Options| {
        let result = install(&Context::background(), options);
        result.unwrap_err().to_string()
    };
    let mut options = options("unknown", Path::new(""));
    let want = "client must be codex, claude, opencode, or both";
    assert_eq!(failure(&options), want);
    options.client = "claude".to_string();
    let want = "development builds require --from <skill-directory>";
    for version in ["", " dev ", "vdev"] {
        options.version = version.to_string();
        assert_eq!(failure(&options), want);
    }
    options.source = home.path().to_str().unwrap().to_string();
    let missing = home.path().join("SKILL.md");
    let err = failure(&options);
    let want = format!("read SKILL.md: open {}: ", missing.display());
    assert!(err.starts_with(&want), "{err}");
    assert!(!home.path().join(".claude").exists());
}

/// A release that serves `served` and lists the checksums of `listed`.
fn release(listed: &'static str, served: &'static str, files: &'static [&str]) -> String {
    serve(move |request| {
        let path = request.line.split(' ').nth(1).unwrap();
        if path == "/v1.2.3/agent-skill-checksums.txt" {
            let line = |name: &&str| {
                let digest = Sha256::digest(format!("{listed} {name}"));
                format!(
                    "{}  skills/decepticon/{name}\n",
                    go::hex(&digest).to_uppercase()
                )
            };
            return reply(200, files.iter().map(line).collect::<String>());
        }
        match path.strip_prefix("/v1.2.3/skills/decepticon/") {
            Some(name) => reply(200, format!("{served} {name}")),
            None => reply(404, ""),
        }
    })
}

#[test]
fn fetch_verifies_the_release_manifest() {
    let ctx = Context::background();
    let server = release("content of", "content of", &FILES);
    let bundle = fetch(&ctx, "1.2.3", &server, &server).unwrap();
    assert_eq!(
        bundle,
        FILES.map(|name| format!("content of {name}").into_bytes())
    );

    let failure = |server: &str, version| {
        let result = fetch(&ctx, version, server, server);
        result.unwrap_err().to_string()
    };
    let tampered = release("content of", "tampered", &FILES);
    assert_eq!(
        failure(&tampered, "1.2.3"),
        "checksum mismatch for SKILL.md"
    );
    let partial = release("content of", "content of", &["SKILL.md"]);
    let want = "skill checksums missing skills/decepticon/reference.md";
    assert_eq!(failure(&partial, "1.2.3"), want);
    let want =
        format!("fetch skill checksums: HTTP 404 from {server}/v9/agent-skill-checksums.txt");
    assert_eq!(failure(&server, "9"), want);
    let endless = serve(|_| reply(200, vec![b'x'; MAX_MANIFEST + 1]));
    let want = "fetch skill checksums: response exceeds 16384 bytes";
    assert_eq!(failure(&endless, "1.2.3"), want);
}

#[test]
fn a_directory_is_reported_even_if_the_next_one_fails() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set_home(home.path())
        .set("CODEX_HOME", home.path().join("codex"));
    let source = source("original");
    let options = options("both", source.path());
    let ctx = Context::background();
    let paths = install(&ctx, &options).unwrap();
    std::fs::write(paths[1].join(FILES[0]), "changed").unwrap();
    let mut reported = Vec::new();
    let failed = super::install(&ctx, &options, |path| reported.push(path.to_path_buf()));
    assert!(failed.is_err());
    assert_eq!(reported, paths[..1]);
}
