use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::bhce::{BhceUpdates, VolumePresence, ensure, ensure_quietly};
use super::database::{neo4j_statement, rotate_neo4j_password};
use super::state::{back_up, completion_path, load_or_create};
use super::*;
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testserver::{Reply, Request, reply, serve};

const MIGRATE_ALL: &str = "LITELLM_MASTER_KEY=sk-decepticon-master\nLITELLM_SALT_KEY=sk-decepticon-salt-change-me\nPOSTGRES_PASSWORD=decepticon\nNEO4J_PASSWORD=decepticon-graph\n";
const FRESH: &str = "LITELLM_MASTER_KEY=fresh-master\nLITELLM_SALT_KEY=fresh-salt\nPOSTGRES_PASSWORD=fresh-postgres\nNEO4J_PASSWORD=fresh-neo4j\n";

struct Home {
    env: TestEnv,
    dir: tempfile::TempDir,
    path: PathBuf,
}

fn home(text: &str) -> Home {
    let mut env = TestEnv::lock();
    let dir = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", dir.path())
        .set("DECEPTICON_COMPOSE_PROJECT", "")
        .set("DECEPTICON_STACK_NAME", "first")
        .unset("NEO4J_HTTP_PORT");
    let path = dir.path().join(".env");
    std::fs::write(&path, text).unwrap();
    Home { env, dir, path }
}

impl Home {
    fn load(&self) -> Env {
        config::load_env(&self.path).unwrap()
    }
}

fn env(pairs: &[(&str, &str)]) -> Env {
    let owned = |(key, value): &(&str, &str)| ((*key).to_owned(), (*value).to_owned());
    pairs.iter().map(owned).collect()
}

fn assert_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{}", path.display());
    }
    assert!(path.is_file());
}

/// Records each change, and the credentials it was made with.
#[derive(Default)]
struct Recorder {
    calls: Vec<String>,
    neo4j_fails: bool,
}

impl Databases for Recorder {
    fn up(&mut self, _env: &mut Env) -> Result<()> {
        self.calls.push("up".to_owned());
        Ok(())
    }

    fn rotate_postgres(&mut self, password: &str) -> Result<()> {
        self.calls.push(format!("postgres {password}"));
        Ok(())
    }

    fn rotate_neo4j(&mut self, env: &Env, password: &str) -> Result<()> {
        let old = &env["NEO4J_PASSWORD"];
        self.calls.push(format!("neo4j {old} {password}"));
        if std::mem::take(&mut self.neo4j_fails) {
            return Err("database unavailable".into());
        }
        Ok(())
    }
}

#[test]
fn a_custom_database_password_stays() {
    let home = home(
        "LITELLM_MASTER_KEY=sk-decepticon-master\nLITELLM_SALT_KEY=sk-decepticon-salt-change-me\nPOSTGRES_PASSWORD=custom-postgres\nNEO4J_PASSWORD=custom-neo4j\nDECEPTICON_AUTH_PRIORITY=openai_oauth\n",
    );
    let mut env = home.load();
    migrate_legacy_credentials(&mut env).unwrap();
    migrate_legacy_credentials(&mut env).unwrap();
    assert_ne!(env["LITELLM_MASTER_KEY"], "sk-decepticon-master");
    assert_eq!(env[LEGACY_SALT_MARKER], "true");
    assert_eq!(env["LITELLM_SALT_KEY"], PUBLISHED_SALT);
    assert_eq!(env["POSTGRES_PASSWORD"], "custom-postgres");
    assert_eq!(env["NEO4J_PASSWORD"], "custom-neo4j");
    assert!(default_credentials(&env).is_empty());
    assert_eq!(env, home.load());
}

#[test]
fn a_fresh_installation_is_left_alone() {
    let home = home(FRESH);
    let mut databases = Recorder::default();
    migrate_with(&mut home.load(), &mut databases).unwrap();
    assert!(databases.calls.is_empty());
    assert_eq!(std::fs::read_to_string(&home.path).unwrap(), FRESH);
    assert_eq!(std::fs::read_dir(home.dir.path()).unwrap().count(), 1);

    std::fs::create_dir(state::backup_path(&home.path)).unwrap();
    let err = migrate_with(&mut home.load(), &mut databases).unwrap_err();
    assert!(err.to_string().starts_with("read previous credentials: "));
}

#[test]
fn every_stack_in_a_home_is_upgraded_once() {
    let mut home = home(MIGRATE_ALL);
    let mut env = home.load();
    let mut databases = Recorder::default();
    migrate_with(&mut env, &mut databases).unwrap();
    let (postgres, neo4j) = (&env["POSTGRES_PASSWORD"], &env["NEO4J_PASSWORD"]);
    assert!(postgres.len() > 16 && neo4j.len() > 16);
    let upgrade = [
        "up".to_owned(),
        format!("postgres {postgres}"),
        format!("neo4j decepticon-graph {neo4j}"),
    ];
    assert_eq!(databases.calls, upgrade);
    let first = completion_path(home.dir.path());
    assert_private(&first);
    let backup = state::backup_path(&home.path);
    assert_private(&backup);
    assert_eq!(std::fs::read_to_string(backup).unwrap(), MIGRATE_ALL);
    assert!(!home.dir.path().join(".credential-migration.json").exists());

    home.env.set("DECEPTICON_STACK_NAME", "second");
    let second = completion_path(home.dir.path());
    assert_ne!(first, second);
    for calls in [&upgrade[..], &[]] {
        let mut databases = Recorder::default();
        let mut loaded = home.load();
        migrate_with(&mut loaded, &mut databases).unwrap();
        assert_eq!(databases.calls, calls);
        assert_eq!(
            loaded, env,
            "the running configuration keeps the new password"
        );
        assert_private(&second);
    }
}

#[test]
fn a_failed_database_is_tried_again() {
    let home = home(FRESH);
    let backup = state::backup_path(&home.path);
    std::fs::write(backup, "POSTGRES_PASSWORD=decepticon\n").unwrap();
    let mut databases = Recorder {
        neo4j_fails: true,
        ..Recorder::default()
    };
    let err = migrate_with(&mut home.load(), &mut databases).unwrap_err();
    assert_eq!(
        err.to_string(),
        "rotate Neo4j password for this stack: database unavailable"
    );
    let marker = completion_path(home.dir.path());
    assert!(!marker.exists());
    migrate_with(&mut home.load(), &mut databases).unwrap();
    assert!(marker.exists());
    let attempt = ["up", "postgres fresh-postgres", "neo4j  fresh-neo4j"];
    assert_eq!(databases.calls, [attempt, attempt].concat());
}

#[test]
fn an_interrupted_upgrade_continues_with_the_same_passwords() {
    let home = home(MIGRATE_ALL);
    let mut databases = Recorder {
        neo4j_fails: true,
        ..Recorder::default()
    };
    let err = migrate_with(&mut home.load(), &mut databases).unwrap_err();
    assert_eq!(
        err.to_string(),
        "rotate Neo4j password: database unavailable"
    );
    assert_eq!(std::fs::read_to_string(&home.path).unwrap(), MIGRATE_ALL);
    let state = home.dir.path().join(".credential-migration.json");
    assert_private(&state);
    let updates = load_or_create(&state, &home.load()).unwrap();
    assert_eq!(updates[LEGACY_SALT_MARKER], "true");
    assert!(!updates.contains_key("LITELLM_SALT_KEY"));
    migrate_with(&mut home.load(), &mut databases).unwrap();
    let (failed, repeated) = databases.calls.split_at(3);
    assert_eq!(failed, repeated);
    let saved = home.load();
    for (key, value) in updates {
        assert_eq!(saved[&key], value, "{key}");
    }
}

#[test]
fn a_damaged_state_stops_the_upgrade() {
    let home = home(MIGRATE_ALL);
    let state = home.dir.path().join(".credential-migration.json");
    for text in ["", "{", "{}", r#"{"updates":{}}"#] {
        std::fs::write(&state, text).unwrap();
        let mut databases = Recorder::default();
        let err = migrate_with(&mut home.load(), &mut databases).unwrap_err();
        let expected = format!("invalid credential migration state at {}", state.display());
        assert_eq!(err.to_string(), expected);
        assert!(databases.calls.is_empty());
    }
}

#[test]
fn a_missing_salt_is_written_out() {
    let dir = tempfile::tempdir().unwrap();
    let custom = env(&[
        ("LITELLM_MASTER_KEY", "sk-custom-master"),
        ("POSTGRES_PASSWORD", "custom-postgres"),
        ("NEO4J_PASSWORD", "custom-neo4j"),
    ]);
    let updates = load_or_create(&dir.path().join("state"), &custom).unwrap();
    let salt = [
        ("LITELLM_SALT_KEY", PUBLISHED_SALT),
        (LEGACY_SALT_MARKER, "true"),
    ];
    assert_eq!(updates, env(&salt));
}

#[test]
fn only_a_retained_salt_may_be_published() {
    let mut env = env(&[
        ("LITELLM_MASTER_KEY", "sk-custom-master"),
        ("LITELLM_SALT_KEY", PUBLISHED_SALT),
        ("POSTGRES_PASSWORD", "custom-postgres"),
        ("NEO4J_PASSWORD", " decepticon-graph "),
        (LEGACY_SALT_MARKER, "true"),
    ]);
    assert_eq!(default_credentials(&env), ["NEO4J_PASSWORD"]);
    env.insert("NEO4J_PASSWORD".to_owned(), "custom-neo4j".to_owned());
    assert!(default_credentials(&env).is_empty());
    env.insert(LEGACY_SALT_MARKER.to_owned(), "yes".to_owned());
    assert_eq!(default_credentials(&env), ["LITELLM_SALT_KEY"]);
    env.insert(LEGACY_SALT_MARKER.to_owned(), "true".to_owned());
    env.insert("LITELLM_SALT_KEY".to_owned(), " ".to_owned());
    assert_eq!(default_credentials(&env), ["LITELLM_SALT_KEY"]);
}

#[test]
fn the_backup_is_the_first_copy() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    for text in [
        "POSTGRES_PASSWORD=decepticon\n",
        "POSTGRES_PASSWORD=custom\n",
    ] {
        std::fs::write(&path, text).unwrap();
        back_up(&path).unwrap();
    }
    let backup = state::backup_path(&path);
    assert_private(&backup);
    let text = std::fs::read_to_string(backup).unwrap();
    assert_eq!(text, "POSTGRES_PASSWORD=decepticon\n");
}

mod bhce_credentials {
    use super::*;

    const KEYS: [&str; 4] = [
        "BHCE_DEFAULT_ADMIN_PASSWORD",
        "BHCE_JWT_SIGNING_KEY",
        "BHCE_NEO4J_PASSWORD",
        "BHCE_POSTGRES_PASSWORD",
    ];

    /// The credentials after a repair, with the volumes in this state.
    fn repaired(text: &str, neo4j: VolumePresence, postgres: VolumePresence) -> (Env, BhceUpdates) {
        let home = home(text);
        let mut env = home.load();
        let presence = |volume: &str| match volume {
            "bhce_neo4j_data" => neo4j,
            "postgres_data" => postgres,
            _ => panic!("{volume}"),
        };
        let changed = ensure(&mut env, &presence).unwrap().unwrap();
        assert_eq!(env, home.load());
        let before = env.clone();
        drop(ensure(&mut env, &presence).unwrap());
        assert_eq!(env, before, "a second repair changes nothing");
        (env, changed)
    }

    fn is_published(env: &Env, key: &str) -> bool {
        is_legacy_credential(env, key)
    }

    #[test]
    fn missing_and_published_values_are_replaced() {
        let text = "BHCE_POSTGRES_PASSWORD=custom\nBHCE_NEO4J_PASSWORD=decepticon-bhce-graph\nPOSTGRES_PASSWORD=decepticon\nNEO4J_PASSWORD=decepticon-graph\n";
        let (env, changed) = repaired(text, VolumePresence::Absent, VolumePresence::Absent);
        assert_eq!(env["BHCE_POSTGRES_PASSWORD"], "custom");
        assert!(KEYS.iter().all(|key| !is_published(&env, key)));
        assert!(changed.generated_any && !changed.kept_existing);
        // The migration owns these.
        assert_eq!(env["POSTGRES_PASSWORD"], "decepticon");
        assert_eq!(env["NEO4J_PASSWORD"], "decepticon-graph");
    }

    #[test]
    fn a_volume_that_may_exist_keeps_its_password() {
        let published = "BHCE_POSTGRES_PASSWORD=bhce-decepticon-local\nBHCE_NEO4J_PASSWORD=decepticon-bhce-graph\nBHCE_DEFAULT_ADMIN_PASSWORD=DecepticonBhceLocal2026!\n";
        for text in [published, "LITELLM_MASTER_KEY=custom-master\n"] {
            for presence in [VolumePresence::Present, VolumePresence::Unknown] {
                let (env, changed) = repaired(text, presence, presence);
                assert_eq!(env["BHCE_NEO4J_PASSWORD"], "decepticon-bhce-graph");
                assert_eq!(
                    env["BHCE_DEFAULT_ADMIN_PASSWORD"],
                    "DecepticonBhceLocal2026!"
                );
                assert!(!is_published(&env, "BHCE_POSTGRES_PASSWORD"));
                assert!(!is_published(&env, "BHCE_JWT_SIGNING_KEY"));
                assert!(changed.generated_any && changed.kept_existing);
                let written = changed.updates.contains_key("BHCE_NEO4J_PASSWORD");
                assert_eq!(written, text != published);
            }
        }
    }

    #[test]
    fn the_admin_account_is_in_the_postgres_volume() {
        let text = "BHCE_DEFAULT_ADMIN_PASSWORD=DecepticonBhceLocal2026!\nBHCE_NEO4J_PASSWORD=decepticon-bhce-graph\n";
        let (env, _) = repaired(text, VolumePresence::Absent, VolumePresence::Present);
        assert!(is_published(&env, "BHCE_DEFAULT_ADMIN_PASSWORD"));
        assert!(!is_published(&env, "BHCE_NEO4J_PASSWORD"));
    }

    #[test]
    fn commands_repair_an_existing_file_only() {
        let home = home("LITELLM_MASTER_KEY=custom-master\n");
        ensure_quietly(&|_| VolumePresence::Absent);
        assert!(KEYS.iter().all(|key| !is_published(&home.load(), key)));
        std::fs::remove_file(&home.path).unwrap();
        ensure_quietly(&|_| VolumePresence::Absent);
        assert!(!home.path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_engine_tells_which_volumes_exist() {
        use crate::cmd::testing::fake_docker;
        let mut home = home("LITELLM_MASTER_KEY=custom-master\n");
        let script = r#"#!/bin/sh
[ "$1" = volume ] || exit 0
echo "$*" >> "$(dirname "$0")/calls"
case "$3" in
  decepticon-first_bhce_neo4j_data) echo "Error: No such volume: $3" >&2; exit 1 ;;
  *) echo "Cannot connect to the Docker daemon" >&2; exit 1 ;;
esac
"#;
        let bin = tempfile::tempdir().unwrap();
        fake_docker(&mut home.env, bin.path(), script);
        let mut env = home.load();
        ensure_bhce_credentials(&mut env).unwrap();
        assert!(!is_published(&env, "BHCE_NEO4J_PASSWORD"));
        assert!(is_published(&env, "BHCE_DEFAULT_ADMIN_PASSWORD"));
        assert_eq!(
            std::fs::read_to_string(bin.path().join("calls")).unwrap(),
            "volume inspect decepticon-first_postgres_data\nvolume inspect decepticon-first_bhce_neo4j_data\n"
        );
    }
}

/// `neo4j:<password>` as Neo4j's transaction endpoint sees it.
fn login(request: &Request) -> String {
    use base64::Engine as _;
    let header = request
        .headers
        .iter()
        .find(|(name, _)| name == "authorization");
    let encoded = header.unwrap().1.strip_prefix("Basic ").unwrap();
    let decoded = base64::engine::general_purpose::STANDARD.decode(encoded);
    String::from_utf8(decoded.unwrap()).unwrap()
}

/// A Neo4j with a password that the ALTER statement changes, and its log.
fn neo4j(password: &str, ignore_change: bool) -> (String, Arc<Mutex<Vec<String>>>) {
    let current = Mutex::new(format!("neo4j:{password}"));
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    let base = serve(move |request| -> Reply {
        assert_eq!(request.line, "POST /db/system/tx/commit HTTP/1.1");
        let mut current = current.lock().unwrap();
        if login(request) != *current {
            return reply(401, "");
        }
        seen.lock().unwrap().push(request.body.clone());
        if request.body.contains("ALTER") && !ignore_change {
            *current = "neo4j:new-secret".to_owned();
        }
        reply(200, r#"{"results":[{}],"errors":[]}"#)
    });
    (base, log)
}

#[test]
fn neo4j_rotates_once_and_checks_the_result() {
    let mut home = home("");
    let (base, log) = neo4j("decepticon-graph", false);
    let port = base.rsplit(':').next().unwrap();
    home.env.set("NEO4J_HTTP_PORT", port);
    let old = env(&[
        ("NEO4J_HTTP_PORT", "1"),
        ("NEO4J_PASSWORD", "decepticon-graph"),
    ]);
    rotate_neo4j_password(&old, "new-secret").unwrap();
    rotate_neo4j_password(&old, "new-secret").unwrap();
    let show = r#"{"statements":[{"parameters":null,"statement":"SHOW CURRENT USER"}]}"#;
    let alter = r#"{"statements":[{"parameters":{"new":"new-secret","old":"decepticon-graph"},"statement":"ALTER CURRENT USER SET PASSWORD FROM $old TO $new"}]}"#;
    assert_eq!(*log.lock().unwrap(), [show, alter, show, show]);
}

#[test]
fn neo4j_problems_keep_the_old_state() {
    let mut home = home("");
    let old = env(&[("NEO4J_PASSWORD", "decepticon-graph")]);
    let mut rotate = |port: &str| {
        home.env.set("NEO4J_HTTP_PORT", port);
        rotate_neo4j_password(&old, "new-secret")
            .unwrap_err()
            .to_string()
    };
    for port in ["0", "65536", "http", "1/x"] {
        assert_eq!(rotate(port), "invalid NEO4J_HTTP_PORT", "{port}");
    }
    let (unknown, _) = neo4j("other", false);
    let (stuck, _) = neo4j("decepticon-graph", true);
    assert_eq!(
        rotate(unknown.rsplit(':').next().unwrap()),
        "neither existing nor pending Neo4j password authenticates; migration state retained"
    );
    assert_eq!(
        rotate(stuck.rsplit(':').next().unwrap()),
        "Neo4j did not accept the upgraded password"
    );
}

#[test]
fn a_cypher_error_is_no_success() {
    let error = r#"{"results":[],"errors":[{"code":"Neo.ClientError.Statement.SemanticError"}]}"#;
    for (status, body, expected) in [
        (
            200,
            error,
            "Neo4j returned Neo.ClientError.Statement.SemanticError",
        ),
        (503, "", "Neo4j returned HTTP 503"),
    ] {
        let base = serve(move |_| reply(status, body));
        let result = neo4j_statement(&base, "password", "SHOW CURRENT USER", None);
        assert_eq!(result.unwrap_err().to_string(), expected);
    }
}

#[cfg(unix)]
#[test]
fn postgres_gets_the_password_on_standard_input() {
    use crate::cmd::testing::fake_docker;
    let mut home = home(MIGRATE_ALL);
    let bin = tempfile::tempdir().unwrap();
    let script = r#"#!/bin/sh
dir=$(dirname "$0")
[ "$1" = exec ] || exit 0
echo "$*" >> "$dir/calls"
cat >> "$dir/statements"
[ ! -f "$dir/broken" ]
"#;
    fake_docker(&mut home.env, bin.path(), script);
    let (base, _) = neo4j("decepticon-graph", false);
    let mut env = home.load();
    let port = base.rsplit(':').next().unwrap();
    env.insert("NEO4J_HTTP_PORT".to_owned(), port.to_owned());
    std::fs::write(bin.path().join("broken"), "").unwrap();
    let err = migrate_legacy_credentials(&mut env.clone()).unwrap_err();
    let expected = "rotate PostgreSQL password: psql failed: exit status 1";
    assert_eq!(err.to_string(), expected);
    std::fs::remove_file(bin.path().join("broken")).unwrap();

    // Neo4j only knows the password of this test, so its own step fails next.
    let state = home.dir.path().join(".credential-migration.json");
    let password = load_or_create(&state, &env).unwrap()["POSTGRES_PASSWORD"].clone();
    home.env.set("NEO4J_HTTP_PORT", port);
    let err = migrate_legacy_credentials(&mut env)
        .unwrap_err()
        .to_string();
    assert!(err.starts_with("rotate Neo4j password: "), "{err}");
    let read = |name: &str| std::fs::read_to_string(bin.path().join(name)).unwrap();
    let statement = format!("ALTER ROLE decepticon WITH PASSWORD '{password}';\n");
    assert_eq!(read("statements"), statement.repeat(2));
    let call =
        "exec -i decepticon-first-postgres psql -U decepticon -d postgres -v ON_ERROR_STOP=1\n";
    assert_eq!(read("calls"), call.repeat(2));
}
