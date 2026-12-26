use super::is_workspace_on;

#[test]
fn a_windows_workspace_has_several_spellings() {
    let expected = r"C:\Users\Op\.decepticon\workspace\decep0";
    for (source, same) in [
        (r"C:\Users\Op\.decepticon\workspace\decep0", true),
        (r"c:\users\op\.decepticon\workspace\decep0\", true),
        ("C:/Users/Op/.decepticon/workspace/decep0", true),
        (
            "/run/desktop/mnt/host/c/Users/Op/.decepticon/workspace/decep0",
            true,
        ),
        ("/host_mnt/c/Users/Op/.decepticon/workspace/decep0", true),
        (r"C:\Users\Op\.decepticon\workspace", false),
        (r"C:\Users\Op\.decepticon\workspace\decep1", false),
        (r"D:\Users\Op\.decepticon\workspace\decep0", false),
    ] {
        assert_eq!(
            is_workspace_on("windows", source, expected),
            same,
            "{source}"
        );
    }
    let posix = is_workspace_on("linux", "/home/Op/workspace/d", "/home/op/workspace/d");
    assert!(!posix, "POSIX paths are case-sensitive");
    assert!(is_workspace_on("linux", "/a/../b/", "/b"));
}

#[cfg(unix)]
mod attach {
    use std::path::{Path, PathBuf};

    use super::super::*;
    use crate::cmd::testing::fake_docker;
    use crate::internal::platform::testenv::TestEnv;
    use crate::internal::platform::testserver::{reply, serve};

    /// Answers `inspect` from the files next to it, and any other command.
    const SCRIPT: &str = r#"#!/bin/sh
[ "$1" = inspect ] || exit 0
[ "$2 $3 $4 $5" = '--type container --format {{.State.Running}} {{json .Mounts}}' ] || exit 2
dir=$(dirname "$0")
if [ ! -f "$dir/$6" ]; then
  echo "Error response from daemon: No such container: $6" >&2
  exit 1
fi
cat "$dir/$6"
"#;

    struct Fixture {
        env: TestEnv,
        dir: tempfile::TempDir,
        shared: PathBuf,
        expected: PathBuf,
    }

    fn fixture() -> Fixture {
        let mut env = TestEnv::lock();
        let dir = tempfile::tempdir().unwrap();
        fake_docker(&mut env, dir.path(), SCRIPT);
        env.unset("LANGGRAPH_PORT");
        let shared = dir.path().join("workspace");
        Fixture {
            env,
            expected: shared.join("decep0"),
            shared,
            dir,
        }
    }

    impl Fixture {
        fn container(&self, name: &str, workspace: &Path, running: bool) {
            let source = workspace.display();
            let mounts = format!(
                "{running} [{{\"Source\":\"/x\",\"Destination\":\"/y\"}},{{\"Source\":\"{source}\",\"Destination\":\"/workspace\"}}]"
            );
            std::fs::write(self.dir.path().join(name), mounts).unwrap();
        }

        fn check(&self) -> std::result::Result<(), String> {
            self.check_stack("")
        }

        fn check_stack(&self, stack: &str) -> std::result::Result<(), String> {
            let home = self.dir.path();
            let env = Env::new();
            check_desktop_sandbox_mount(&env, stack, home, "decep0", &self.expected)
                .map_err(|err| err.to_string())
        }

        /// LangGraph's thread search, with this answer to a busy query.
        fn threads(&mut self, status: u16, answer: &'static str) {
            let base = serve(move |request| {
                assert_eq!(request.line, "POST /threads/search HTTP/1.1");
                assert!(request.body.contains(r#""busy""#));
                reply(status, answer)
            });
            let port = base.strip_prefix("http://127.0.0.1:").unwrap();
            self.env.set("LANGGRAPH_PORT", port);
        }

        fn mismatch(&self, service: &str, source: &Path) -> String {
            format!(
                "workspace_mount_mismatch: the running {service} mounts {} at /workspace, but engagement decep0 needs {}. That workspace belongs to another engagement and stays isolated, so it is not replaced automatically; run 'decepticon stop', then 'decepticon attach decep0'",
                source.display(),
                self.expected.display()
            )
        }

        fn outside(&self) -> String {
            format!(
                "workspace_mount_mismatch: the running sandbox mounts the shared workspace {} because it was started outside the launcher, but engagement decep0 needs {}. ",
                self.shared.display(),
                self.expected.display()
            )
        }
    }

    #[test]
    fn no_sandbox_and_the_own_sandbox_are_accepted() {
        let fixture = fixture();
        assert_eq!(fixture.check(), Ok(()));
        fixture.container("decepticon-sandbox", &fixture.expected, true);
        assert_eq!(fixture.check(), Ok(()));
    }

    #[test]
    fn a_sandbox_without_a_workspace_is_refused() {
        let fixture = fixture();
        let path = fixture.dir.path().join("decepticon-sandbox");
        std::fs::write(&path, r#"true [{"Source":"/x","Destination":"/y"}]"#).unwrap();
        let missing = "workspace_mount_missing: the existing OSS sandbox has no /workspace mount";
        assert_eq!(fixture.check(), Err(missing.to_owned()));
        std::fs::write(&path, "true").unwrap();
        let broken = "read existing sandbox mounts: unexpected end of JSON input";
        assert_eq!(fixture.check(), Err(broken.to_owned()));
    }

    #[test]
    fn an_idle_shared_sandbox_is_recreated() {
        let mut fixture = fixture();
        fixture.container("decepticon-sandbox", &fixture.shared, true);
        assert_eq!(fixture.check(), Ok(()));
        fixture.container("decepticon-langgraph", &fixture.shared, true);
        fixture.threads(200, "[]");
        assert_eq!(fixture.check(), Ok(()));
        // A stopped LangGraph has no run to ask about.
        fixture.env.set("LANGGRAPH_PORT", "1");
        fixture.container("decepticon-langgraph", &fixture.shared, false);
        assert_eq!(fixture.check(), Ok(()));
    }

    #[test]
    fn an_active_run_keeps_the_shared_sandbox() {
        let mut fixture = fixture();
        fixture.container("decepticon-sandbox", &fixture.shared, true);
        fixture.container("decepticon-langgraph", &fixture.shared, true);
        fixture.threads(200, r#"[{"thread_id":"t-1"}]"#);
        assert_eq!(
            fixture.check(),
            Err(fixture.outside()
                + "Recreating it now would interrupt the active run on thread t-1; let it finish or run 'decepticon cancel t-1', then 'decepticon attach decep0'")
        );
        fixture.threads(404, "");
        assert_eq!(
            fixture.check(),
            Err(fixture.outside()
                + "Recreating it could interrupt a run, and LangGraph could not confirm that none is active (thread search returned HTTP 404); run 'decepticon stop', then 'decepticon attach decep0'")
        );
    }

    #[test]
    fn another_engagement_stays_isolated() {
        let fixture = fixture();
        let other = fixture.shared.join("other");
        fixture.container("decepticon-two-sandbox", &other, true);
        assert_eq!(
            fixture.check_stack("two"),
            Err(fixture.mismatch("sandbox", &other))
        );
        fixture.container("decepticon-sandbox", &fixture.shared, true);
        fixture.container("decepticon-langgraph", &other, false);
        assert_eq!(fixture.check(), Err(fixture.mismatch("langgraph", &other)));
    }
}
