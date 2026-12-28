use std::cell::Cell;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use super::Mode;
use super::credentials::{EMPTY_CREDENTIAL_FILE, mount_fallback};
use super::launch::{RUNTIME_ENGAGEMENT, bind_runtime_engagement, inventory_dsn};
use super::request::Request;
use super::services::wait_until_ready;
use super::settings::{
    check_default_credentials, ensure_openshell_loopback_opt_in, ensure_quantum_api_token,
    is_missing, persist_host_os,
};
use super::updates::check_with;
use crate::cmd::compose_probe::check_compose_version;
use crate::cmd::desktop_runtime::parse_desktop_runtime;
use crate::cmd::onboard::system_check;
use crate::cmd::testing::desktop_env;
use crate::cobra::Invocation;
use crate::internal::compose::Compose;
use crate::internal::config::{self, Env};
use crate::internal::infracontrol::litellm_runtime_user_for;
use crate::internal::platform::go::{Command, Context, getenv};
use crate::internal::platform::testenv::{TestEnv, write_script};
use crate::internal::platform::testserver::{reply, serve};
use crate::internal::platform::{detect, host_os_family};
use crate::internal::runtime::{self, Runtime};

const OPT_IN: &str = "DECEPTICON_OPENSHELL_ALLOW_UNAUTHENTICATED";

fn env<const N: usize>(pairs: [(&str, &str); N]) -> Env {
    let pairs = pairs.into_iter();
    pairs
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

/// A home directory whose `.env` has this text.
fn home(process: &mut TestEnv, text: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".env"), text).unwrap();
    process.set("DECEPTICON_HOME", home.path());
    home
}

fn saved(home: &Path) -> String {
    std::fs::read_to_string(home.join(".env")).unwrap()
}

#[test]
fn windows_mounts_an_empty_file_for_an_absent_account() {
    let home = tempfile::tempdir().unwrap();
    let first = mount_fallback("windows", home.path()).unwrap();
    assert_eq!(Path::new(&first).parent(), Some(home.path()));
    let info = std::fs::symlink_metadata(&first).unwrap();
    assert!(info.is_file());
    assert_eq!(info.len(), 0);
    assert_eq!(info.permissions().mode() & 0o777, 0o600);
    assert_eq!(mount_fallback("windows", home.path()).unwrap(), first);
}

#[test]
fn windows_keeps_a_file_that_is_not_the_empty_one() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(EMPTY_CREDENTIAL_FILE);
    std::fs::write(&path, "existing user data").unwrap();
    let error = mount_fallback("windows", home.path()).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("empty credential mount {path:?} is not a zero-byte regular file")
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"existing user data");
}

#[test]
fn windows_does_not_follow_a_link() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("user-data");
    std::fs::write(&target, "").unwrap();
    std::os::unix::fs::symlink(&target, home.path().join(EMPTY_CREDENTIAL_FILE)).unwrap();
    assert!(mount_fallback("windows", home.path()).is_err());
}

#[test]
fn windows_takes_no_empty_file_that_is_not_regular() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(EMPTY_CREDENTIAL_FILE);
    let _socket = std::os::unix::net::UnixListener::bind(path).unwrap();
    assert!(mount_fallback("windows", home.path()).is_err());
}

#[test]
fn only_an_absent_file_is_missing() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("docker-compose.yml");
    assert!(is_missing(&path));
    // Following a link to itself fails, but there is something.
    std::os::unix::fs::symlink(&path, &path).unwrap();
    assert!(!is_missing(&path));
}

#[test]
fn an_existing_engagement_starts_without_an_update() {
    let _env = desktop_env(&[] as &[(&str, &str)]);
    let root = crate::cmd::root::command();
    let call = Invocation::of(&root, &["start"]);
    for (engagement, skips) in [("", false), ("eng", true)] {
        let mode = Mode {
            engagement,
            ..Mode::default()
        };
        let request = Request::read(&call, &[], &mode).unwrap();
        assert_eq!(request.skip_update, skips, "{engagement:?}");
    }
}

#[test]
fn the_inventory_is_on_the_published_port() {
    for (port, used) in [
        ("", "5432"),
        (" 6000 ", "6000"),
        ("x", "5432"),
        ("-1", "5432"),
    ] {
        let dsn = inventory_dsn(&env([("POSTGRES_PORT", port), ("POSTGRES_PASSWORD", "pw")]));
        let expected = format!("postgres://decepticon:pw@127.0.0.1:{used}/litellm?");
        assert!(dsn.starts_with(&expected), "{port:?}: {dsn}");
    }
    assert_eq!(inventory_dsn(&env([("POSTGRES_PORT", "65536")])), "");
}

#[test]
fn unix_mounts_the_null_device() {
    let home = tempfile::tempdir().unwrap();
    let source = mount_fallback("linux", home.path()).unwrap();
    assert_eq!(source, "/dev/null");
    assert!(!home.path().join(EMPTY_CREDENTIAL_FILE).exists());
}

#[test]
fn the_model_proxy_runs_as_the_owner_of_the_credentials() {
    for (goos, uid, gid, requested, expected) in [
        ("linux", 1234, 2345, "", Some("1234:2345")),
        ("windows", -1, -1, "", Some("10001:10001")),
        ("linux", 1234, 2345, "3456:4567", Some("3456:4567")),
        ("linux", 1234, 2345, "0:0", None),
        ("linux", 1234, 2345, "user:group", None),
    ] {
        let user = litellm_runtime_user_for(goos, uid, gid, requested).ok();
        assert_eq!(user.as_deref(), expected, "{goos} {requested}");
    }
}

fn asks_for_update(auto_update: &str, skip: bool) -> bool {
    let asked = Cell::new(false);
    check_with(&env([("AUTO_UPDATE", auto_update)]), skip, |_| {
        asked.set(true);
        Ok(false)
    });
    asked.get()
}

#[test]
fn an_update_is_offered_unless_it_is_turned_off() {
    let asking = [
        "",
        "  ",
        "true",
        "1",
        "yes",
        "on",
        "TRUE",
        "prompt",
        "ask",
        "interactive",
        "PROMPT",
        "disabled",
        "skip",
        "garbage",
    ];
    for value in asking {
        assert!(asks_for_update(value, false), "{value}");
        assert!(!asks_for_update(value, true), "{value}");
    }
    for value in ["false", "0", "no", "off", " OFF "] {
        assert!(!asks_for_update(value, false), "{value}");
    }
}

const CUSTOM: [(&str, &str); 4] = [
    ("LITELLM_MASTER_KEY", "sk-9f2c1a7b3d5e"),
    ("LITELLM_SALT_KEY", "sk-salt-7c6b5a4d3e2f"),
    ("POSTGRES_PASSWORD", "x9k2m4p7q1"),
    ("NEO4J_PASSWORD", "n8v7c6x5z4"),
];

#[test]
fn a_published_or_missing_credential_stops_the_start() {
    let mut process = TestEnv::lock();
    process.set("DECEPTICON_HOME", "/home/me/.decepticon");
    assert!(check_default_credentials(&env(CUSTOM)).is_ok());
    for (name, published) in [
        ("LITELLM_MASTER_KEY", "sk-decepticon-master"),
        ("LITELLM_SALT_KEY", "sk-decepticon-salt-change-me"),
        ("LITELLM_SALT_KEY", "sk-decepticon-salt"),
        ("POSTGRES_PASSWORD", "decepticon"),
        ("NEO4J_PASSWORD", "decepticon-graph"),
        ("LITELLM_MASTER_KEY", "   "),
        ("LITELLM_SALT_KEY", "   "),
        ("POSTGRES_PASSWORD", "   "),
        ("NEO4J_PASSWORD", "   "),
    ] {
        let mut env = env(CUSTOM);
        env.insert(name.to_owned(), published.to_owned());
        let error = check_default_credentials(&env).unwrap_err().to_string();
        assert!(error.contains(&format!(".env: {name}.\n")), "{error}");
        env.remove(name);
        assert!(check_default_credentials(&env).is_err(), "{name}");
    }
}

#[test]
fn unauthenticated_admission_is_allowed_once() {
    let mut process = TestEnv::lock();
    process.set(OPT_IN, "");
    let home = home(&mut process, "LITELLM_MASTER_KEY=custom-master\n");
    let mut env = env([("LITELLM_MASTER_KEY", "custom-master")]);
    ensure_openshell_loopback_opt_in(&mut env).unwrap();
    assert_eq!(env[OPT_IN], "1");
    assert_eq!(getenv(OPT_IN), "1");
    let written = saved(home.path());
    assert_eq!(config::load_env(config::env_path()).unwrap()[OPT_IN], "1");
    ensure_openshell_loopback_opt_in(&mut env).unwrap();
    assert_eq!(env[OPT_IN], "1");
    assert_eq!(saved(home.path()), written);
}

#[test]
fn a_chosen_admission_stays_and_the_process_wins() {
    let mut process = TestEnv::lock();
    for (inherited, file, expected) in [("", "0", "0"), ("0", "1", "0"), ("1", "0", "1")] {
        process.set(OPT_IN, inherited);
        let text = format!("{OPT_IN}={file}\n");
        let home = home(&mut process, &text);
        let mut env = env([(OPT_IN, file)]);
        ensure_openshell_loopback_opt_in(&mut env).unwrap();
        assert_eq!(env[OPT_IN], expected);
        assert_eq!(getenv(OPT_IN), expected);
        assert_eq!(saved(home.path()), text);
    }
}

#[test]
fn an_earlier_installation_gets_one_token() {
    const TOKEN: &str = "DECEPTICON_QUANTUM_API_TOKEN";
    let mut process = TestEnv::lock();
    process.set(TOKEN, "");
    let home = home(&mut process, "EXISTING=keep\n");
    let mut env = env([("EXISTING", "keep")]);
    ensure_quantum_api_token(&mut env).unwrap();
    let token = getenv(TOKEN);
    assert_eq!((token.len(), &env[TOKEN]), (64, &token));
    let saved_env = config::load_env(config::env_path()).unwrap();
    assert_eq!(saved_env[TOKEN], token);
    assert_eq!(saved_env["EXISTING"], "keep");

    let written = saved(home.path());
    process.set(TOKEN, "");
    ensure_quantum_api_token(&mut env).unwrap();
    assert_eq!(getenv(TOKEN), token);
    process.set(TOKEN, " mine ");
    ensure_quantum_api_token(&mut env).unwrap();
    assert_eq!(env[TOKEN], "mine");
    assert_eq!(saved(home.path()), written);
}

/// A token that only this process knows would lock out later commands.
#[test]
fn a_token_that_cannot_be_saved_is_not_used() {
    const TOKEN: &str = "DECEPTICON_QUANTUM_API_TOKEN";
    let mut process = TestEnv::lock();
    process.set(TOKEN, "");
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".env")).unwrap();
    process.set("DECEPTICON_HOME", home.path());
    let mut env = Env::default();
    ensure_quantum_api_token(&mut env).unwrap_err();
    assert_eq!(getenv(TOKEN), "");
    assert!(!env.contains_key(TOKEN));
}

#[test]
fn only_the_family_of_the_host_is_recorded() {
    let mut process = TestEnv::lock();
    process.set("DECEPTICON_HOST_OS", "");
    let _home = home(&mut process, "DECEPTICON_TELEMETRY=off\n");
    let mut env = env([("DECEPTICON_TELEMETRY", "off")]);
    persist_host_os(&mut env);
    let family = host_os_family();
    assert!(!family.is_empty());
    assert_eq!(env["DECEPTICON_HOST_OS"], family);
    assert_eq!(getenv("DECEPTICON_HOST_OS"), family);
    let saved = config::load_env(config::env_path()).unwrap();
    assert_eq!(saved["DECEPTICON_HOST_OS"], family);
    assert_eq!(saved["DECEPTICON_TELEMETRY"], "off");
}

#[test]
fn readiness_asks_from_where_the_client_runs() {
    let mut process = TestEnv::lock();
    process.set("DECEPTICON_STARTUP_TIMEOUT_SECONDS", "1");
    let dir = tempfile::tempdir().unwrap();
    const READY: &str = r#"[{"graph_id":"decepticon"}]"#;
    let server = serve(|_| reply(200, READY));
    let port = server.rsplit(':').next().unwrap();
    process.unset("LANGGRAPH_PORT");
    for (for_host, port, answer, ready) in [
        (false, "invalid-host", READY, true),
        (true, "invalid-host", READY, false),
        (false, port, "[]", false),
        (true, port, "[]", true),
    ] {
        let script = format!("#!/bin/sh\nprintf '%s' '{answer}'\n");
        let compose = Compose {
            home: dir.path().to_path_buf(),
            runtime: Runtime {
                bin: write_script(dir.path(), "docker", &script)
                    .to_string_lossy()
                    .into_owned(),
                ..Runtime::default()
            },
            ..Compose::default()
        };
        let env = env([("LANGGRAPH_PORT", port)]);
        let result = wait_until_ready(&Context::background(), &compose, &env, for_host);
        assert_eq!(result.is_ok(), ready, "{for_host} {port}: {result:?}");
    }
}

/// The desktop app once declared nothing, and the runtime then took its
/// workspace for a shared one.
#[test]
fn every_start_declares_its_engagement() {
    let key = "k".repeat(24);
    for (existing, provider, model, key) in [
        (false, "", "", ""),
        (true, "", "", ""),
        (true, "openai", "openai/gpt-5", key.as_str()),
    ] {
        let _process = crate::cmd::testing::desktop_env(&[
            ("PROVIDER", provider),
            ("MODEL", model),
            ("API_KEY", key),
            ("AUTH_FILE", ""),
        ]);
        let previous = getenv(RUNTIME_ENGAGEMENT);
        let desktop = parse_desktop_runtime(existing).unwrap();
        assert_eq!(desktop.is_some(), !provider.is_empty());
        bind_runtime_engagement("acme-web");
        assert_eq!(getenv(RUNTIME_ENGAGEMENT), "acme-web");
        crate::internal::platform::go::setenv(RUNTIME_ENGAGEMENT, &previous);
    }
}

#[test]
fn podman_alone_is_enough() {
    let mut process = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let script = "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$PODMAN_TEST_LOG\"\ncase \"$*\" in\n  'info'*|'version'*|'compose --help'|'compose version') exit 0 ;;\n  *) exit 9 ;;\nesac\n";
    write_script(dir.path(), "podman", script);
    process
        .set("PATH", dir.path())
        .set("PODMAN_TEST_LOG", &log)
        .set("DECEPTICON_CONTAINER_RUNTIME", "");

    let system = detect();
    assert!(system.ready(), "{}", system.runtime_hint());
    let shown = system_check(&system);
    assert!(
        shown.contains("Runtime  podman · running · compose"),
        "{shown}"
    );
    let runtime = runtime::detect().unwrap();
    let mut args = runtime.compose_args.clone();
    args.push("version".to_owned());
    let probe = |ctx: &Context| Command::new(&runtime.bin, &args).combined_output(ctx);
    check_compose_version(&Context::background(), &runtime.name, probe).unwrap();
    assert_eq!(Compose::new_with_runtime(runtime).runtime.name, "podman");
    let calls = std::fs::read_to_string(log).unwrap();
    assert!(calls.contains("compose version"), "{calls}");
}
