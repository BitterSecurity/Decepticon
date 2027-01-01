//! Offline Quantum Postgres checkpoint backup for a stopped database on Linux.

use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const USAGE: &str =
    "usage: quantum_checkpoint_backup [-h] {backup,inspect,validate,restore} SOURCE [TARGET]";
const DUMP: &str = "decepticon_quantum.dump";
const MANIFEST: &str = "manifest.json";
const FORMAT: u64 = 1;
const REQUIRED: [&str; 5] = [
    "checkpoint_blobs",
    "checkpoint_writes",
    "checkpoints",
    "lgs_thread",
    "store",
];

#[derive(serde::Deserialize)]
struct Snapshot {
    format_version: u64,
    source_database: String,
    dump_file: String,
    dump_sha256: String,
    dump_bytes: u64,
    tables: Vec<String>,
    content_digest: String,
}

enum Action {
    Inspect(OsString),
    Backup(OsString, OsString),
    Validate(OsString, OsString),
    Restore(OsString, OsString),
}

fn main() -> std::process::ExitCode {
    match parse_args() {
        Ok(None) => {
            println!("{USAGE}\n  -h, --help  Show this help");
            std::process::ExitCode::SUCCESS
        }
        Ok(Some(action)) => match run(action) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("quantum_checkpoint_backup: {error}");
                std::process::ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("{USAGE}\nquantum_checkpoint_backup: {error}");
            2.into()
        }
    }
}

fn parse_args() -> Result<Option<Action>, String> {
    let mut operands = Vec::new();
    let mut options = true;
    for arg in std::env::args_os().skip(1) {
        if options {
            match arg.as_encoded_bytes() {
                b"-h" | b"--help" => return Ok(None),
                b"--" => {
                    options = false;
                    continue;
                }
                bytes if bytes.len() > 1 && bytes.starts_with(b"-") => {
                    return Err(format!("unrecognized option {arg:?}"));
                }
                _ => {}
            }
        }
        operands.push(arg);
    }
    match operands.as_slice() {
        [a, s] if a == "inspect" => Ok(Some(Action::Inspect(s.clone()))),
        [a, s, t] if a == "backup" => Ok(Some(Action::Backup(s.clone(), t.clone()))),
        [a, s, t] if a == "validate" => Ok(Some(Action::Validate(s.clone(), t.clone()))),
        [a, s, t] if a == "restore" => Ok(Some(Action::Restore(s.clone(), t.clone()))),
        [] => Err("expected ACTION SOURCE [TARGET]".to_owned()),
        [a, ..] => Err(format!("invalid operands for {a:?}")),
    }
}

fn run(action: Action) -> io::Result<()> {
    // Keep argument validation identical on every host. Unsupported hosts
    // must stop before a path lookup, database connection or subprocess.
    if !cfg!(target_os = "linux") {
        return Err(io::Error::other("requires Linux"));
    }
    match action {
        Action::Inspect(snapshot) => inspect(Path::new(&snapshot)),
        Action::Backup(source, snapshot) => backup(&uri(&source)?, Path::new(&snapshot)),
        Action::Validate(source, snapshot) => validate(&uri(&source)?, Path::new(&snapshot)),
        Action::Restore(snapshot, target) => restore(Path::new(&snapshot), &uri(&target)?),
    }
}

fn uri(value: &OsString) -> io::Result<String> {
    let text = value
        .to_str()
        .ok_or_else(|| io::Error::other("Postgres URI must be UTF-8"))?;
    if text.starts_with("postgres://") || text.starts_with("postgresql://") {
        database_name(text)?;
        Ok(text.to_owned())
    } else {
        Err(io::Error::other(
            "expected a postgres:// or postgresql:// URI",
        ))
    }
}

fn database_name(uri: &str) -> io::Result<String> {
    let path = uri.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let name = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("");
    if name.is_empty() || name.contains('@') {
        Err(io::Error::other("Postgres URI must name a database"))
    } else {
        Ok(name.to_owned())
    }
}

fn tool(program: &str, args: &[&str]) -> io::Result<Vec<u8>> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| io::Error::other(format!("{program} is required: {error}")))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(io::Error::other(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn psql(uri: &str, sql: &str, tuples: bool) -> io::Result<Vec<u8>> {
    let mut args = vec!["--no-psqlrc", "-v", "ON_ERROR_STOP=1", "-d", uri, "-c", sql];
    if tuples {
        args.insert(3, "-At");
    }
    tool("psql", &args)
}

fn psql_text(uri: &str, sql: &str) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&psql(uri, sql, true)?)
        .trim()
        .to_owned())
}

fn require_stopped(uri: &str, role: &str) -> io::Result<()> {
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'";
    if psql_text(uri, sql)? == "0" {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{role} database has another session; stop writers first"
        )))
    }
}

fn public_tables(uri: &str) -> io::Result<Vec<String>> {
    let listed = psql_text(
        uri,
        "SELECT tablename FROM pg_tables WHERE schemaname = 'public' ORDER BY tablename",
    )?;
    Ok(if listed.is_empty() {
        Vec::new()
    } else {
        listed.lines().map(str::to_owned).collect()
    })
}

fn require_quantum_tables(tables: &[String]) -> io::Result<()> {
    for name in REQUIRED {
        if !tables.iter().any(|table| table == name) {
            return Err(io::Error::other(format!(
                "database is missing Quantum table {name}"
            )));
        }
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn content_digest(uri: &str, tables: &[String]) -> io::Result<String> {
    let mut hasher = Sha256::new();
    for table in tables {
        hasher.update(table.as_bytes());
        hasher.update(b"\n");
        let ident = format!("\"{}\"", table.replace('"', "\"\""));
        let sql = format!("COPY (SELECT row_to_json(t)::text FROM {ident} t ORDER BY 1) TO STDOUT");
        hasher.update(psql(uri, &sql, false)?);
    }
    Ok(hex(&hasher.finalize()))
}

fn file_digest(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut bytes = 0_u64;
    let mut buffer = [0_u8; 128 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        bytes += count as u64;
    }
    Ok((hex(&hasher.finalize()), bytes))
}

fn check_manifest(snapshot: &Snapshot) -> io::Result<()> {
    if snapshot.format_version != FORMAT || snapshot.dump_file != DUMP {
        return Err(io::Error::other("unsupported snapshot manifest"));
    }
    if snapshot.source_database.is_empty() || snapshot.dump_bytes == 0 {
        return Err(io::Error::other(
            "manifest requires a source_database and positive dump_bytes; use an intact backup",
        ));
    }
    for (field, digest) in [
        ("content_digest", &snapshot.content_digest),
        ("dump_sha256", &snapshot.dump_sha256),
    ] {
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(io::Error::other(format!(
                "invalid manifest {field}: expected 64 lowercase hexadecimal digits; use an intact backup"
            )));
        }
    }
    let mut names = std::collections::HashSet::new();
    if snapshot
        .tables
        .iter()
        .any(|name| name.is_empty() || !names.insert(name))
    {
        return Err(io::Error::other(
            "manifest tables must contain unique, nonempty names; use an intact backup",
        ));
    }
    require_quantum_tables(&snapshot.tables)
}

fn read_snapshot(path: &Path) -> io::Result<(PathBuf, Snapshot)> {
    let dir = std::path::absolute(path)?;
    let snapshot: Snapshot = serde_json::from_slice(&fs::read(dir.join(MANIFEST))?)
        .map_err(|error| io::Error::other(format!(
            "invalid manifest JSON or field type at line {}, column {}; use an intact version 1 manifest",
            error.line(), error.column()
        )))?;
    check_manifest(&snapshot)?;
    let (digest, bytes) = file_digest(&dir.join(DUMP))?;
    if digest != snapshot.dump_sha256 || bytes != snapshot.dump_bytes {
        return Err(io::Error::other(
            "snapshot dump does not match the manifest",
        ));
    }
    Ok((dir, snapshot))
}

fn inspect(path: &Path) -> io::Result<()> {
    let (_, snapshot) = read_snapshot(path)?;
    println!(
        "{}",
        serde_json::json!({
            "status": "verified",
            "verified_scope": "manifest_structure_and_dump_checksum",
            "database_content_checked": false,
            "format_version": FORMAT,
            "source_database": snapshot.source_database,
            "dump_bytes": snapshot.dump_bytes,
            "tables": snapshot.tables.len(),
        })
    );
    Ok(())
}

// pg_dump and pg_restore must use the exact path whose digest we check.
fn dump_argument(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "backup directory must use UTF-8; choose a different parent directory",
        )
    })
}

fn write_snapshot(stage: &Path, source: &str, tables: &[String], digest: &str) -> io::Result<()> {
    let dump_path = stage.join(DUMP);
    let dump_arg = dump_argument(&dump_path)?;
    tool(
        "pg_dump",
        &[
            "--format=custom",
            "--no-owner",
            "--file",
            dump_arg,
            "--dbname",
            source,
        ],
    )?;
    require_stopped(source, "source")?;
    if content_digest(source, tables)? != digest {
        return Err(io::Error::other("source content changed during backup"));
    }
    let (dump_sha256, dump_bytes) = file_digest(&stage.join(DUMP))?;
    let manifest = serde_json::json!({
        "format_version": FORMAT, "source_database": database_name(source)?, "dump_file": DUMP,
        "dump_sha256": dump_sha256, "dump_bytes": dump_bytes, "tables": tables, "content_digest": digest,
    });
    fs::write(stage.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)?;
    Ok(())
}

fn backup(source: &str, snapshot: &Path) -> io::Result<()> {
    let destination = std::path::absolute(snapshot)?;
    if destination.exists() {
        return Err(io::Error::other("snapshot destination already exists"));
    }
    require_stopped(source, "source")?;
    let tables = public_tables(source)?;
    require_quantum_tables(&tables)?;
    let digest = content_digest(source, &tables)?;
    publish_snapshot(&destination, |stage| {
        write_snapshot(stage, source, &tables, &digest)
    })?;
    println!("backup complete: {}", destination.display());
    Ok(())
}

// Other platforms have no qualified atomic no-replace publisher.
#[cfg(not(target_os = "linux"))]
fn publish_snapshot(
    _destination: &Path,
    _write: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    Err(io::Error::other("requires Linux"))
}

#[cfg(target_os = "linux")]
fn publish_snapshot(
    destination: &Path,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use std::os::unix::fs::DirBuilderExt;

    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("snapshot needs a parent"))?;
    fs::create_dir_all(parent)?;
    let stage = parent.join(format!(".quantum-checkpoint-backup-{}", std::process::id()));
    if stage == destination {
        return Err(io::Error::other(
            "snapshot name reserved for staging; choose a different name",
        ));
    }
    // A reused PID can name a previous interrupted backup. Never clean it up.
    fs::DirBuilder::new().mode(0o700).create(&stage).map_err(|err| {
        if err.kind() == io::ErrorKind::AlreadyExists {
            io::Error::new(err.kind(), "backup staging path already exists; preserve it and retry in a fresh directory")
        } else {
            err
        }
    })?;
    let result = write(&stage).and_then(|()| {
        // The destination may have appeared while pg_dump was running.
        renameat_with(CWD, &stage, CWD, destination, RenameFlags::NOREPLACE)?;
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    result
}

fn validate(source: &str, snapshot: &Path) -> io::Result<()> {
    let (_, recorded) = read_snapshot(snapshot)?;
    require_stopped(source, "source")?;
    if database_name(source)? != recorded.source_database {
        return Err(io::Error::other(
            "source database name does not match the snapshot",
        ));
    }
    let tables = public_tables(source)?;
    if tables != recorded.tables || content_digest(source, &tables)? != recorded.content_digest {
        return Err(io::Error::other(
            "source content digest does not match the snapshot",
        ));
    }
    println!("validate complete: source matches snapshot content digest");
    Ok(())
}

fn restore(snapshot: &Path, target: &str) -> io::Result<()> {
    let (dir, recorded) = read_snapshot(snapshot)?;
    let dump_path = dir.join(DUMP);
    let dump_arg = dump_argument(&dump_path)?;
    require_stopped(target, "target")?;
    if !public_tables(target)?.is_empty() {
        return Err(io::Error::other(
            "target database already has tables; restore only into an empty database",
        ));
    }
    tool(
        "pg_restore",
        &[
            "--dbname",
            target,
            "--no-owner",
            "--single-transaction",
            "--exit-on-error",
            dump_arg,
        ],
    )?;
    let restored = public_tables(target)?;
    if restored != recorded.tables {
        return Err(io::Error::other(
            "restored public tables differ from manifest tables after commit; preserve the target and retry with an intact backup in a new empty database",
        ));
    }
    if content_digest(target, &restored)? != recorded.content_digest {
        return Err(io::Error::other(
            "restored content digest does not match the snapshot after commit; preserve the target and retry with an intact backup in a new empty database",
        ));
    }
    println!("restored database {}", database_name(target)?);
    println!("session checkpoints restored from {}", dir.display());
    println!(
        "Not restored: LangGraph langgraph_data, WorkStore, leftover volumes, workspace files, live runtime state"
    );
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn reject_incomplete_snapshot_metadata() {
        let mut snapshot = Snapshot {
            format_version: FORMAT,
            source_database: "fixture".to_owned(),
            dump_file: DUMP.to_owned(),
            dump_sha256: "a".repeat(64),
            dump_bytes: 42,
            tables: REQUIRED.map(str::to_owned).to_vec(),
            content_digest: "b".repeat(64),
        };
        check_manifest(&snapshot).unwrap();
        for invalid in ["unknown".to_owned(), "x".repeat(64), "a".repeat(63)] {
            snapshot.content_digest = invalid;
            assert!(check_manifest(&snapshot).is_err());
        }
        snapshot.content_digest = "b".repeat(64);
        snapshot.tables.push("store".to_owned());
        assert!(check_manifest(&snapshot).is_err());
    }

    #[test]
    fn distinguish_invalid_bytes_from_a_literal_replacement_character() {
        use std::os::unix::ffi::OsStrExt;

        let invalid = Path::new(std::ffi::OsStr::from_bytes(b"snap-\xff"));
        let valid = Path::new("snap-\u{fffd}");
        assert_eq!(invalid.to_string_lossy(), valid.to_str().unwrap());
        assert_eq!(
            dump_argument(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(dump_argument(valid).unwrap(), "snap-\u{fffd}");
    }

    #[test]
    fn preserve_interrupted_backup_on_pid_reuse() {
        let root = tempfile::tempdir().unwrap();
        let stage = root
            .path()
            .join(format!(".quantum-checkpoint-backup-{}", std::process::id()));
        let destination = root.path().join("snapshot");
        assert!(publish_snapshot(&stage, |_| panic!("reserved name")).is_err());
        fs::create_dir(&stage).unwrap();
        let prior = stage.join(DUMP);
        fs::write(&prior, b"previous").unwrap();
        let error = publish_snapshot(&destination, |_| panic!("staging collision")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(prior).unwrap(), b"previous");
        assert!(!destination.exists());
    }

    #[test]
    fn preserve_concurrent_destination_and_retry_privately() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("snapshot");
        let error = publish_snapshot(&destination, |stage| {
            fs::write(stage.join(DUMP), b"new")?;
            fs::create_dir(&destination)
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        fs::remove_dir(&destination).unwrap();
        publish_snapshot(&destination, |stage| fs::write(stage.join(DUMP), b"retry")).unwrap();
        assert_eq!(fs::read(destination.join(DUMP)).unwrap(), b"retry");
        assert_eq!(
            destination.metadata().unwrap().permissions().mode() & 0o077,
            0
        );
    }
}
