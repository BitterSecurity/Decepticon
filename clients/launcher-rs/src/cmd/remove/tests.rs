use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::shell_rc::clean_file;
use super::workspace::{Backup, stop_and_back_up};
use super::*;
use crate::internal::platform::testenv::write_script;
use crate::internal::runtime::Runtime;

/// A stack whose program deletes the file `volume` when it is told to delete
/// volumes.
struct Stack {
    dir: tempfile::TempDir,
    compose: Compose,
    backup: Backup,
}

fn stack(stop: &str) -> Stack {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let volume = path("volume");
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in\n*--volumes*) exec /bin/rm '{}' ;;\nesac\n{stop}\n",
        volume.display()
    );
    let program = write_script(dir.path(), "docker", &script);
    std::fs::create_dir(path("workspace")).unwrap();
    std::fs::write(path("workspace/evidence.txt"), "evidence").unwrap();
    std::fs::write(&volume, "database data").unwrap();
    let compose = Compose {
        home: dir.path().to_path_buf(),
        compose_file: path("compose.yaml"),
        env_file: path(".env"),
        runtime: Runtime {
            bin: program.to_string_lossy().into_owned(),
            ..Runtime::default()
        },
        ..Compose::default()
    };
    let backup = Backup {
        source: path("workspace"),
        target: path("backup"),
    };
    Stack {
        dir,
        compose,
        backup,
    }
}

impl Stack {
    fn run(&self) -> std::result::Result<(), String> {
        stop_and_back_up(&self.compose, Some(&self.backup)).map_err(|err| err.to_string())
    }

    fn exists(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }
}

#[test]
fn a_failed_backup_keeps_the_volumes() {
    let stack = stack("");
    std::fs::create_dir(&stack.backup.target).unwrap();
    let err = stack.run().unwrap_err();
    assert!(err.starts_with("preserve workspace before removal: backup target already exists: "));
    assert!(stack.exists("volume") && stack.exists("workspace/evidence.txt"));
}

#[test]
fn a_failed_stop_keeps_the_volumes_and_the_workspace() {
    let stack = stack("exit 1");
    let err = stack.run().unwrap_err();
    assert!(
        err.starts_with("stop services before workspace backup: "),
        "{err}"
    );
    assert!(stack.exists("volume") && stack.exists("workspace/evidence.txt"));
}

#[test]
fn the_volumes_go_after_the_backup() {
    let stack = stack("");
    stack.run().unwrap();
    let evidence = std::fs::read(stack.dir.path().join("backup/evidence.txt")).unwrap();
    assert_eq!(evidence, b"evidence");
    assert!(!stack.exists("volume") && !stack.exists("workspace"));
}

#[test]
fn removing_does_not_follow_links() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("kept"), "").unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("a/b")).unwrap();
    std::fs::write(home.join("a/b/file"), "").unwrap();
    symlink(&outside, home.join("a/link")).unwrap();
    remove_all(&home).unwrap();
    assert!(!home.exists() && outside.join("kept").exists());

    symlink(&outside, &home).unwrap();
    remove_all(&home).unwrap();
    assert!(home.symlink_metadata().is_err() && outside.join("kept").exists());
    remove_all(&home).unwrap();
}

#[test]
fn removing_goes_on_after_a_failure() {
    if rustix::process::geteuid().is_root() {
        println!("skipped: nothing is protected from root");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("file"), "").unwrap();
    std::fs::write(dir.path().join("other"), "").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let err = remove_all(dir.path()).unwrap_err().to_string();
    let file = locked.join("file");
    assert_eq!(
        err,
        format!("unlinkat {}: permission denied", file.display())
    );
    assert!(!dir.path().join("other").exists());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn only_the_block_of_the_installer_leaves_a_start_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".bashrc");
    let block = "\n# decepticon\nexport PATH=\"$HOME/.local/bin:$PATH\"\n";
    let cases = [
        (format!("alias a=b\n{block}"), "alias a=b\n"),
        (format!("a\n{block}b"), "a\nb\n"),
        (
            "# decepticon\nfish_add_path $HOME/.local/bin\n".to_string(),
            "\n",
        ),
        (format!("a\n\n{block}{block}c\n"), "a\n\nc\n"),
    ];
    for (content, want) in cases {
        std::fs::write(&file, &content).unwrap();
        clean_file(&file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want, "{content:?}");
    }
    let unchanged = [
        "export PATH=\"$HOME/.local/bin:$PATH\"",
        "# decepticon\nalias d=decepticon\n",
        "# decepticon",
        "# decepticon\necho .local/bin\n",
    ];
    for content in unchanged {
        std::fs::write(&file, content).unwrap();
        clean_file(&file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
    }
}

#[test]
fn the_launcher_is_inside_the_home_directory_or_not() {
    let inside = |path: &str| is_inside(Path::new(path), Path::new("/home/user/.decepticon/"));
    assert!(inside("/home/user/.decepticon/bin/decepticon"));
    assert!(inside("/home/user/.decepticon/..name"));
    assert!(!inside("/home/user/.decepticon-old/decepticon"));
    assert!(!inside("/home/user/.decepticon/../decepticon"));
    assert!(!is_inside(Path::new("/a/b"), &PathBuf::from("a")));
}
