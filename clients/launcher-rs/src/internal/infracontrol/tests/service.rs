use super::super::compose_env::COMPOSE_PROJECT_ENV;
use super::super::logger::format_line;
use super::super::{
    InstallSpec, LaunchdManager, ServiceManager, SystemdManager, compose_command_env,
    compose_project_name, detect_service_manager, managed_run_dir_matches,
};
use super::golden;
use crate::internal::platform::goos;
use crate::internal::platform::testenv::TestEnv;

#[test]
fn a_host_without_a_manager_reports_nothing_installed() {
    let manager = ServiceManager::None;
    assert_eq!(manager.name(), "none");
    assert!(!manager.available() && !manager.active());
    assert_eq!(manager.installed(), Ok(false));
    assert!(manager.install(&InstallSpec::default()).is_err());
    assert!(manager.uninstall().is_ok());
    let error = manager.start().unwrap_err().to_string();
    assert!(error.contains("service is not installed"), "{error}");
}

#[test]
fn detection_picks_the_manager_of_this_platform() {
    let found = detect_service_manager();
    let fits = match goos() {
        "linux" => matches!(found, ServiceManager::Systemd(_) | ServiceManager::None),
        "darwin" => matches!(found, ServiceManager::Launchd(_) | ServiceManager::None),
        _ => matches!(found, ServiceManager::None),
    };
    assert!(fits, "{found:?}");
}

#[test]
fn unit_files_match_the_go_launcher() {
    let mut env = TestEnv::lock();
    let plain = InstallSpec {
        binary_path: "/usr/local/bin/decepticon".to_owned(),
        home_path: "/home/user/.decepticon".to_owned(),
        ..InstallSpec::default()
    };
    let full = InstallSpec {
        stack_name: "stack2".to_owned(),
        run_dir: "/tmp/ops-run".to_owned(),
        ..plain.clone()
    };
    for (stack, spec, name) in [("", plain, "unit-default"), ("stack2", full, "unit-stack")] {
        env.set("DECEPTICON_STACK_NAME", stack);
        let unit = SystemdManager::new().render_unit(&spec);
        assert_eq!(unit, golden(&format!("{name}.service")));
        let plist = LaunchdManager::new().render_plist(&spec);
        assert_eq!(plist, golden(&format!("{name}.plist")));
    }
}

#[test]
fn log_lines_match_the_go_text_handler() {
    let lines = [
        format_line(
            "INFO",
            "opscontrol daemon up",
            &[
                ("socket", "/x/ops.sock"),
                ("backend", "docker-compose"),
                ("allowlist_size", "12"),
            ],
        ),
        format_line(
            "WARN",
            "x",
            &[
                ("empty", ""),
                ("space", "a b"),
                ("eq", "a=b"),
                ("quote", "a\"b"),
                ("back", "a\\b"),
                ("nl", "a\nb"),
                ("uni", "é"),
                ("tab", "a\tb"),
                ("nbsp", "a\u{a0}b"),
                ("bom", "\u{feff}"),
            ],
        ),
        format_line(
            "ERROR",
            "opscontrol start failed",
            &[("err", "compose up --profile ad: exit status 1: boom")],
        ),
    ];
    let without_time: String = lines
        .iter()
        .map(|line| format!("time=T {}", line.split_once(' ').unwrap().1))
        .collect();
    assert_eq!(without_time, golden("log.txt"));
}

#[test]
fn a_project_name_wins_over_the_stack_name() {
    let mut env = TestEnv::lock();
    env.set("DECEPTICON_STACK_NAME", "stack2")
        .set(COMPOSE_PROJECT_ENV, "decepticon-vendor-dev");
    assert_eq!(compose_project_name(), "decepticon-vendor-dev");
    env.set(COMPOSE_PROJECT_ENV, "");
    assert_eq!(compose_project_name(), "decepticon-stack2");
    env.set("DECEPTICON_STACK_NAME", "");
    assert_eq!(compose_project_name(), "decepticon");
}

#[test]
fn unset_names_are_passed_as_empty() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path())
        .unset("DECEPTICON_STACK_NAME")
        .unset(COMPOSE_PROJECT_ENV);
    let vars = compose_command_env().unwrap();
    for want in [
        "DECEPTICON_STACK_NAME=",
        "DECEPTICON_COMPOSE_PROJECT=",
        "COMPOSE_PROFILES=",
    ] {
        assert!(vars.iter().any(|var| var == want), "{want}");
    }
}

#[test]
fn the_litellm_user_follows_the_current_config() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    env.set("DECEPTICON_HOME", home.path())
        .set("DECEPTICON_LITELLM_USER", "");
    for (configured, allowed) in [("1234:2345", true), ("3456:4567", true), ("0:0", false)] {
        let line = format!("DECEPTICON_LITELLM_USER={configured}");
        std::fs::write(home.path().join(".env"), format!("{line}\n")).unwrap();
        let vars = compose_command_env();
        assert_eq!(vars.is_ok(), allowed, "{configured}");
        assert!(
            vars.is_err() || vars.unwrap().contains(&line),
            "{configured}"
        );
    }
}

#[cfg(unix)]
#[test]
fn the_default_litellm_user_is_not_root() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    use super::super::litellm_runtime_user_for;
    env.set("DECEPTICON_HOME", home.path())
        .set("DECEPTICON_LITELLM_USER", "");
    let uid = rustix::process::getuid().as_raw().into();
    let gid = rustix::process::getgid().as_raw().into();
    let want = litellm_runtime_user_for(goos(), uid, gid, "").unwrap();
    let vars = compose_command_env().unwrap();
    assert!(vars.contains(&format!("DECEPTICON_LITELLM_USER={want}")));
    assert_eq!(
        litellm_runtime_user_for("linux", 0, 0, "").unwrap(),
        "10001:10001"
    );
    assert_eq!(litellm_runtime_user_for("linux", 7, 8, "").unwrap(), "7:8");
    assert_eq!(
        litellm_runtime_user_for("darwin", 7, 8, "").unwrap(),
        "10001:10001"
    );
}

fn spec(home: &std::path::Path, run_dir: &str) -> InstallSpec {
    InstallSpec {
        binary_path: "/bin/decepticon".to_owned(),
        home_path: home.to_string_lossy().into_owned(),
        run_dir: run_dir.to_owned(),
        ..InstallSpec::default()
    }
}

#[cfg(unix)]
#[test]
fn installing_over_an_active_service_restarts_it() {
    use crate::internal::platform::testenv::write_script;
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    let log = home.path().join("systemctl.log");
    env.set_home(home.path()).set("OPSCONTROL_TEST_LOG", &log);
    let stub = write_script(
        home.path(),
        "systemctl-stub",
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$OPSCONTROL_TEST_LOG\"\n\
         if [ \"$2\" = is-active ]; then echo active; fi\n",
    );
    let manager = SystemdManager {
        unit_name: "decepticon-opscontrol".to_owned(),
        systemctl: stub.to_string_lossy().into_owned(),
    };
    manager.install(&spec(home.path(), "/tmp/new-run")).unwrap();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "--user is-active decepticon-opscontrol.service\n--user daemon-reload\n\
         --user enable --now decepticon-opscontrol.service\n\
         --user restart decepticon-opscontrol.service\n"
    );
}

#[test]
fn a_unit_for_another_run_dir_does_not_match() {
    let mut env = TestEnv::lock();
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("new-run").to_string_lossy().into_owned();
    env.set_home(home.path())
        .set("DECEPTICON_OPSCONTROL_RUN_DIR", &run);
    let systemd = SystemdManager::new();
    let launchd = LaunchdManager::new();
    for run_dir in ["", &run] {
        let spec = spec(home.path(), run_dir);
        for (path, body, manager) in [
            (
                systemd.unit_path().unwrap(),
                systemd.render_unit(&spec),
                ServiceManager::Systemd(systemd.clone()),
            ),
            (
                launchd.plist_path().unwrap(),
                launchd.render_plist(&spec),
                ServiceManager::Launchd(launchd.clone()),
            ),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            assert_eq!(managed_run_dir_matches(&manager), Ok(run_dir == run));
        }
    }
}

struct DropIns {
    root: tempfile::TempDir,
}

impl DropIns {
    fn new(files: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let drop_ins = Self { root };
        std::fs::create_dir(drop_ins.dir()).unwrap();
        for (name, exec) in files {
            let exec = exec.replace(
                "GHOST",
                &drop_ins.root.path().join("ghost").to_string_lossy(),
            );
            let body = format!("[Service]\nExecStart=\nExecStart={exec} opscontrol daemon\n");
            std::fs::write(drop_ins.dir().join(name), body).unwrap();
        }
        drop_ins
    }

    fn dir(&self) -> std::path::PathBuf {
        self.root.path().join("decepticon-opscontrol.service.d")
    }

    fn clean(&self) -> bool {
        SystemdManager::new().remove_stale_drop_ins(&self.dir())
    }
}

#[test]
fn a_drop_in_for_a_deleted_binary_is_removed_with_its_directory() {
    let drop_ins = DropIns::new(&[("override.conf", "GHOST")]);
    assert!(drop_ins.clean());
    assert!(!drop_ins.dir().exists());
}

#[test]
fn a_drop_in_for_a_live_binary_stays() {
    let live = std::env::current_exe().unwrap();
    let drop_ins = DropIns::new(&[("override.conf", &live.to_string_lossy())]);
    assert!(!drop_ins.clean());
    assert!(drop_ins.dir().join("override.conf").exists());
}

#[test]
fn exec_start_modifiers_are_understood() {
    let cases = ["-", "@", ":", "+", "!", "!!"];
    for modifier in cases {
        let drop_ins = DropIns::new(&[("case.conf", &format!("{modifier}GHOST"))]);
        assert!(drop_ins.clean(), "{modifier}");
        assert!(!drop_ins.dir().exists(), "{modifier}");
    }
}

#[test]
fn a_missing_drop_in_directory_is_fine() {
    let root = tempfile::tempdir().unwrap();
    assert!(!SystemdManager::new().remove_stale_drop_ins(&root.path().join("does-not-exist")));
}
