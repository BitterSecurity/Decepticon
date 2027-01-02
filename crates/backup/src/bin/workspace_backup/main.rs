//! Offline V1 file backup for a stopped workspace on Linux or macOS.
//! Keep inputs and their paths stable and use a trusted destination parent.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod cli;

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let command = match cli::parse_args(std::env::args_os().skip(1)) {
        Ok(Some(command)) => command,
        Ok(None) => {
            println!(
                "{}\n\nPreserve the files of a stopped workspace offline.\n\n  -h, --help  Show this help\n  --          Treat remaining arguments as operands",
                cli::USAGE
            );
            return std::process::ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("{}\nworkspace_backup: {error}", cli::USAGE);
            return 2.into();
        }
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let inspect = matches!(&command, cli::Command::Inspect(_));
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
    mod filesystem;
    mod inventory;
    mod manifest;

    use super::cli::{Command, path_repr};
    use filesystem::{absolute, create_file, directory, identity, mode, names, open_path, stat_at};
    use rustix::fd::OwnedFd;
    use rustix::fs::{self, AtFlags, FileType, Mode, RenameFlags};
    use rustix::io::Errno;
    use std::ffi::OsStr;
    use std::io::{self, Write};
    use std::path::Path;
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

    fn prepare(source: &OwnedFd, result: &OwnedFd, restore: bool) -> io::Result<Option<Mode>> {
        let workspace = if restore {
            None
        } else {
            fs::mkdirat(result, WORKSPACE, PRIVATE)?;
            Some(directory(result, WORKSPACE)?)
        };
        let tree = workspace.as_ref().unwrap_or(result);
        let manifest = if restore {
            inventory::bundle(source, Some(tree))?
        } else {
            inventory::workspace(source, Some(tree))?
        };
        if manifest != inventory::workspace(tree, None)? {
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
                let verified = inventory::bundle(&bundle, None)?;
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
                        if inventory::bundle(&bundle, None)? != inventory::workspace(&input, None)?
                        {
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
