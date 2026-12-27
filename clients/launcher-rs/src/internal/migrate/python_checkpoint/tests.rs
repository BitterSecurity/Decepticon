use super::store::{Store, is_store, resolve};
use super::*;
use crate::internal::migrate::tests::Home;
#[cfg(unix)]
use crate::internal::platform::testenv::TestEnv;
use crate::internal::platform::testenv::write_script;

const OPS: &str = ".langgraph_ops.pckl";

fn seed(home: &std::path::Path) -> PathBuf {
    let store = home.join(".langgraph_api");
    std::fs::create_dir(&store).unwrap();
    std::fs::write(store.join(OPS), "ops").unwrap();
    std::fs::write(store.join(".langgraph_checkpoint.1.pckl"), "data").unwrap();
    store
}

/// An installation with a store and a program that fails like a broken one.
fn installed() -> (Home, PathBuf) {
    let mut home = Home::new("DECEPTICON_TELEMETRY=off\n", &[]);
    let store = seed(home.path());
    let program = write_script(home.path(), PROGRAM, "#!/bin/sh\nexit 1\n");
    home.vars()
        .set("DECEPTICON_PYTHON_CHECKPOINT_SOURCE", &store)
        .set(PROGRAM_ENV, program);
    (home, store)
}

/// The note of one start, whether it asked, and whether an answer was recorded.
fn start(home: &Home, is_tty: bool, answer: Option<bool>) -> (Result<String>, bool, [bool; 2]) {
    let asked = std::cell::Cell::new(false);
    let mut confirm = |_: &Question<'_>| {
        asked.set(true);
        answer
    };
    let mut note = Ok(String::new());
    home.with_confirm(is_tty, &mut confirm, |ctx| note = apply_consent(ctx));
    let acks = [MIGRATED_ID, DECLINED_ID].map(|id| home.acked(id));
    (note, asked.get(), acks)
}

#[test]
fn nothing_is_asked_without_a_store_a_terminal_or_the_program() {
    let home = Home::new("", &[]);
    let nothing = (Ok(String::new()), false, [false, false]);
    assert_eq!(start(&home, true, Some(true)), nothing);
    drop(home);
    let (mut home, _) = installed();
    assert_eq!(start(&home, false, Some(true)), nothing);
    let missing = home.path().join("missing");
    home.vars().set(PROGRAM_ENV, missing);
    let note = "python_checkpoint_migrate is not installed; originals were left unchanged";
    let told = (Ok(note.to_string()), false, [false, false]);
    assert_eq!(start(&home, true, Some(true)), told);
}

#[test]
fn a_no_is_recorded_and_an_aborted_question_is_not() {
    let (home, store) = installed();
    let aborted = (Ok(String::new()), true, [false, false]);
    assert_eq!(start(&home, true, None), aborted);
    let (note, asked, acks) = start(&home, true, Some(false));
    assert!(note.unwrap().ends_with("Originals stay readable."));
    assert_eq!((asked, acks), (true, [false, true]));
    assert_eq!(
        start(&home, true, Some(true)),
        (Ok(String::new()), false, [false, true])
    );
    assert_eq!(std::fs::read(store.join(OPS)).unwrap(), b"ops");
}

#[test]
fn a_failed_copy_is_asked_again() {
    let (mut home, _) = installed();
    // No engine, and nothing listens on the port.
    let empty = home.path().join("empty");
    home.vars().set("PATH", empty);
    std::fs::write(home.path().join(".env"), "POSTGRES_PORT=1\n").unwrap();
    let (note, asked, acks) = start(&home, true, Some(true));
    let failure = "postgres is not reachable and no container runtime is available";
    assert_eq!(note.unwrap_err().to_string(), failure);
    assert_eq!((asked, acks), (true, [false, false]));
    std::fs::write(home.path().join(".env"), "POSTGRES_PORT=0\n").unwrap();
    let (note, ..) = start(&home, true, Some(true));
    assert_eq!(note.unwrap_err().to_string(), "invalid POSTGRES_PORT \"0\"");
}

#[test]
fn a_start_with_all_steps_asks_about_the_store() {
    let (home, _) = installed();
    crate::internal::migrate::mark_acked(home.path(), super::super::TELEMETRY_POLICY_ID).unwrap();
    assert!(home.start(true, false));
    assert!(home.acked(DECLINED_ID));
    assert!(!home.start(true, false));
}

#[test]
fn a_store_needs_both_kinds_of_files_and_may_be_nested() {
    let folder = tempfile::tempdir().unwrap();
    assert_eq!(resolve(folder.path()), None);
    let store = seed(folder.path());
    assert_eq!(resolve(folder.path()).as_ref(), Some(&store));
    assert_eq!(resolve(&store).as_ref(), Some(&store));
    std::fs::remove_file(store.join(".langgraph_checkpoint.1.pckl")).unwrap();
    assert!(!is_store(&store));
}

#[cfg(unix)]
#[test]
fn a_store_in_a_volume_is_found_and_copied_out() {
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join("home");
    let source = seed(folder.path());
    let calls = folder.path().join("calls");
    let bin = folder.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let engine = format!(
        "#!/bin/sh\necho \"$*\" >> {calls}\ncase \"$*\" in *'cp -a'*) cp -a {source}/. {home}/python-checkpoint-migrate/source/;; esac\n",
        calls = calls.display(),
        source = source.display(),
        home = home.display(),
    );
    write_script(&bin, "docker", &engine);
    let mut env = TestEnv::lock();
    env.set("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .set("DECEPTICON_CONTAINER_RUNTIME", "docker")
        .set("DECEPTICON_COMPOSE_PROJECT", "mine")
        .set("DECEPTICON_PYTHON_CHECKPOINT_SOURCE", "");
    let store = Store::locate(&home).unwrap();
    assert_eq!(store, Store::Volume("mine_langgraph_data".to_string()));
    let copied = store.into_directory(&home).unwrap();
    assert_eq!(copied, home.join("python-checkpoint-migrate/source"));
    assert_eq!(std::fs::read(copied.join(OPS)).unwrap(), b"ops");
    // The volume itself is only ever mounted for reading.
    let calls = std::fs::read_to_string(calls).unwrap();
    let mounts: Vec<_> = calls
        .split_whitespace()
        .filter(|word| word.starts_with("mine_langgraph_data:"))
        .collect();
    assert_eq!(
        mounts,
        [
            "mine_langgraph_data:/store:ro",
            "mine_langgraph_data:/from:ro"
        ]
    );
}

/// Needs a disposable Postgres whose superuser is `decepticon` with the password
/// `p@ss/word`, and a `litellm` database. `DECEPTICON_TEST_POSTGRES_PORT` names it.
#[cfg(unix)]
#[test]
fn a_real_database_is_filled_cleared_or_left_alone() {
    use crate::internal::postgres::Connection;
    let Ok(port) = std::env::var("DECEPTICON_TEST_POSTGRES_PORT") else {
        eprintln!("skipped: set DECEPTICON_TEST_POSTGRES_PORT to run the live copy test");
        return;
    };
    let ctx = Context::background();
    let connect = |database: &str| {
        let uri = format!("postgresql://decepticon:p%40ss%2Fword@127.0.0.1:{port}/{database}");
        Connection::open(&ctx, &uri.parse().unwrap())
    };
    let run = |database: &str, sql: &str| {
        let connection = connect(database).unwrap();
        connection
            .wait(&ctx, connection.client.batch_execute(sql))
            .unwrap();
    };
    let has_table = |name: &str| {
        let connection = connect("decepticon_quantum").ok()?;
        let sql = "SELECT count(*) FROM pg_tables WHERE tablename = $1";
        let row = connection.wait(&ctx, connection.client.query_one(sql, &[&name]));
        Some(row.unwrap().get::<_, i64>(0) == 1)
    };
    let (mut home, _) = installed();
    let settings = format!("POSTGRES_PORT={port}\nPOSTGRES_PASSWORD=p@ss/word\n");
    std::fs::write(home.path().join(".env"), settings).unwrap();
    home.vars().set("DECEPTICON_CONTAINER_RUNTIME", "none");
    let filling = "#!/bin/sh\npsql -q \"$3\" -c 'CREATE TABLE copied (id int)' && pwd\n";
    let failing = format!("{filling}echo broken >&2\nexit 1\n");
    let mut copy = |script: &str| {
        let program = write_script(home.path(), PROGRAM, script);
        home.vars().set(PROGRAM_ENV, program);
        let (note, ..) = start(&home, true, Some(true));
        std::fs::remove_file(home.path().join(".migrations.json")).ok();
        note.map(|_| ()).map_err(|err| err.to_string())
    };

    run("litellm", "DROP DATABASE IF EXISTS decepticon_quantum");
    let broken = format!(
        "python_checkpoint_migrate: {}\nbroken",
        std::env::temp_dir().canonicalize().unwrap().display()
    );
    assert_eq!(copy(&failing), Err(broken.clone()));
    assert_eq!(has_table("copied"), None);
    assert_eq!(copy(filling), Ok(()));
    assert_eq!(has_table("copied"), Some(true));

    let unused = "CREATE TABLE leftover (id int); CREATE TABLE x_migrations (id int); INSERT INTO x_migrations VALUES (1)";
    run("decepticon_quantum", unused);
    assert_eq!(copy(&failing), Err(broken));
    assert_eq!(has_table("leftover"), Some(false));
    assert_eq!(has_table("copied"), Some(false));

    run(
        "decepticon_quantum",
        "CREATE TABLE threads (id int); INSERT INTO threads VALUES (1)",
    );
    let used = "decepticon_quantum already has data; originals were left unchanged";
    assert_eq!(copy(filling), Err(used.to_string()));
    let session = connect("decepticon_quantum").unwrap();
    let shared = "decepticon_quantum has another session; originals were left unchanged";
    assert_eq!(copy(filling), Err(shared.to_string()));
    drop(session);
    assert_eq!(has_table("threads"), Some(true));
}
