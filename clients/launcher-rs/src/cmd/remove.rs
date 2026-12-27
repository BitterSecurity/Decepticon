//! The command `remove`: takes everything off the machine again.

mod remove_all;
mod shell_rc;
#[cfg(all(test, unix))]
mod tests;
mod workspace;

use std::path::{Path, PathBuf};

use crate::cobra::{Command, Failure, Flag, Invocation};
use crate::internal::compose::Compose;
use crate::internal::config;
use crate::internal::platform::go::{self, Context, Result};
use crate::internal::ui::form::{Confirm, Value};
use crate::internal::ui::{self, Question};
use remove_all::remove_all;

const LONG: &str = "Uninstall Decepticon completely: stop services, remove Docker
images and containers, and delete the installation directory
(~/.decepticon) including configuration and engagement workspaces.

With --preserve-workspace the engagement workspace data is backed up
before the installation directory is removed. With --yes all
confirmation prompts are skipped (useful for scripted teardown).";

const EXAMPLE: &str =
    "  decepticon remove                        Remove everything after confirmation
  decepticon remove --preserve-workspace   Back up workspace data before removing
  decepticon remove --yes                  Remove without confirmation prompts";

pub fn command() -> Command {
    Command::new("remove")
        .aliases(&["uninstall"])
        .short("Uninstall Decepticon completely")
        .long(LONG)
        .example(EXAMPLE)
        .flag(Flag::bool("yes", "Skip confirmation prompts"))
        .flag(Flag::bool(
            "preserve-workspace",
            "Back up workspace data before removing the installation",
        ))
        .run(run)
}

fn run(call: &Invocation<'_>) -> std::result::Result<(), Failure> {
    let asks = !call.bool("yes");
    if asks && !confirm_removal() {
        ui::info("Removal cancelled");
        return Ok(());
    }
    let home = config::decepticon_home();
    let compose = Compose::new();
    let mut preserve = call.bool("preserve-workspace");
    if asks && !preserve {
        preserve = confirm_preservation(&home)?;
    }
    let backup = match preserve {
        true => workspace::plan_backup(&home)?,
        false => None,
    };
    workspace::stop_and_back_up(&compose, backup.as_ref())?;
    compose.remove_orphaned_cli();
    remove_images(&compose);
    remove_installation(&home)?;
    shell_rc::clean();

    ui::success("Decepticon has been removed");
    if let Some(backup) = backup {
        let target = backup.target.display();
        ui::dim_text(&format!("Workspace data preserved at {target}"));
    }
    Ok(())
}

fn confirm_removal() -> bool {
    let question = Question {
        title: "Remove Decepticon?",
        description: "This will stop all services, remove Docker images, and delete configuration.",
        affirmative: "Yes, remove",
        negative: "Cancel",
    };
    let answer = Value::new(false);
    ui::run_light_field(question.field(&answer)).is_ok() && answer.get()
}

fn confirm_preservation(home: &Path) -> Result<bool> {
    let workspace = go::join(&[home, Path::new("workspace")]);
    let answer = Value::new(true);
    let question = Confirm::new()
        .title("Preserve workspace data?")
        .description(&workspace.to_string_lossy())
        .affirmative("Yes, keep my data")
        .negative("No, delete everything")
        .value(&answer);
    ui::run_light_field(question)
        .map_err(|err| go::Error::from(err).wrap("workspace preservation selection cancelled"))?;
    Ok(answer.get())
}

/// Removes the images from the runtime that ran the stack, as far as it can.
fn remove_images(compose: &Compose) {
    ui::info("Removing container images...");
    let runtime = &compose.runtime;
    let command = |args: &[&str]| {
        go::Command::new(runtime.container_bin(), args).env(runtime.apply(go::environ()))
    };
    let list = command(&[
        "images",
        "--format",
        "{{.Repository}}:{{.Tag}}",
        "--filter",
        "reference=*decepticon*",
    ]);
    let output = list.output(&Context::background());
    if output.result.is_err() {
        return;
    }
    for image in String::from_utf8_lossy(&output.stdout).split_whitespace() {
        // An image that another container uses stays.
        let _ = command(&["rmi", "-f", image]).run(&Context::background());
    }
}

/// Removes the home directory and the launcher. On Windows the launcher is in
/// the home directory, which cannot be deleted while it runs; moving it out
/// first works.
fn remove_installation(home: &Path) -> Result<()> {
    let launcher = go::executable().ok();
    let inside = launcher.as_deref().filter(|path| is_inside(path, home));
    let moved = inside.and_then(|launcher| move_out(launcher, home));

    ui::info(&format!("Removing {}...", home.display()));
    remove_all(home)
        .map_err(|err| err.wrap(format!("remove installation directory {}", home.display())))?;
    if let Some(moved) = moved {
        // The file is in the directory for temporary files, so it may stay.
        let _ = delete_after_exit(&moved);
    }
    if let (Some(launcher), None) = (&launcher, inside) {
        ui::info("Removing launcher binary...");
        if let Err(err) = std::fs::remove_file(launcher) {
            let err = go::Error::file("remove", launcher, &err);
            let path = launcher.display();
            ui::warning(&format!(
                "Could not remove the launcher binary at {path}: {err}"
            ));
        }
    }
    Ok(())
}

fn move_out(launcher: &Path, home: &Path) -> Option<PathBuf> {
    let name = launcher.file_name().unwrap_or_default().to_string_lossy();
    let extension = name.rfind('.').map_or("", |at| &name[at..]);
    let name = format!("decepticon-remove-{}{extension}", std::process::id());
    let target = go::join(&[std::env::temp_dir(), PathBuf::from(name)]);
    match go::rename(launcher, &target) {
        Ok(()) => Some(target),
        Err(err) => {
            let home = home.display();
            ui::warning(&format!(
                "Could not move the running launcher out of {home} — the reinstall may fail until it is deleted manually: {err}"
            ));
            None
        }
    }
}

fn is_inside(path: &Path, dir: &Path) -> bool {
    let clean = |path: &Path| {
        let path = go::clean(path);
        match cfg!(windows) {
            true => PathBuf::from(path.to_string_lossy().to_lowercase()),
            false => path,
        }
    };
    clean(path).starts_with(clean(dir))
}

/// Windows keeps the file of a running program, so a helper waits for the end
/// of this process and deletes it then.
#[cfg(windows)]
fn delete_after_exit(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

    let script = format!("ping -n 3 127.0.0.1 > nul & del /F /Q {}", path.display());
    std::process::Command::new("cmd.exe")
        .args(["/C", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS)
        .spawn()
        .map(drop)
}

/// As in Go, the moved launcher stays in the directory for temporary files.
#[cfg(not(windows))]
#[expect(clippy::unnecessary_wraps, reason = "the Windows version can fail")]
fn delete_after_exit(_path: &Path) -> std::io::Result<()> {
    Ok(())
}
