//! PostgreSQL connection arguments, queries and dump utilities.
use super::hex;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io;
use std::process::{Command, Stdio};

pub(super) fn uri(value: &OsString) -> io::Result<String> {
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

pub(super) fn database_name(uri: &str) -> io::Result<String> {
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

pub(super) fn require_stopped(uri: &str, role: &str) -> io::Result<()> {
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'";
    if psql_text(uri, sql)? == "0" {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{role} database has another session; stop writers first"
        )))
    }
}

pub(super) fn public_tables(uri: &str) -> io::Result<Vec<String>> {
    let listed = psql_text(
        uri,
        "SELECT tablename FROM pg_catalog.pg_tables WHERE schemaname = 'public' ORDER BY tablename",
    )?;
    Ok(if listed.is_empty() {
        Vec::new()
    } else {
        listed.lines().map(str::to_owned).collect()
    })
}

pub(super) fn content_digest(uri: &str, tables: &[String]) -> io::Result<String> {
    let mut hasher = Sha256::new();
    for table in tables {
        hasher.update(table.as_bytes());
        hasher.update(b"\n");
        let ident = format!("\"{}\"", table.replace('"', "\"\""));
        // V1 lists public tables. The source and target may have different search paths.
        let sql = format!(
            "COPY (SELECT row_to_json(t)::text FROM public.{ident} t ORDER BY 1) TO STDOUT"
        );
        hasher.update(psql(uri, &sql, false)?);
    }
    Ok(hex(&hasher.finalize()))
}

pub(super) fn dump(source: &str, dump_arg: &str) -> io::Result<()> {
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
    Ok(())
}

pub(super) fn restore(target: &str, dump_arg: &str) -> io::Result<()> {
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
    Ok(())
}
