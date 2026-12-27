//! `decepticon-cli zip`: moves one engagement directory between workspaces as
//! a ZIP archive.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use super::argparse::{Argument, Parsed, Parser};
use super::{Console, USAGE, parse_or_return, resolve};
use crate::python_file::path_text;
use crate::python_value::python_repr_str as str_repr;
use crate::reporting::engagement_zip::file_mode;
use crate::reporting::engagement_zip::reader::{Archive, Entry};
use crate::reporting::engagement_zip::writer::{Member, WriteError, Writer};
use crate::reporting::export::{ExportError, mkdir_p, os_error};

const ERROR: u8 = 1;
const DIRECTORY_MODE: u32 = 0o040_775;
const TYPE_BITS: u32 = 0o170_000;
const LINK: u32 = 0o120_000;

const WORKSPACE: Argument = Argument::option("workspace", &["--workspace"]);

pub(super) static PARSER: Parser = Parser {
    prog: "decepticon-cli zip",
    help: include_str!("help/zip.txt"),
    arguments: &[],
    commands: Some((
        "command",
        &[
            (
                "export",
                Parser {
                    prog: "decepticon-cli zip export",
                    help: include_str!("help/zip-export.txt"),
                    arguments: &[
                        Argument::positional("engagement_id"),
                        WORKSPACE,
                        Argument::option("output", &["--output", "-o"]).required(true),
                    ],
                    commands: None,
                },
            ),
            (
                "import",
                Parser {
                    prog: "decepticon-cli zip import",
                    help: include_str!("help/zip-import.txt"),
                    arguments: &[
                        Argument::positional("archive"),
                        WORKSPACE,
                        Argument::flag("force", &["--force"]),
                    ],
                    commands: None,
                },
            ),
        ],
    )),
};

/// A path as Python's `Path(path)` spells it.
fn python_path(path: &str) -> PathBuf {
    path_text(path).into()
}

pub(super) fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let args = parse_or_return!(console, &PARSER, args);
    let variable = console.variable("DECEPTICON_ENGAGEMENT_WORKSPACE");
    let Some(workspace) = args.get("workspace").or(variable).map(python_path) else {
        let message = "workspace not set; pass --workspace or $DECEPTICON_ENGAGEMENT_WORKSPACE";
        return console.fail(message, USAGE);
    };
    let result = match args.command {
        Some("export") => export(&args, &workspace),
        _ => import(&args, &workspace),
    };
    match result {
        Ok(line) => {
            writeln!(console.out, "{line}")?;
            Ok(0)
        }
        Err(error) if error.kind == "FileNotFoundError" => console.fail(error.message, USAGE),
        Err(error) if matches!(error.kind, "ValueError" | "RuntimeError") => {
            console.fail(error.message, ERROR)
        }
        Err(error) => {
            writeln!(console.err, "{}: {}", error.kind, error.message)?;
            Ok(ERROR)
        }
    }
}

fn failure(kind: &'static str, message: impl Into<String>) -> ExportError {
    let message = message.into();
    ExportError { kind, message }
}

fn export(args: &Parsed, workspace: &Path) -> Result<String, ExportError> {
    let engagement = args.get("engagement_id").unwrap_or_default();
    let output = python_path(args.get("output").unwrap_or_default());
    let source = python_path(&format!("{}/engagements/{engagement}", workspace.display()));
    if !source.is_dir() {
        let message = format!("engagement directory not found: {}", source.display());
        return Err(failure("FileNotFoundError", message));
    }
    if let Some(parent) = output.parent().filter(|parent| *parent != Path::new("")) {
        mkdir_p(parent)?;
    }
    let base = source.parent().unwrap_or(&source);
    let mut writer = Writer::create(&output)?;
    let added = add_all(&mut writer, base, &source, &output);
    // Python also completes the archive when adding a file fails.
    let finished = writer.finish();
    let count = added?;
    finished?;
    Ok(format!(
        "exported {count} file(s) from engagement {engagement} to {}",
        output.display()
    ))
}

fn add_all(
    writer: &mut Writer,
    base: &Path,
    source: &Path,
    output: &Path,
) -> Result<u64, ExportError> {
    let mut paths = Vec::new();
    list(source, &mut paths);
    paths.sort();
    let output = fs::canonicalize(output).ok();
    let mut count = 0;
    for path in paths {
        let name = path.strip_prefix(base).unwrap_or(&path);
        let name = name
            .to_str()
            .ok_or_else(|| failure("UnicodeEncodeError", "surrogates not allowed"))?;
        if path.is_dir() {
            let mut entries = fs::read_dir(&path).map_err(|error| os_error(&path, error))?;
            if entries.next().is_none() {
                let now = SystemTime::now().into();
                let member = Member::new(&format!("{name}/"), DIRECTORY_MODE, now, 0)?;
                add(writer, member, &mut io::empty(), &path)?;
            }
            continue;
        }
        add_file(writer, &path, name, output.as_deref())?;
        count += 1;
    }
    Ok(count)
}

/// Lists what is below `dir`, without entering linked or unreadable directories.
fn list(dir: &Path, paths: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            list(&path, paths);
        }
        paths.push(path);
    }
}

fn add_file(
    writer: &mut Writer,
    path: &Path,
    name: &str,
    output: Option<&Path>,
) -> Result<(), ExportError> {
    let metadata = fs::metadata(path).map_err(|error| os_error(path, error))?;
    let modified = metadata.modified().map_err(|error| os_error(path, error))?;
    let member = Member::new(name, file_mode(&metadata), modified.into(), metadata.len())?;
    let file = File::open(path).map_err(|error| os_error(path, error))?;
    // An archive written into the engagement holds itself up to the size it had
    // when it was opened. Python reads it, and so writes it, without end.
    let is_output = output.is_some() && fs::canonicalize(path).ok().as_deref() == output;
    let limit = if is_output { metadata.len() } else { u64::MAX };
    add(writer, member, &mut file.take(limit), path)
}

fn add(
    writer: &mut Writer,
    member: Member,
    source: &mut impl Read,
    path: &Path,
) -> Result<(), ExportError> {
    writer.add(member, source).map_err(|error| match error {
        WriteError::Archive(error) => error,
        WriteError::Source => failure("OSError", format!("cannot read '{}'", path.display())),
    })
}

/// Refuses an entry that could be written, or could point, outside `root`.
/// Gives the engagement that the entry belongs to.
fn check_entry(entry: &Entry, root: &Path, resolved: &Path) -> Result<Option<String>, ExportError> {
    let name = entry.name();
    let parts: Vec<_> = Path::new(name)
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    let Some(first) = parts.first() else {
        return Ok(None);
    };
    let plain = |part: &Component<'_>| matches!(part, Component::Normal(_));
    if !parts.iter().all(plain) {
        return Err(failure(
            "ValueError",
            format!("unsafe path in archive: {name}"),
        ));
    }
    if entry.mode() & TYPE_BITS == LINK {
        let message = format!("symlink entry not allowed in archive: {name}");
        return Err(failure("ValueError", message));
    }
    let target = resolve(&root.join(name)).map_err(|error| os_error(root, error))?;
    if !target.starts_with(resolved) {
        let message = format!("path escapes destination: {name}");
        return Err(failure("ValueError", message));
    }
    Ok(Some(first.as_os_str().to_string_lossy().into_owned()))
}

fn import(args: &Parsed, workspace: &Path) -> Result<String, ExportError> {
    let path = python_path(args.get("archive").unwrap_or_default());
    if !path.is_file() {
        let message = format!("archive not found: {}", path.display());
        return Err(failure("FileNotFoundError", message));
    }
    let mut archive = Archive::open(&path).map_err(|error| {
        if error.kind != "BadZipFile" {
            return error;
        }
        failure(
            "ValueError",
            format!("not a valid ZIP archive: {}", path.display()),
        )
    })?;
    let root = workspace.join("engagements");
    mkdir_p(&root)?;
    let (engagement, members) = check_archive(&archive, &root)?;
    let destination = root.join(&engagement);
    clear(&destination, args.is_set("force"))?;
    let mut restored = 0;
    for index in members {
        archive.extract(index, &root.to_string_lossy())?;
        let entry = &archive.entries()[index];
        if entry.is_dir() {
            continue;
        }
        if !root.join(entry.name()).is_file() {
            let message = format!("restore verification failed for: {}", entry.name());
            return Err(failure("RuntimeError", message));
        }
        restored += 1;
    }
    Ok(format!(
        "imported engagement {engagement} ({restored} file(s)) to {}",
        destination.display()
    ))
}

/// Checks every entry before any is written. Gives the engagement and the
/// positions of its entries.
fn check_archive(archive: &Archive, root: &Path) -> Result<(String, Vec<usize>), ExportError> {
    let resolved = resolve(root).map_err(|error| os_error(root, error))?;
    let mut engagements = BTreeSet::new();
    let mut members = Vec::new();
    for (index, entry) in archive.entries().iter().enumerate() {
        if let Some(engagement) = check_entry(entry, root, &resolved)? {
            engagements.insert(engagement);
            members.push(index);
        }
    }
    let engagements: Vec<_> = engagements.into_iter().collect();
    if let [engagement] = engagements.as_slice() {
        return Ok((engagement.clone(), members));
    }
    let found: Vec<_> = engagements.iter().map(|name| str_repr(name)).collect();
    let message = format!(
        "archive must contain exactly one engagement, found: [{}]",
        found.join(", ")
    );
    Err(failure("ValueError", message))
}

/// Makes room for a clean restore, which needs `force` when `path` exists.
fn clear(path: &Path, force: bool) -> Result<(), ExportError> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !force {
        let message = format!(
            "engagement already exists: {} (use --force to overwrite)",
            path.display()
        );
        return Err(failure("ValueError", message));
    }
    let removed = if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.map_err(|error| os_error(path, error))
}
