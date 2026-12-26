use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

use super::super::install::{install, wait_for_active};
use super::super::supervisor::{ensure_running_with, stop_with};
use crate::internal::infracontrol::{ServiceManager, SystemdManager, host_socket_path};
use crate::internal::platform::testenv::{TestEnv, write_script};

/// A systemd whose service becomes active on `start` or `enable`.
fn fake_systemd(env: &mut TestEnv, home: &Path) -> ServiceManager {
    env.set_home(home)
        .set("DECEPTICON_HOME", home.join("decepticon"))
        .set("DECEPTICON_OPSCONTROL_RUN_DIR", home.join("run"))
        .set("DECEPTICON_STACK_NAME", "")
        .set("FAKE_STATE", home.join("state"))
        .set("FAKE_LOG", home.join("systemctl.log"));
    let script = "#!/bin/sh\necho \"$*\" >> \"$FAKE_LOG\"\ncase \"$2\" in\n\
                  start|enable) echo active > \"$FAKE_STATE\" ;;\n\
                  is-active) cat \"$FAKE_STATE\" ;;\nesac\n";
    let systemctl = write_script(home, "systemctl", script);
    ServiceManager::Systemd(SystemdManager {
        unit_name: "decepticon-opscontrol".to_owned(),
        systemctl: systemctl.to_string_lossy().into_owned(),
    })
}

fn log(home: &Path) -> String {
    let path = home.join("systemctl.log");
    let log = std::fs::read_to_string(&path).unwrap_or_default();
    if path.exists() {
        std::fs::remove_file(path).unwrap();
    }
    log
}

#[test]
fn an_installed_service_is_started_and_left_running() {
    let mut env = TestEnv::lock();
    let home = tempfile::Builder::new().prefix("ops-").tempdir().unwrap();
    let home = home.path();
    let manager = fake_systemd(&mut env, home);
    std::fs::create_dir(home.join("run")).unwrap();
    let _listener = UnixListener::bind(host_socket_path()).unwrap();
    install(&manager, Duration::from_secs(5)).unwrap();
    let unit = home.join(".config/systemd/user/decepticon-opscontrol.service");
    let unit = std::fs::read_to_string(unit).unwrap();
    let own = std::env::current_exe().unwrap();
    assert!(unit.contains(&format!(
        "ExecStart={} infracontrol daemon\n",
        own.display()
    )));
    assert!(log(home).contains("--user enable --now decepticon-opscontrol.service"));

    std::fs::remove_file(home.join("state")).unwrap();
    assert_eq!(ensure_running_with(&manager).unwrap(), host_socket_path());
    assert!(
        home.join("decepticon/docker-compose.opscontrol.yml")
            .exists()
    );
    assert_eq!(
        log(home),
        "--user is-active decepticon-opscontrol.service\n\
         --user start decepticon-opscontrol.service\n"
    );
    ensure_running_with(&manager).unwrap();
    stop_with(&manager).unwrap();
    assert_eq!(
        log(home),
        "--user is-active decepticon-opscontrol.service\n"
    );

    env.set("DECEPTICON_OPSCONTROL_RUN_DIR", home.join("other"));
    let error = ensure_running_with(&manager).unwrap_err().to_string();
    assert!(
        error.contains("managed service run directory differs"),
        "{error}"
    );
    manager.uninstall().unwrap();
    assert_eq!(manager.installed(), Ok(false));
}

#[test]
fn an_active_service_without_a_socket_is_not_ready() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    let manager = fake_systemd(&mut env, home.path());
    manager.start().unwrap_err();
    std::fs::write(home.path().join("state"), "active\n").unwrap();
    let error = wait_for_active(&manager, Duration::from_millis(100)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "infracontrol: service did not reach active+socket-ready within 0s; check `journalctl \
         --user -u decepticon-opscontrol` or `launchctl print` output"
    );
}
