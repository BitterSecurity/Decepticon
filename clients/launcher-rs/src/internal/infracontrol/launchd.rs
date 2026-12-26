use std::path::PathBuf;

use super::error::{check_output, wrap};
use super::gofs;
use super::gostd::join;
use super::{Error, InstallSpec, paths, stack_name};
use crate::internal::platform::go::{Command, Context, mkdir_all, user_home_dir, write_file};

/// The LaunchAgent `~/Library/LaunchAgents/<label>.plist`. An agent, not a
/// LaunchDaemon, so the daemon runs as the operator.
#[derive(Debug, Clone)]
pub struct LaunchdManager {
    /// `red.decepticon.opscontrol`, with `.<stack>` for a named stack.
    pub label: String,
    /// The `launchctl` to run, looked up in `PATH`.
    pub launchctl: String,
}

impl Default for LaunchdManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(unix)]
fn domain() -> String {
    format!("gui/{}", rustix::process::getuid().as_raw())
}

#[cfg(not(unix))]
fn domain() -> String {
    "gui/-1".to_owned()
}

impl LaunchdManager {
    #[must_use]
    pub fn new() -> Self {
        let mut label = "red.decepticon.opscontrol".to_owned();
        let stack = stack_name();
        if !stack.is_empty() {
            label.push('.');
            label.push_str(&stack);
        }
        Self {
            label,
            launchctl: "launchctl".to_owned(),
        }
    }

    fn target(&self) -> String {
        format!("{}/{}", domain(), self.label)
    }

    fn run(&self, what: &str, args: &[&str]) -> Result<(), Error> {
        check_output(
            &Command::new(&self.launchctl, args).combined_output(&Context::background()),
            &format!("infracontrol: launchctl {what}"),
        )
    }

    fn succeeds(&self, args: &[&str]) -> bool {
        Command::new(&self.launchctl, args)
            .run(&Context::background())
            .is_ok()
    }

    /// Whether this process has a user session. A CI runner does not.
    #[must_use]
    pub fn available(&self) -> bool {
        self.succeeds(&["print", &domain()])
    }

    pub(super) fn plist_path(&self) -> Result<PathBuf, Error> {
        Ok(agents_dir()?.join(format!("{}.plist", self.label)))
    }

    /// `launchctl list` succeeds for an agent that never started, so this reads
    /// the state line of `launchctl print`.
    #[must_use]
    pub fn active(&self) -> bool {
        let report = Command::new(&self.launchctl, &["print", &self.target()])
            .output(&Context::background());
        report.result.is_ok() && String::from_utf8_lossy(&report.stdout).contains("state = running")
    }

    pub fn install(&self, spec: &InstallSpec) -> Result<(), Error> {
        spec.check()?;
        mkdir_all(agents_dir()?, 0o755)
            .map_err(|error| wrap("infracontrol: create LaunchAgents dir", error))?;
        let plist = self.plist_path()?;
        write_file(&plist, self.render_plist(spec).as_bytes(), 0o644)
            .map_err(|error| wrap("infracontrol: write plist", error))?;
        // A stale install blocks bootstrap; without one this fails harmlessly.
        self.succeeds(&["bootout", &self.target()]);
        let plist = plist.to_string_lossy();
        self.run("bootstrap", &["bootstrap", &domain(), &plist])?;
        self.run("enable", &["enable", &self.target()])?;
        self.start()
    }

    pub fn uninstall(&self) -> Result<(), Error> {
        self.succeeds(&["bootout", &self.target()]);
        gofs::remove_if_present(&self.plist_path()?)
            .map_err(|error| wrap("infracontrol: remove plist", error))
    }

    pub(super) fn start(&self) -> Result<(), Error> {
        self.run("kickstart", &["kickstart", &self.target()])
    }

    pub fn stop(&self) {
        self.succeeds(&["kill", "TERM", &self.target()]);
    }

    /// The plist. `KeepAlive` without successful exit is systemd's
    /// `Restart=on-failure`.
    pub(super) fn render_plist(&self, spec: &InstallSpec) -> String {
        let log_name = format!("opscontrol{}", paths::stack_suffix());
        let log_path = join(&spec.home_path, ["run", &log_name]);
        let mut extra_env = String::new();
        for (key, value) in [
            ("DECEPTICON_STACK_NAME", &spec.stack_name),
            ("DECEPTICON_OPSCONTROL_RUN_DIR", &spec.run_dir),
        ] {
            if !value.is_empty() {
                extra_env.push_str(&format!(
                    "\n        <key>{key}</key>\n        <string>{value}</string>"
                ));
            }
        }
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{binary}</string>
        <string>infracontrol</string>
        <string>daemon</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>EnvironmentVariables</key>
    <dict>
        <key>DECEPTICON_HOME</key>
        <string>{home}</string>{extra_env}
    </dict>
    <key>StandardOutPath</key>
    <string>{log}.out.log</string>
    <key>StandardErrorPath</key>
    <string>{log}.err.log</string>
</dict>
</plist>
"#,
            label = self.label,
            binary = spec.binary_path,
            home = spec.home_path,
            log = log_path.display(),
        )
    }
}

fn agents_dir() -> Result<PathBuf, Error> {
    let home = user_home_dir().map_err(|error| wrap("infracontrol: resolve user home", error))?;
    Ok(join(home, ["Library", "LaunchAgents"]))
}
