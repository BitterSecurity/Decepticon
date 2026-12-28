use super::helper::{PROGRAM, PROGRAM_ENV, container_args};
use super::mounts::Mount;
use super::store::PROBE;
use super::*;
use crate::internal::config::Env;
use crate::internal::migrate::tests::Home;
#[cfg(unix)]
use crate::internal::platform::go::Context;
#[cfg(unix)]
use crate::internal::platform::testenv::{TestEnv, write_script};
use std::path::{Path, PathBuf};

const OPS: &str = ".langgraph_ops.pckl";
const SOURCE: &str = "DECEPTICON_PYTHON_CHECKPOINT_SOURCE";

fn seed(home: &Path) -> PathBuf {
    let store = home.join(".langgraph_api");
    std::fs::create_dir(&store).unwrap();
    std::fs::write(store.join(OPS), "ops").unwrap();
    std::fs::write(store.join(".langgraph_checkpoint.1.pckl"), "data").unwrap();
    store
}

/// An installation with a store and no container engine.
fn installed() -> (Home, PathBuf) {
    let mut home = Home::new("DECEPTICON_TELEMETRY=off\n", &[]);
    let store = seed(home.path());
    let empty = home.path().join("empty");
    home.vars().set(SOURCE, &store).set("PATH", empty);
    (home, store)
}

/// The note of `decepticon migrate`, whether it asked, and the recorded answers.
fn migrated(home: &Home, is_tty: bool, answer: Result<bool>) -> (Result<String>, bool, [bool; 2]) {
    let asked = std::cell::Cell::new(false);
    let mut confirm = |_: &Question<'_>| {
        asked.set(true);
        answer.clone()
    };
    let mut note = Ok(String::new());
    home.with_confirm(is_tty, &mut confirm, |ctx| note = migrate(ctx));
    let acks = [MIGRATED_ID, DECLINED_ID].map(|id| home.acked(id));
    (note, asked.get(), acks)
}

/// Whether a start is allowed.
fn gate(home: &Home) -> std::result::Result<(), String> {
    let mut result = Ok(());
    home.with_confirm(false, &mut |_| unreachable!(), |ctx| {
        result = require_decision(ctx);
    });
    result.map_err(|err| err.to_string())
}

const UNDECIDED: &str =
    "existing Python checkpoints need an upgrade choice; run decepticon migrate";

#[test]
fn a_start_waits_for_a_decision_and_only_a_terminal_can_give_it() {
    let (home, store) = installed();
    assert_eq!(gate(&home), Err(UNDECIDED.to_string()));
    let (note, asked, acks) = migrated(&home, false, Ok(true));
    let failure = "run decepticon migrate in an interactive terminal";
    assert_eq!(note.unwrap_err().to_string(), failure);
    assert_eq!((asked, acks), (false, [false, false]));

    let (note, asked, acks) = migrated(&home, true, Err(Error::new("user aborted")));
    let failure = "Python checkpoint migration choice: user aborted";
    assert_eq!(note.unwrap_err().to_string(), failure);
    assert_eq!((asked, acks), (true, [false, false]));
    assert_eq!(gate(&home), Err(UNDECIDED.to_string()));

    // A "no" needs the database that it is about.
    let (note, asked, acks) = migrated(&home, true, Ok(false));
    let failure = "cannot inspect existing Quantum target: postgres is not reachable and no container runtime is available";
    assert_eq!(note.unwrap_err().to_string(), failure);
    assert_eq!((asked, acks), (true, [false, false]));
    assert_eq!(std::fs::read(store.join(OPS)).unwrap(), b"ops");
}

#[test]
fn a_failed_copy_is_not_recorded() {
    let (mut home, _) = installed();
    let fail = |home: &Home| {
        let (note, asked, acks) = migrated(home, true, Ok(true));
        assert_eq!((asked, acks), (true, [false, false]));
        note.unwrap_err().to_string()
    };
    // Nothing listens on the port.
    std::fs::write(home.path().join(".env"), "POSTGRES_PORT=1\n").unwrap();
    let failure = "postgres is not reachable and no container runtime is available";
    assert_eq!(fail(&home), failure);
    std::fs::write(home.path().join(".env"), "POSTGRES_PORT=0\n").unwrap();
    assert_eq!(fail(&home), "invalid POSTGRES_PORT \"0\"");
    home.vars().set(SOURCE, "");
    let failure = "cannot inspect Python checkpoint volume: container runtime unavailable";
    std::fs::remove_dir_all(home.path().join(".langgraph_api")).unwrap();
    assert_eq!(gate(&home), Err(failure.to_string()));
}

#[test]
fn a_recorded_copy_needs_its_original() {
    let (mut home, store) = installed();
    crate::internal::migrate::mark_acked(home.path(), MIGRATED_ID).unwrap();
    std::fs::write(home.path().join(".env"), "POSTGRES_PORT=1\n").unwrap();
    let start = |home: &Home| gate(home).unwrap_err();
    let failure = "cannot verify migrated Quantum checkpoints: postgres is not reachable and no container runtime is available";
    assert_eq!(start(&home), failure);
    std::fs::remove_file(store.join(OPS)).unwrap();
    let failure = format!(
        "cannot verify original Python checkpoints: incomplete Python checkpoint store {}",
        store.display()
    );
    assert_eq!(start(&home), failure);
    home.vars().set(SOURCE, "").set("PATH", "");
    std::fs::remove_dir_all(&store).unwrap();
    assert!(start(&home).starts_with("cannot verify original Python checkpoints: "));
    assert!(migrated(&home, true, Ok(true)).0.is_err());
}

#[test]
fn a_store_that_is_missing_incomplete_or_unreadable_is_no_fresh_install() {
    let (mut home, store) = installed();
    let missing = home.path().join("missing");
    home.vars().set(SOURCE, &missing);
    let failure = format!(
        "Python checkpoint source {} does not exist",
        missing.display()
    );
    assert_eq!(gate(&home), Err(failure));
    assert!(migrated(&home, true, Ok(true)).0.is_err());

    let folder = home.path().to_path_buf();
    home.vars().set(SOURCE, folder);
    let found = Store::in_directory(home.path()).unwrap();
    assert_eq!(found, Some(Store::Directory(store.clone())));
    std::fs::remove_file(store.join(".langgraph_checkpoint.1.pckl")).unwrap();
    let failure = format!("incomplete Python checkpoint store {}", store.display());
    assert_eq!(gate(&home), Err(failure));

    let file = store.join(OPS);
    home.vars().set(SOURCE, &file);
    let failure = format!("read Python checkpoint store {}: ", file.display());
    assert!(gate(&home).unwrap_err().starts_with(&failure));
}

#[test]
fn damaged_answers_block_everything_and_stay() {
    let (home, _) = installed();
    let path = home.path().join(".migrations.json");
    for damaged in ["{broken", "null", "[]", r#"{"a": "no"}"#, r#"{"a": null}"#] {
        std::fs::write(&path, damaged).unwrap();
        let env = &mut Env::new();
        assert!(
            crate::internal::migrate::prepare_start(env).is_err(),
            "{damaged}"
        );
        assert!(crate::internal::migrate::migrate_checkpoints(env).is_err());
        assert!(crate::internal::migrate::mark_acked(home.path(), "a").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
    }
}

#[test]
fn the_image_of_the_release_reads_the_original_without_writing() {
    let mut home = Home::new(
        "DECEPTICON_VERSION=v3.0.0-rc.1\nPOSTGRES_PORT=55434\nPOSTGRES_PASSWORD=p@ss/word\n",
        &[],
    );
    home.vars().set("DECEPTICON_STACK_NAME", "test");
    let store = Store::Directory(home.path().to_path_buf());
    let volume = Store::Volume("old".to_string());
    let line = |source: &Store, action| {
        let mut args = Vec::new();
        home.with_confirm(false, &mut |_| unreachable!(), |ctx| {
            let target = Target::new(ctx).unwrap();
            assert!(target.uri().contains("@127.0.0.1:55434/"));
            args = container_args(ctx, action, source, &target).unwrap();
        });
        args.join(" ")
    };
    let want = |mount: &str, action: &str| {
        format!(
            "run --rm --network container:decepticon-test-postgres --user 0:0 --mount {mount},dst=/source,readonly --entrypoint python_checkpoint_migrate ghcr.io/bittersecurity/decepticon-quantum-agent:3.0.0-rc.1 {action} /source postgresql://decepticon:p%40ss%2Fword@127.0.0.1:5432/decepticon_quantum"
        )
    };
    let bind = format!("type=bind,src={}", home.path().display());
    assert_eq!(line(&store, Action::Migrate), want(&bind, "migrate"));
    let mount = "type=volume,src=old";
    assert_eq!(line(&volume, Action::Verify), want(mount, "verify"));
}

#[test]
fn a_named_program_cannot_read_a_volume() {
    let mut home = Home::new("", &[]);
    let volume = Store::Volume("old".to_string());
    assert_eq!(helper::source(&volume).unwrap(), volume);
    home.vars().set(PROGRAM_ENV, "/missing");
    assert!(helper::source(&volume).is_err());
}

#[test]
fn a_mount_holds_the_store_in_it() {
    let folder = tempfile::tempdir().unwrap();
    let store = Store::Directory(seed(folder.path()));
    std::fs::create_dir(folder.path().join("other")).unwrap();
    let mount = |kind: &str, source: &Path| Mount {
        kind: kind.to_string(),
        name: "old".to_string(),
        source: source.to_string_lossy().into_owned(),
    };
    let real = folder.path().canonicalize().unwrap();
    for (kind, source, want) in [
        ("bind", folder.path().to_path_buf(), true),
        ("bind", folder.path().join(".langgraph_api"), true),
        ("bind", folder.path().join("other"), false),
        ("volume", real, true),
        ("tmpfs", folder.path().to_path_buf(), false),
    ] {
        assert_eq!(mount(kind, &source).holds(&store), Ok(want), "{source:?}");
    }
    let volume = |name: &str| Store::Volume(name.to_string());
    let old = mount("volume", Path::new("/anywhere"));
    assert_eq!(old.holds(&volume("old")), Ok(true));
    assert_eq!(old.holds(&volume("older")), Ok(false));
    // What cannot be compared is not safe.
    let gone = Store::Directory(folder.path().join("missing"));
    assert!(mount("bind", folder.path()).holds(&gone).is_err());
    assert!(
        mount("bind", &folder.path().join("missing"))
            .holds(&store)
            .is_err()
    );
    assert!(mount("volume", Path::new("")).holds(&store).is_err());
}

/// An engine that prints what `answers`, the arms of a shell `case`, choose.
#[cfg(unix)]
fn engine_that(home: &mut Home, answers: &str) {
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!("#!/bin/sh\ncase \"$*\" in\n{answers}\nesac\n");
    write_script(&bin, "docker", &script);
    home.vars()
        .set("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .set("DECEPTICON_CONTAINER_RUNTIME", "docker")
        .set("DECEPTICON_COMPOSE_PROJECT", "mine")
        .set(SOURCE, "");
}

#[cfg(unix)]
#[test]
fn a_volume_is_only_absent_when_the_engine_says_so() {
    let mut home = Home::new("", &[]);
    let list = "'volume ls'*) echo mine_langgraph_data2; echo mine_langgraph_data;;";
    let cases = [
        (
            "'volume ls'*) echo mine_langgraph_data2;;".to_string(),
            Ok(()),
        ),
        (format!("{list}\nrun*) echo absent;;"), Ok(())),
        (format!("{list}\nrun*) echo found;;"), Err(UNDECIDED)),
        (
            format!("{list}\nrun*) echo incomplete;;"),
            Err("incomplete Python checkpoint volume mine_langgraph_data"),
        ),
        (
            list.to_string(),
            Err("unexpected Python checkpoint volume inspection result"),
        ),
        (
            format!("{list}\nrun*) exit 3;;"),
            Err("read Python checkpoint volume: exit status 3"),
        ),
        (
            "'volume ls'*) exit 1;;".to_string(),
            Err("inspect Python checkpoint volume: exit status 1"),
        ),
    ];
    for (answers, want) in cases {
        engine_that(&mut home, &answers);
        assert_eq!(gate(&home), want.map_err(str::to_string), "{answers}");
    }
}

#[cfg(unix)]
#[test]
fn a_running_container_that_holds_the_store_blocks_the_copy() {
    let mut home = Home::new("POSTGRES_PORT=1\n", &[]);
    let list = "'volume ls'*) echo mine_langgraph_data;;\nrun*) echo found;;";
    let holding = r#"'ps '*) echo a b;;
inspect*' b') echo '[{"Type":"volume","Name":"mine_langgraph_data","Source":"/x"}]';;
inspect*) echo '[]';;"#;
    let compose_file = home.path().join("docker-compose.yml");
    let unavailable = format!(
        "postgres Compose file is unavailable: stat {}: no such file or directory",
        compose_file.display()
    );
    let blocked = "Python checkpoint source is mounted by a running container; stop the legacy writer before decepticon migrate";
    for (answers, want) in [
        (holding, blocked),
        (
            "'ps '*) echo no; exit 1;;",
            "check running users of Python checkpoint source: exit status 1: no",
        ),
        (
            "'ps '*) echo a;;\ninspect*) echo {;;",
            "decode running container mounts: unexpected end of JSON input",
        ),
        ("'ps '*) ;;", unavailable.as_str()),
    ] {
        engine_that(&mut home, &format!("{list}\n{answers}"));
        let (note, asked, acks) = migrated(&home, true, Ok(true));
        assert_eq!(note.unwrap_err().to_string(), want);
        assert_eq!((asked, acks), (true, [false, false]));
    }
}

#[cfg(unix)]
#[test]
fn the_volume_probe_tells_apart_what_it_finds() {
    // Other tests change the search path.
    let _env = TestEnv::lock();
    let folder = tempfile::tempdir().unwrap();
    let probe = || {
        let root = folder.path().to_string_lossy().into_owned();
        let args = ["-c", PROBE, "probe", &root];
        let command = crate::internal::platform::go::Command::new("sh", &args);
        let output = command.combined_output(&Context::background());
        let text = String::from_utf8(output.stdout).unwrap();
        output.result.ok().map(|()| text.trim().to_string())
    };
    assert_eq!(probe().as_deref(), Some("absent"));
    let store = seed(folder.path());
    assert_eq!(probe().as_deref(), Some("found"));
    std::fs::remove_file(store.join(OPS)).unwrap();
    assert_eq!(probe().as_deref(), Some("incomplete"));
    std::fs::remove_dir_all(&store).unwrap();
    std::os::unix::fs::symlink(&store, &store).unwrap();
    assert_eq!(probe(), None);
}

/// Needs a disposable Postgres whose superuser is `decepticon` with the password
/// `p@ss/word`, and a `litellm` database. `DECEPTICON_TEST_POSTGRES_PORT` names it.
#[cfg(unix)]
struct Live {
    home: Home,
    store: PathBuf,
    port: String,
}

#[cfg(unix)]
impl Live {
    fn new(port: String) -> Self {
        let (mut home, store) = installed();
        let settings = format!("POSTGRES_PORT={port}\nPOSTGRES_PASSWORD=p@ss/word\n");
        std::fs::write(home.path().join(".env"), settings).unwrap();
        std::fs::write(home.path().join("docker-compose.yml"), "services: {}\n").unwrap();
        let path = format!("{}:/usr/bin:/bin", home.path().display());
        home.vars()
            .set("PATH", path)
            .set("DECEPTICON_CONTAINER_RUNTIME", "docker");
        let live = Self { home, store, port };
        live.use_container(true, "echo abc");
        live.drop_database();
        live
    }

    /// An engine whose Postgres container has the port of the disposable one.
    fn use_container(&self, running: bool, ids: &str) {
        let port = &self.port;
        let ports = format!(r#"{{"5432/tcp":[{{"HostIp":"127.0.0.1","HostPort":"{port}"}}]}}"#);
        let data = "/var/lib/postgresql/data";
        let model = format!(
            r#"{{"services":{{"postgres":{{"volumes":[{{"type":"volume","source":"d","target":"{data}"}}]}}}},"volumes":{{"d":{{"name":"n"}}}}}}"#
        );
        let hash = "ab".repeat(32);
        let container = format!(
            r#"[{{"Config":{{"Labels":{{"com.docker.compose.config-hash":"{hash}"}}}},"HostConfig":{{"PortBindings":{ports}}},"NetworkSettings":{{"Ports":{ports}}},"State":{{"Running":{running}}},"Mounts":[{{"Type":"volume","Name":"n","Destination":"{data}"}}]}}]"#
        );
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n*'config --format json') echo '{model}';;\n*'config --hash postgres') echo postgres {hash};;\n*'ps -a -q postgres') {ids};;\n'inspect abc') echo '{container}';;\nesac\n"
        );
        write_script(self.home.path(), "docker", &script);
    }

    fn uri(&self, database: &str) -> String {
        let port = &self.port;
        format!("postgresql://decepticon:p%40ss%2Fword@127.0.0.1:{port}/{database}")
    }

    fn connect(&self, database: &str) -> Result<crate::internal::postgres::Connection> {
        let uri = self.uri(database).parse().unwrap();
        crate::internal::postgres::Connection::open(&Context::background(), &uri)
    }

    fn drop_database(&self) {
        let connection = self.connect("litellm").unwrap();
        let sql = "DROP DATABASE IF EXISTS decepticon_quantum";
        let dropped = connection.client.batch_execute(sql);
        connection.wait(&Context::background(), dropped).unwrap();
    }

    /// Whether the program made its table, or `None` without the database.
    fn is_filled(&self) -> Option<bool> {
        let connection = self.connect("decepticon_quantum").ok()?;
        let sql = "SELECT count(*) FROM pg_tables WHERE tablename = 'copied'";
        let count = connection.client.query_one(sql, &[]);
        let row = connection.wait(&Context::background(), count).unwrap();
        Some(row.get::<_, i64>(0) == 1)
    }

    fn use_program(&mut self, script: &str) {
        let script = format!("#!/bin/sh\n{script}");
        let program = write_script(self.home.path(), PROGRAM, &script);
        self.home.vars().set(PROGRAM_ENV, program);
    }

    /// Migrates and tells whether that was recorded, or how it failed.
    fn migrate(&self) -> std::result::Result<bool, String> {
        let (note, asked, [copied, _]) = migrated(&self.home, true, Ok(true));
        assert!(asked);
        note.map(|_| copied).map_err(|err| err.to_string())
    }
}

#[cfg(unix)]
const FILL: &str =
    "[ $1 = migrate ] || exit 8\npsql -q \"$3\" -c 'CREATE TABLE copied (id int)' && pwd\n";

#[cfg(unix)]
fn live() -> Option<Live> {
    let port = std::env::var("DECEPTICON_TEST_POSTGRES_PORT").ok();
    if port.is_none() {
        eprintln!("skipped: set DECEPTICON_TEST_POSTGRES_PORT to run the live copy tests");
    }
    port.map(Live::new)
}

#[cfg(unix)]
#[test]
fn a_failed_copy_leaves_its_database_and_is_not_taken_for_a_good_one() {
    let Some(mut live) = live() else { return };
    live.use_program(&format!("{FILL}echo broken >&2\nexit 1\n"));
    let elsewhere = std::env::temp_dir().canonicalize().unwrap();
    let broken = format!("python_checkpoint_migrate: {}\nbroken", elsewhere.display());
    assert_eq!(live.migrate(), Err(broken));
    // Others may have written to it meanwhile.
    assert_eq!(live.is_filled(), Some(true));
    live.use_program("[ $1 = verify ] && echo broken && exit 1\n");
    let unverified = "existing Quantum target cannot be verified; preserve it and the original Python store: exit status 1: broken";
    assert_eq!(live.migrate(), Err(unverified.to_string()));
    assert!(!live.home.acked(MIGRATED_ID));
    assert_eq!(live.is_filled(), Some(true));
    live.drop_database();
}

#[cfg(unix)]
#[test]
fn a_copy_is_made_once_and_verified_at_every_start() {
    let Some(mut live) = live() else { return };
    live.use_program(FILL);
    assert_eq!(live.migrate(), Ok(true));
    assert_eq!(live.is_filled(), Some(true));

    let seen = live.home.path().join("seen");
    live.use_program(&format!("echo \"$*\" > {}\n", seen.display()));
    assert_eq!(gate(&live.home), Ok(()));
    let uri = live.uri("decepticon_quantum");
    let call = format!("verify {} {uri}\n", live.store.display());
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), call);
    live.use_program("echo differs; exit 9\n");
    let differs = "migrated Quantum checkpoint verification failed: exit status 9: differs";
    assert_eq!(gate(&live.home), Err(differs.to_string()));

    // A copy that ended before its answer was recorded is found again.
    std::fs::remove_file(live.home.path().join(".migrations.json")).unwrap();
    live.use_program("[ $1 = verify ]\n");
    assert_eq!(live.migrate(), Ok(true));
    live.drop_database();
}

/// A server that answers on the port may be another installation's.
#[cfg(unix)]
#[test]
fn a_reachable_postgres_must_be_the_configured_container() {
    let Some(live) = live() else { return };
    live.use_container(false, "echo abc");
    let stopped = "reachable postgres endpoint does not belong to the configured Compose container";
    assert_eq!(live.migrate(), Err(stopped.to_string()));
    live.use_container(true, ":");
    let none = "reachable postgres endpoint has no container in the configured Compose project";
    assert_eq!(live.migrate(), Err(none.to_string()));
    let seen = live.home.path().join("asked");
    let seen = seen.display();
    let changing = format!("[ -e {seen} ] && echo def || echo abc; : > {seen}");
    live.use_container(true, &changing);
    let changed = "postgres Compose container changed before migration";
    assert_eq!(live.migrate(), Err(changed.to_string()));
    assert_eq!(live.is_filled(), None);
}

/// The recorded answers.
#[cfg(unix)]
fn answers(home: &Home) -> std::collections::BTreeMap<String, String> {
    let recorded = std::fs::read(home.path().join(".migrations.json")).unwrap();
    serde_json::from_slice(&recorded).unwrap()
}

#[cfg(unix)]
impl Live {
    fn run(&self, database: &str, sql: &str) {
        let connection = self.connect(database).unwrap();
        let done = connection.client.batch_execute(sql);
        connection.wait(&Context::background(), done).unwrap();
    }

    fn fill(&self, table: &str) {
        self.run("litellm", "CREATE DATABASE decepticon_quantum");
        let table = format!("CREATE TABLE {table} (id int)");
        self.run("decepticon_quantum", &table);
    }

    fn answer(&self, agreed: bool) -> std::result::Result<String, String> {
        let (note, _, _) = migrated(&self.home, true, Ok(agreed));
        note.map_err(|err| err.to_string())
    }

    fn use_volume(&self, name: &str) {
        self.use_container(true, "echo abc");
        let script = self.home.path().join("docker");
        let changed = std::fs::read_to_string(&script).unwrap();
        let changed = changed.replace(r#""name":"n""#, &format!(r#""name":"{name}""#));
        let changed = changed.replace(r#""Name":"n""#, &format!(r#""Name":"{name}""#));
        write_script(self.home.path(), "docker", changed.as_str());
    }
}

#[cfg(unix)]
#[test]
fn a_decline_counts_for_the_database_it_was_about() {
    let Some(live) = live() else { return };
    assert!(live.answer(false).unwrap().ends_with("stay readable."));
    let recorded = answers(&live.home);
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert!(live.home.acked(DECLINED_ID));
    assert_eq!(live.answer(true), Ok(String::new()));
    assert_eq!(gate(&live.home), Ok(()));

    // The first start creates and fills the database.
    live.fill("anything");
    assert_eq!(gate(&live.home), Ok(()));
    live.use_volume("other");
    let differs = "Quantum target storage differs from the recorded decline; preserve both stores and review issue #1254 before starting";
    assert_eq!(gate(&live.home), Err(differs.to_string()));
    assert_eq!(answers(&live.home), recorded);
    live.drop_database();
}

#[cfg(unix)]
#[test]
fn an_older_decline_only_counts_for_an_empty_database() {
    let Some(live) = live() else { return };
    crate::internal::migrate::mark_acked(live.home.path(), DECLINED_ID).unwrap();
    assert_eq!(gate(&live.home), Ok(()));
    live.fill("anything");
    let ambiguous = "historical decline has an ambiguous nonempty Quantum target without provenance; preserve both stores and review issue #1254 before starting";
    assert_eq!(gate(&live.home), Err(ambiguous.to_string()));

    std::fs::remove_file(live.home.path().join(".migrations.json")).unwrap();
    let filled = "Quantum checkpoint target has existing tables; choose Yes to verify it before recording a decision";
    assert_eq!(live.answer(false), Err(filled.to_string()));
    assert!(!live.home.acked(DECLINED_ID));
    live.drop_database();
}

#[cfg(unix)]
#[test]
fn a_begun_copy_overrules_a_decline_until_it_is_verified() {
    for marker in ["receipt", "intent"] {
        let Some(mut live) = live() else { return };
        live.answer(false).unwrap();
        live.fill(&format!("decepticon_python_migration_{marker}"));
        let conflict = "declined Python checkpoint choice conflicts with an existing Quantum migration marker; run decepticon migrate to review it";
        assert_eq!(gate(&live.home), Err(conflict.to_string()));
        let declined = answers(&live.home);
        live.use_program("exit 1\n");
        assert!(live.answer(true).is_err());
        assert_eq!(answers(&live.home), declined);

        live.use_program("[ $1 = verify ]\n");
        assert_eq!(live.migrate(), Ok(true));
        let recorded: Vec<_> = answers(&live.home).into_keys().collect();
        assert_eq!(recorded, [MIGRATED_ID]);
        live.drop_database();
    }
}

#[cfg(unix)]
#[test]
fn a_copy_without_its_original_is_no_fresh_install() {
    let Some(mut live) = live() else { return };
    live.fill("anything");
    std::fs::remove_dir_all(&live.store).unwrap();
    live.home.vars().set(SOURCE, "");
    assert_eq!(gate(&live.home), Ok(()));
    let marker = "CREATE TABLE decepticon_python_migration_receipt (id int)";
    live.run("decepticon_quantum", marker);
    let lost = "original Python checkpoint store is unavailable; existing Quantum migration marker cannot be ";
    assert_eq!(gate(&live.home), Err(format!("{lost}verified")));
    assert_eq!(live.answer(true), Err(format!("{lost}verified")));
    crate::internal::migrate::mark_acked(live.home.path(), DECLINED_ID).unwrap();
    assert_eq!(live.answer(true), Err(format!("{lost}declined")));
    live.drop_database();
}
