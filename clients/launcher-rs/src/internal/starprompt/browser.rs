use super::REPO_URL;
use crate::internal::platform::go::{Command, Result, look_path};
use crate::internal::platform::is_wsl;

/// Opens the repository in the default browser of the host. It fails where
/// there is no opener, as in a remote shell.
pub(super) fn open_repo() -> Result<()> {
    let (name, args) = opener();
    Command::new(name, args).start()
}

pub(super) fn opener() -> (&'static str, &'static [&'static str]) {
    if cfg!(target_os = "macos") {
        return ("open", &[REPO_URL]);
    }
    if !is_wsl() {
        return ("xdg-open", &[REPO_URL]);
    }
    if look_path("wslview").is_ok() {
        return ("wslview", &[REPO_URL]);
    }
    ("cmd.exe", &["/c", "start", REPO_URL])
}
