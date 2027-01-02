//! Offline V1 file backup for a stopped workspace on Linux or macOS.
//! Keep inputs and their paths stable and use a trusted destination parent.

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let command = match offline::parse_args() {
        Ok(Some(command)) => command,
        Ok(None) => {
            println!(
                "{}\n\nPreserve the files of a stopped workspace offline.\n\n  -h, --help  Show this help\n  --          Treat remaining arguments as operands",
                offline::USAGE
            );
            return std::process::ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{}\nworkspace_backup: {error}", offline::USAGE);
            return 2.into();
        }
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let inspect = matches!(&command, offline::Command::Inspect(_));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let result = offline::run(command).await;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result: std::io::Result<()> = Err(std::io::Error::other("requires Linux or macOS"));

    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if inspect && error.kind() != std::io::ErrorKind::Interrupted {
                eprintln!(
                    "workspace_backup: could not verify backup; check its path, permissions, and integrity"
                );
                return std::process::ExitCode::FAILURE;
            }
            eprintln!("workspace_backup: {error}");
            if error.kind() == std::io::ErrorKind::Interrupted {
                130.into()
            } else {
                std::process::ExitCode::FAILURE
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod offline {
    use rustix::fd::{AsFd, OwnedFd};
    use rustix::fs::{
        self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, Stat, Timespec, Timestamps,
    };
    use rustix::io::Errno;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString};
    use std::fmt::Write as _;
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};

    static INTERRUPTED: AtomicBool = AtomicBool::new(false);

    fn check_interrupted() -> io::Result<()> {
        if INTERRUPTED.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted"));
        }
        Ok(())
    }

    const WORKSPACE: &str = "workspace";
    const MANIFEST: &str = "manifest.json";
    const RESULT: &str = "result";
    const PRIVATE: Mode = Mode::from_bits_truncate(0o700);
    const READ: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const DIRECTORY: OFlags = READ.union(OFlags::DIRECTORY);
    const NEW_FILE: OFlags = OFlags::WRONLY
        .union(OFlags::CREATE)
        .union(OFlags::EXCL)
        .union(OFlags::CLOEXEC);
    const MAX_DEPTH: usize = 1024;

    type Identity = (i128, u64);
    type Entries = BTreeMap<Vec<u32>, String>;

    #[derive(Default, PartialEq, Eq)]
    struct Counts {
        regular_files: u64,
        directories: u64,
        total_bytes: u64,
    }

    #[derive(PartialEq, Eq)]
    struct Inventory {
        manifest: String,
        counts: Counts,
    }

    fn absolute(path: &OsStr) -> io::Result<PathBuf> {
        let bytes = path.as_bytes();
        let path = Path::new(path);
        if bytes.is_empty()
            || (bytes.starts_with(b"//") && !bytes.starts_with(b"///"))
            || path.components().any(|part| part == Component::ParentDir)
        {
            return Err(io::Error::other(format!("unsafe path: {path:?}")));
        }
        let absolute = std::path::absolute(path)?;
        if absolute.file_name().is_none() {
            return Err(io::Error::other(format!("unsafe path: {path:?}")));
        }
        Ok(absolute)
    }

    fn identity(stat: &Stat) -> Identity {
        (stat.st_dev.into(), stat.st_ino)
    }

    fn directory(parent: impl AsFd, name: impl AsRef<OsStr>) -> io::Result<OwnedFd> {
        Ok(fs::openat(parent, name.as_ref(), DIRECTORY, Mode::empty())?)
    }

    fn open_path(path: &Path) -> io::Result<(OwnedFd, Vec<Identity>)> {
        let mut fd = directory(fs::CWD, "/")?;
        let mut ancestors = vec![identity(&fs::fstat(&fd)?)];
        for name in path.components() {
            if let Component::Normal(name) = name {
                fd = directory(&fd, name)?;
                ancestors.push(identity(&fs::fstat(&fd)?));
            }
        }
        Ok((fd, ancestors))
    }

    fn names(fd: &OwnedFd) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        // Reopening "." needs search permission even on an empty, readable directory.
        // The duplicate shares the offset, so start each traversal at the beginning.
        let mut entries = Dir::new(fd.try_clone()?)?;
        entries.rewind();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                names.push(OsStr::from_bytes(name).to_owned());
            }
        }
        Ok(names)
    }

    fn stat_at(parent: &OwnedFd, name: impl AsRef<OsStr>) -> rustix::io::Result<Stat> {
        fs::statat(parent, name.as_ref(), AtFlags::SYMLINK_NOFOLLOW)
    }

    fn mode(info: &Stat) -> Mode {
        Mode::from_raw_mode(info.st_mode)
    }

    fn unchanged(before: &Stat, fd: impl AsFd, name: impl std::fmt::Debug) -> io::Result<()> {
        let after = fs::fstat(fd)?;
        if identity(before) != identity(&after)
            || before.st_mode != after.st_mode
            || before.st_nlink != after.st_nlink
            || before.st_size != after.st_size
            || before.st_mtime != after.st_mtime
            || before.st_mtime_nsec != after.st_mtime_nsec
            || before.st_ctime != after.st_ctime
            || before.st_ctime_nsec != after.st_ctime_nsec
        {
            return Err(io::Error::other(format!(
                "input changed during operation: {name:?}"
            )));
        }
        Ok(())
    }

    fn preserve(fd: impl AsFd, info: &Stat) -> io::Result<()> {
        fs::fchmod(&fd, mode(info))?;
        fs::futimens(
            &fd,
            &Timestamps {
                last_access: Timespec {
                    tv_sec: info.st_atime,
                    tv_nsec: info.st_atime_nsec as _,
                },
                last_modification: Timespec {
                    tv_sec: info.st_mtime,
                    tv_nsec: info.st_mtime_nsec as _,
                },
            },
        )?;
        Ok(fs::fsync(fd)?)
    }

    fn create_file(parent: &OwnedFd, name: impl AsRef<OsStr>) -> io::Result<File> {
        Ok(fs::openat(parent, name.as_ref(), NEW_FILE, Mode::RUSR | Mode::WUSR)?.into())
    }

    fn read_file(parent: &OwnedFd, name: &OsStr, info: &Stat) -> io::Result<File> {
        let fd = fs::openat(parent, name, READ | OFlags::NONBLOCK, Mode::empty())?;
        unchanged(info, &fd, name)?;
        Ok(fd.into())
    }

    fn digest(
        source: &OwnedFd,
        target: Option<&OwnedFd>,
        name: &OsStr,
        info: &Stat,
    ) -> io::Result<String> {
        let mut input = read_file(source, name, info)?;
        let mut output = target.map(|dir| create_file(dir, name)).transpose()?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 128 * 1024];
        loop {
            check_interrupted()?;
            let count = match input.read(&mut buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
            if let Some(output) = &mut output {
                output.write_all(&buffer[..count])?;
            }
        }
        unchanged(info, input, name)?;
        if let Some(output) = output {
            preserve(output, info)?;
        }
        Ok(format!("{:x}", hash.finalize()))
    }

    // Python sorts by code point and represents undecodable filename bytes using surrogateescape.
    fn child_key(path: &[u32], name: &OsStr) -> Vec<u32> {
        let mut key = if path == [u32::from(b'.')] {
            Vec::new()
        } else {
            path.to_vec()
        };
        if !key.is_empty() {
            key.push(u32::from(b'/'));
        }
        for chunk in name.as_bytes().utf8_chunks() {
            key.extend(chunk.valid().chars().map(u32::from));
            key.extend(chunk.invalid().iter().map(|byte| 0xdc00 + u32::from(*byte)));
        }
        key
    }

    fn json_key(output: &mut String, path: Vec<u32>) {
        output.push('"');
        for point in path {
            match point {
                8 => output.push_str(r"\b"),
                9 => output.push_str(r"\t"),
                10 => output.push_str(r"\n"),
                12 => output.push_str(r"\f"),
                13 => output.push_str(r"\r"),
                34 => output.push_str(r#"\""#),
                92 => output.push_str(r"\\"),
                32..=126 => output.push(point as u8 as char),
                0..=0xffff => write!(output, "\\u{point:04x}").unwrap(),
                _ => {
                    let offset = point - 0x10000;
                    write!(
                        output,
                        "\\u{:04x}\\u{:04x}",
                        0xd800 + (offset >> 10),
                        0xdc00 + (offset & 0x3ff)
                    )
                    .unwrap();
                }
            }
        }
        output.push('"');
    }

    fn record(info: &Stat, kind: &str, digest: Option<String>) -> String {
        let mtime = i128::from(info.st_mtime) * 1_000_000_000 + i128::from(info.st_mtime_nsec);
        let mut entry = format!(
            r#"{{"kind": "{kind}", "mode": {}, "mtime_ns": {mtime}"#,
            mode(info).bits()
        );
        if let Some(digest) = digest {
            write!(entry, r#", "sha256": "{digest}""#).unwrap();
        }
        entry.push('}');
        entry
    }

    fn walk(
        source: &OwnedFd,
        target: Option<&OwnedFd>,
        path: Vec<u32>,
        before: &Stat,
        entries: &mut Entries,
        counts: &mut Counts,
        depth: usize,
    ) -> io::Result<()> {
        if depth > MAX_DEPTH || mode(before).intersects(Mode::SUID | Mode::SGID) {
            return Err(io::Error::other(
                "directory is too deep or has set-ID permissions",
            ));
        }
        for name in names(source)? {
            check_interrupted()?;
            let info = stat_at(source, &name)?;
            if info.st_dev != before.st_dev || mode(&info).intersects(Mode::SUID | Mode::SGID) {
                return Err(io::Error::other(format!(
                    "unsafe filesystem entry: {name:?}"
                )));
            }
            let key = child_key(&path, &name);
            match FileType::from_raw_mode(info.st_mode) {
                FileType::Directory => {
                    let directory_fd = directory(source, &name)?;
                    unchanged(&info, &directory_fd, &name)?;
                    let output = target
                        .map(|dir| {
                            fs::mkdirat(dir, name.as_os_str(), PRIVATE)?;
                            directory(dir, &name)
                        })
                        .transpose()?;
                    walk(
                        &directory_fd,
                        output.as_ref(),
                        key,
                        &info,
                        entries,
                        counts,
                        depth + 1,
                    )?;
                }
                FileType::RegularFile if info.st_nlink == 1 => {
                    let sha = digest(source, target, &name, &info)?;
                    entries.insert(key, record(&info, "file", Some(sha)));
                    counts.regular_files = counts
                        .regular_files
                        .checked_add(1)
                        .ok_or_else(|| io::Error::other("too many regular files in workspace"))?;
                    counts.total_bytes = counts
                        .total_bytes
                        .checked_add(
                            u64::try_from(info.st_size)
                                .map_err(|_| io::Error::other("negative regular file size"))?,
                        )
                        .ok_or_else(|| io::Error::other("workspace byte count overflow"))?;
                }
                _ => {
                    return Err(io::Error::other(format!(
                        "unsupported filesystem entry: {name:?}"
                    )));
                }
            }
        }
        unchanged(before, source, ".")?;
        if let Some(target) = target {
            preserve(target, before)?;
        }
        entries.insert(path, record(before, "directory", None));
        counts.directories = counts
            .directories
            .checked_add(1)
            .ok_or_else(|| io::Error::other("too many directories in workspace"))?;
        Ok(())
    }

    fn inventory(source: &OwnedFd, target: Option<&OwnedFd>) -> io::Result<Inventory> {
        let mut entries = Entries::new();
        let mut counts = Counts::default();
        walk(
            source,
            target,
            vec![u32::from(b'.')],
            &fs::fstat(source)?,
            &mut entries,
            &mut counts,
            0,
        )?;
        let mut manifest = String::from(r#"{"entries": {"#);
        for (index, (path, entry)) in entries.into_iter().enumerate() {
            if index > 0 {
                manifest.push_str(", ");
            }
            json_key(&mut manifest, path);
            manifest.push_str(": ");
            manifest.push_str(&entry);
        }
        manifest.push_str("}, \"version\": 1}\n");
        Ok(Inventory { manifest, counts })
    }

    fn bundle_inventory(bundle: &OwnedFd, target: Option<&OwnedFd>) -> io::Result<Inventory> {
        let before = fs::fstat(bundle)?;
        let mut children = names(bundle)?;
        children.sort_unstable();
        if children != [MANIFEST, WORKSPACE] {
            return Err(io::Error::other(
                "backup must contain workspace/ and manifest.json",
            ));
        }
        let workspace = directory(bundle, WORKSPACE)?;
        let info = stat_at(bundle, MANIFEST)?;
        if fs::fstat(&workspace)?.st_dev != before.st_dev
            || info.st_dev != before.st_dev
            || info.st_nlink != 1
            || FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
            || mode(&info).intersects(Mode::SUID | Mode::SGID)
        {
            return Err(io::Error::other("unsafe workspace or manifest in backup"));
        }
        let manifest = inventory(&workspace, target)?;
        let file = read_file(bundle, OsStr::new(MANIFEST), &info)?;
        let mut bytes = Vec::new();
        (&file)
            .take(manifest.manifest.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes != manifest.manifest.as_bytes() {
            return Err(io::Error::other(
                "backup workspace does not match its manifest",
            ));
        }
        unchanged(&info, file, MANIFEST)?;
        unchanged(&before, bundle, ".")?;
        Ok(manifest)
    }

    fn prepare(source: &OwnedFd, result: &OwnedFd, restore: bool) -> io::Result<Option<Mode>> {
        let workspace = if restore {
            None
        } else {
            fs::mkdirat(result, WORKSPACE, PRIVATE)?;
            Some(directory(result, WORKSPACE)?)
        };
        let tree = workspace.as_ref().unwrap_or(result);
        let manifest = if restore {
            bundle_inventory(source, Some(tree))?
        } else {
            inventory(source, Some(tree))?
        };
        if manifest != inventory(tree, None)? {
            return Err(io::Error::other("staged workspace differs from the input"));
        }
        if !restore {
            let mut file = create_file(result, MANIFEST)?;
            file.write_all(manifest.manifest.as_bytes())?;
            fs::fsync(file)?;
        }
        let mode = mode(&fs::fstat(result)?);
        let final_mode = (restore && !mode.contains(Mode::WUSR)).then_some(mode);
        if final_mode.is_some() {
            // Moving a directory across parents can require owner write access.
            fs::fchmod(result, PRIVATE)?;
        }
        Ok(final_mode)
    }

    fn remove_tree(parent: &OwnedFd, name: &OsStr) -> io::Result<()> {
        // Open without following links before restoring write access for cleanup.
        let dir = directory(parent, name)?;
        fs::fchmod(&dir, PRIVATE)?;
        for child in names(&dir)? {
            if FileType::from_raw_mode(stat_at(&dir, &child)?.st_mode) == FileType::Directory {
                remove_tree(&dir, &child)?;
            } else {
                fs::unlinkat(&dir, child.as_os_str(), AtFlags::empty())?;
            }
        }
        Ok(fs::unlinkat(parent, name, AtFlags::REMOVEDIR)?)
    }

    fn sync_parent(parent: &OwnedFd) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        match fs::fcntl_fullfsync(parent) {
            Ok(()) => return Ok(()),
            Err(Errno::INVAL | Errno::NOTSUP | Errno::OPNOTSUPP | Errno::NOTTY) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(fs::fsync(parent)?)
    }

    fn sync_directory(dir: &OwnedFd) -> io::Result<()> {
        Ok(fs::fsync(dir)?)
    }

    fn transfer(
        source: &OwnedFd,
        destination: &Path,
        restore: bool,
        flush_staged: fn(&OwnedFd) -> io::Result<()>,
        flush_parent: fn(&OwnedFd) -> io::Result<()>,
    ) -> io::Result<()> {
        let (parent, ancestors) = open_path(destination.parent().unwrap())?;
        let name = destination.file_name().unwrap();
        if ancestors.contains(&identity(&fs::fstat(source)?)) {
            return Err(io::Error::other(
                "destination is inside the input directory",
            ));
        }
        match stat_at(&parent, name) {
            Err(Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "destination already exists: {destination:?}"
                )));
            }
        }

        let stage_name = format!(".workspace-backup-{}", uuid::Uuid::new_v4().simple());
        fs::mkdirat(&parent, stage_name.as_str(), PRIVATE)?;
        let mut published = false;
        let transfer = (|| -> io::Result<()> {
            let stage = directory(&parent, &stage_name)?;
            fs::mkdirat(&stage, RESULT, PRIVATE)?;
            let result = directory(&stage, RESULT)?;
            let final_mode = prepare(source, &result, restore)?;
            flush_staged(&result)?;
            // After the rename, complete all syncs even if the user interrupts.
            check_interrupted()?;
            fs::renameat_with(&stage, RESULT, &parent, name, RenameFlags::NOREPLACE)?;
            published = true;
            let metadata = final_mode.map_or(Ok(()), |mode| fs::fchmod(&result, mode));
            let data_sync = fs::fsync(&result);
            let stage_sync = fs::fsync(&stage);
            metadata?;
            data_sync?;
            Ok(stage_sync?)
        })();
        if let Err(error) = remove_tree(&parent, OsStr::new(&stage_name)) {
            eprintln!(
                "workspace_backup: could not remove staging directory {stage_name:?}: {error}"
            );
        }
        let parent_sync = if published {
            flush_parent(&parent)
        } else {
            Ok(())
        };
        transfer.and(parent_sync).map_err(|error| {
            if published {
                io::Error::other(format!("destination was published at {destination:?} but final metadata or durability could not be confirmed: {error}"))
            } else {
                error
            }
        })
    }

    pub const USAGE: &str =
        "usage: workspace_backup [-h] {backup,inspect,validate,restore} SOURCE [TARGET]";

    pub enum Command {
        Inspect(OsString),
        Transfer {
            action: &'static str,
            source: OsString,
            target: OsString,
        },
    }

    pub fn parse_args() -> Result<Option<Command>, String> {
        let mut operands = Vec::new();
        let mut options = true;
        for arg in std::env::args_os().skip(1) {
            if options {
                match arg.as_bytes() {
                    b"-h" | b"--h" | b"--he" | b"--hel" | b"--help" => return Ok(None),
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
        let Some(action) = operands.first() else {
            return Err("expected ACTION SOURCE [TARGET]".to_owned());
        };
        match action.as_bytes() {
            b"inspect" => {
                let [_, source]: [OsString; 2] = operands
                    .try_into()
                    .map_err(|_| "inspect takes only a backup path".to_owned())?;
                Ok(Some(Command::Inspect(source)))
            }
            b"backup" | b"validate" | b"restore" => {
                let [action, source, target]: [OsString; 3] = operands
                    .try_into()
                    .map_err(|_| "expected ACTION SOURCE TARGET".to_owned())?;
                let action = match action.as_bytes() {
                    b"backup" => "backup",
                    b"validate" => "validate",
                    b"restore" => "restore",
                    _ => unreachable!(),
                };
                Ok(Some(Command::Transfer {
                    action,
                    source,
                    target,
                }))
            }
            _ => Err(format!("invalid action {action:?}")),
        }
    }

    fn path_repr(path: &Path) -> String {
        let path: PathBuf = path.components().collect();
        let bytes = path.as_os_str().as_bytes();
        let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
            '"'
        } else {
            '\''
        };
        // Python repr escapes Unicode separators and other non-printables except ASCII space.
        let nonprintable = regex::Regex::new(r"[\p{Z}\p{C}]").unwrap();
        let mut repr = String::with_capacity(bytes.len() + 2);
        repr.push(quote);
        for chunk in bytes.utf8_chunks() {
            for ch in chunk.valid().chars() {
                match ch {
                    '\t' => repr.push_str(r"\t"),
                    '\n' => repr.push_str(r"\n"),
                    '\r' => repr.push_str(r"\r"),
                    '\\' => repr.push_str(r"\\"),
                    '\'' | '"' => {
                        if ch == quote {
                            repr.push('\\');
                        }
                        repr.push(ch);
                    }
                    ' ' => repr.push(' '),
                    _ if nonprintable.is_match(ch.encode_utf8(&mut [0; 4])) => {
                        let code = u32::from(ch);
                        match code {
                            0..=0xff => write!(repr, "\\x{code:02x}").unwrap(),
                            0x100..=0xffff => write!(repr, "\\u{code:04x}").unwrap(),
                            _ => write!(repr, "\\U{code:08x}").unwrap(),
                        }
                    }
                    _ => repr.push(ch),
                }
            }
            // Python decodes invalid UTF-8 bytes as surrogate escapes on Unix.
            for byte in chunk.invalid() {
                write!(repr, "\\udc{byte:02x}").unwrap();
            }
        }
        repr.push(quote);
        repr
    }

    pub async fn run(command: Command) -> io::Result<()> {
        use tokio::signal::unix::{SignalKind, signal};

        let mut interrupts = signal(SignalKind::interrupt())?;
        let mut worker = tokio::task::spawn_blocking(move || execute(command));
        let result = tokio::select! {
            result = &mut worker => result,
            _ = interrupts.recv() => {
                INTERRUPTED.store(true, Ordering::Relaxed);
                worker.await
            }
        };
        result.map_err(io::Error::other)?
    }

    fn execute(command: Command) -> io::Result<()> {
        match command {
            Command::Inspect(source) => {
                let source = absolute(&source)?;
                let (bundle, _) = open_path(&source)?;
                let verified = bundle_inventory(&bundle, None)?;
                println!(
                    "{}",
                    serde_json::json!({
                        "coverage": {
                            "excluded": ["session_checkpoints", "database_snapshots", "live_state", "ownership", "acls", "extended_attributes"],
                            "included": ["regular_files", "directories", "permission_bits", "modification_times"]
                        },
                        "directories": verified.counts.directories,
                        "manifest_version": 1,
                        "regular_files": verified.counts.regular_files,
                        "status": "verified",
                        "total_bytes": verified.counts.total_bytes
                    })
                );
                Ok(())
            }
            Command::Transfer {
                action,
                source,
                target,
            } => {
                let source = absolute(&source)?;
                let target = absolute(&target)?;
                let (input, input_ancestors) = open_path(&source)?;
                match action {
                    "backup" | "restore" => transfer(
                        &input,
                        &target,
                        action == "restore",
                        sync_directory,
                        sync_parent,
                    )?,
                    _ => {
                        let (bundle, bundle_ancestors) = open_path(&target)?;
                        if input_ancestors.contains(&identity(&fs::fstat(&bundle)?))
                            || bundle_ancestors.contains(&identity(&fs::fstat(&input)?))
                        {
                            return Err(io::Error::other(
                                "original and backup directories overlap",
                            ));
                        }
                        if bundle_inventory(&bundle, None)? != inventory(&input, None)? {
                            return Err(io::Error::other(
                                "original workspace differs from the backup",
                            ));
                        }
                    }
                }
                println!("{action} complete: {}", path_repr(&target));
                Ok(())
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn fail_sync(_: &OwnedFd) -> io::Result<()> {
            Err(io::Error::other("simulated sync failure"))
        }

        #[test]
        fn failed_staged_flush_leaves_no_destination_and_allows_retry() {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let source = root.join("source");
            std::fs::create_dir(&source).unwrap();
            std::fs::write(source.join("note"), b"saved").unwrap();
            let (input, _) = open_path(&source).unwrap();
            let dest = root.join("backup");
            let error = transfer(&input, &dest, false, fail_sync, sync_parent).unwrap_err();
            assert_eq!(error.to_string(), "simulated sync failure");
            assert!(!dest.exists());
            assert_eq!(root.read_dir().unwrap().count(), 1);
            transfer(&input, &dest, false, sync_directory, sync_parent).unwrap();
            assert_eq!(
                std::fs::read(dest.join("workspace/note")).unwrap(),
                b"saved"
            );
        }

        #[test]
        fn failed_parent_flush_reports_published_data_and_refuses_overwrite() {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let source = root.join("source");
            std::fs::create_dir(&source).unwrap();
            std::fs::write(source.join("note"), b"saved").unwrap();
            let (input, _) = open_path(&source).unwrap();
            let dest = root.join("backup");
            let error = transfer(&input, &dest, false, sync_directory, fail_sync).unwrap_err();
            assert!(error.to_string().contains("destination was published"));
            assert!(error.to_string().contains("simulated sync failure"));
            std::fs::write(source.join("note"), b"changed").unwrap();
            assert!(transfer(&input, &dest, false, sync_directory, sync_parent).is_err());
            assert_eq!(
                std::fs::read(dest.join("workspace/note")).unwrap(),
                b"saved"
            );
        }
    }
}
