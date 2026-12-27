//! Cleanup for tests that start servers and browsers.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use super::process::{close_other_files, start_new_session};

/// Waits until its input closes, then ends the named tmux servers and every
/// process whose directory is below `$1`.
const SCRIPT: &str = r#"
cat > /dev/null
folder=$1; shift
for prefix in "$@"; do
  for socket in "/tmp/tmux-$(id -u)/$prefix"*; do
    [ -e "$socket" ] || continue
    tmux -L "${socket##*/}" kill-server 2> /dev/null
    rm -f "$socket"
  done
done
for process in /proc/[0-9]*; do
  case "$(readlink "$process/cwd" 2> /dev/null)" in
    "$folder"/*) kill -9 "${process##*/}" 2> /dev/null ;;
  esac
done
exit 0
"#;

/// Ends what a test has started when it is dropped, and also when the test
/// process is killed, because its input then closes as well.
pub(crate) struct Reaper(Child);

impl Reaper {
    /// `folder` must belong to the test alone, and so must the socket names that
    /// start with `sockets`.
    pub(crate) fn new(folder: &Path, sockets: &[String]) -> Self {
        let mut command = Command::new("sh");
        command
            .args(["-c", SCRIPT, "reaper"])
            .arg(folder)
            .args(sockets)
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        close_other_files(&mut command);
        // An interrupt from the terminal must not end it before its work.
        start_new_session(&mut command);
        Self(command.spawn().unwrap())
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if let Err(error) = self.0.wait() {
            eprintln!("test cleanup failed: {error}");
        }
    }
}
