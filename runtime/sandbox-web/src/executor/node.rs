//! Finds Node, runs one template and reads its output like Python's
//! `subprocess.run(..., text=True)`.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::timeout;

/// Where the templates live and what the sandbox offers to run them.
pub struct BrowserHost {
    pub templates: PathBuf,
    pub search_path: OsString,
    pub temp_dir: PathBuf,
    pub headless: bool,
}

pub(super) struct NodeRun {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl NodeRun {
    fn failed(code: i32, stderr: String) -> Self {
        Self {
            code,
            stdout: String::new(),
            stderr,
        }
    }
}

impl BrowserHost {
    /// Reads `PATH`, the temporary directory and `INSANE_HEADLESS`. A sandbox
    /// has no display, so the browser is headless unless that says otherwise.
    pub fn from_environment(templates: PathBuf) -> Self {
        Self {
            templates,
            search_path: env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into()),
            temp_dir: temp_dir(),
            headless: !env::var("INSANE_HEADLESS").is_ok_and(|value| headful(&value)),
        }
    }

    /// The `node` to run, if `npx` is there as well.
    pub(super) fn node(&self) -> Option<PathBuf> {
        let node = self.which("node")?;
        self.which("npx").map(|_| node)
    }

    fn which(&self, name: &str) -> Option<PathBuf> {
        env::split_paths(&self.search_path)
            .map(|directory| directory.join(name))
            .find(|candidate| executable(candidate))
    }

    /// One Chrome profile per host and device. The host is only stored hashed.
    pub(super) fn profile_dir(&self, host: &str, mobile: bool) -> PathBuf {
        let mut hash = sha1_hex(host.as_bytes());
        hash.truncate(16);
        self.temp_dir
            .join(".insane_pw")
            .join(hash)
            .join(if mobile { "mobile" } else { "desktop" })
    }

    pub(super) async fn run(
        &self,
        node: &Path,
        template: &str,
        input: &Value,
        seconds: u64,
    ) -> NodeRun {
        let path = self.templates.join(template);
        if !path.is_file() {
            return NodeRun::failed(127, format!("template not found: {}", path.display()));
        }
        let mut command = Command::new(node);
        command
            .arg(&path)
            .current_dir(&self.templates)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match timeout(
            Duration::from_secs(seconds),
            communicate(command, input.to_string()),
        )
        .await
        {
            Err(_) => NodeRun::failed(124, format!("timeout after {seconds}s")),
            Ok(Err(error)) => NodeRun::failed(1, format!("OSError:{error}")),
            Ok(Ok(output)) => decoded(&output),
        }
    }
}

/// Feeds stdin while reading the output, so that neither side can block. A
/// process that exits without reading its input is not an error.
async fn communicate(mut command: Command, input: String) -> std::io::Result<Output> {
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    let feed = async move {
        let Some(mut stdin) = stdin else {
            return Ok(());
        };
        match stdin.write_all(input.as_bytes()).await {
            Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => Err(error),
            _ => Ok(()),
        }
    };
    let (fed, output) = tokio::join!(feed, child.wait_with_output());
    fed.and(output)
}

fn decoded(output: &Output) -> NodeRun {
    match (text(&output.stdout), text(&output.stderr)) {
        (Ok(stdout), Ok(stderr)) => NodeRun {
            code: exit_code(output),
            stdout,
            stderr,
        },
        (Err(error), _) | (_, Err(error)) => {
            NodeRun::failed(1, format!("UnicodeDecodeError:{error}"))
        }
    }
}

#[cfg(unix)]
fn exit_code(output: &Output) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    output
        .status
        .code()
        .unwrap_or_else(|| -output.status.signal().unwrap_or(1))
}

#[cfg(not(unix))]
fn exit_code(output: &Output) -> i32 {
    output.status.code().unwrap_or(1)
}

/// Strict UTF-8 with universal newlines.
fn text(bytes: &[u8]) -> Result<String, String> {
    std::str::from_utf8(bytes)
        .map(|text| text.replace("\r\n", "\n").replace('\r', "\n"))
        .map_err(|error| {
            let start = error.valid_up_to();
            let length = error.error_len().unwrap_or(bytes.len() - start);
            let reason = match (error.error_len(), bytes[start]) {
                (None, _) => "unexpected end of data",
                (_, 0x80..=0xc1 | 0xf5..) => "invalid start byte",
                _ => "invalid continuation byte",
            };
            if length == 1 {
                let byte = bytes[start];
                format!(
                    "'utf-8' codec can't decode byte 0x{byte:02x} in position {start}: {reason}"
                )
            } else {
                let end = start + length - 1;
                format!("'utf-8' codec can't decode bytes in position {start}-{end}: {reason}")
            }
        })
}

pub(super) fn headful(value: &str) -> bool {
    matches!(value, "0" | "false" | "no")
}

fn temp_dir() -> PathBuf {
    ["TMPDIR", "TEMP", "TMP"]
        .iter()
        .filter_map(env::var_os)
        .map(PathBuf::from)
        .find(|directory| directory.is_dir())
        .unwrap_or_else(env::temp_dir)
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    path.is_file()
}

/// SHA-1 only names a directory here, as in Python, so that both runtimes
/// reuse the same browser profiles. It protects nothing.
fn sha1_hex(message: &[u8]) -> String {
    let mut data = message.to_vec();
    data.push(0x80);
    data.resize((data.len() + 8).next_multiple_of(64) - 8, 0);
    data.extend((message.len() as u64 * 8).to_be_bytes());
    let mut state: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    for block in data.as_chunks::<64>().0 {
        let mut words: Vec<u32> = block
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_be_bytes(*word))
            .collect();
        for index in 16..80 {
            let mixed = words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16];
            words.push(mixed.rotate_left(1));
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (index, word) in words.iter().enumerate() {
            let (mix, constant) = match index {
                0..20 => ((b & c) | (!b & d), 0x5a827999),
                20..40 => (b ^ c ^ d, 0x6ed9eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(mix)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(*word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, next);
        }
        for (total, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *total = total.wrapping_add(value);
        }
    }
    state.iter().map(|word| format!("{word:08x}")).collect()
}
