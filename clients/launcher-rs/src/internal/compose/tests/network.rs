use super::*;

const FIRST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECOND: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// Stands in for the Docker CLI, without a daemon. `$SCENARIO`, `$ROOT`,
/// `$FIRST` and `$SECOND` come from the environment.
const DOCKER: &str = r#"echo "$*" >> "$ROOT/calls"
fail() { printf '%s\n' "$1" >&2; exit 1; }
if [ "$1" = network ]; then
  id="$3"
  if [ "$2" = rm ]; then
    [ "$SCENARIO" = 'remove failure' ] && fail 'removal denied'
    echo "$id"; exit 0
  fi
  project=decepticon-fixture logical=decepticon-net name=fixture-main containers='{}'
  [ "$id" = "$SECOND" ] && logical=sandbox-net name=fixture-sandbox
  case "$SCENARIO" in
    absent) fail "Error response from daemon: network $id not found";;
    'inspect denied with ID') fail "permission denied: network $id not found";;
    'inspect denied') fail 'permission denied';;
    malformed) echo 'invalid json'; exit 0;;
    foreign) project=another-project;;
    active) containers='{"active":{"Name":"other-container"}}';;
    unmanaged) logical=unconfigured;;
    'wrong name') name=another-network;;
    'unknown containers') containers=null;;
    'wrong ID') id="$SECOND";;
  esac
  printf '[{"Id":"%s","Name":"%s","Labels":{"com.docker.compose.project":"%s","com.docker.compose.network":"%s"},"Containers":%s}]\n' \
    "$id" "$name" "$project" "$logical" "$containers"
  exit 0
fi
case " $* " in
  *' config '*)
    external=false; [ "$SCENARIO" = external ] && external=true
    printf '{"networks":{"decepticon-net":{"name":"fixture-main","external":%s},"sandbox-net":{"name":"fixture-sandbox"}}}\n' "$external"
    exit 0;;
  *' up '*) ;;
  *) exit 97;;
esac
attempt=$(cat "$ROOT/attempts" 2>/dev/null || echo 0)
echo $((attempt + 1)) > "$ROOT/attempts"
[ "$DECEPTICON_WORKSPACE_HOST" = fixture-workspace ] || exit 96
id="$FIRST"
case "$SCENARIO" in
  'service diagnostic') fail "healthcheck failed: backend says network $FIRST not found";;
  unrelated) fail 'database healthcheck failed';;
  two) [ "$attempt" -ge 2 ] && exit 0; [ "$attempt" = 1 ] && id="$SECOND";;
  absent) [ "$attempt" -ge 1 ] && exit 0;;
  budget) id=$(printf '%064d' 0 | tr 0 $((attempt + 1)));;
  flood) head -c 70000 /dev/zero | tr '\0' x >&2; echo >&2;;
esac
fail "Error response from daemon: failed to set up container networking: network $id does not exist"
"#;

struct Case {
    scenario: &'static str,
    runtime: &'static str,
    attempts: usize,
    removed: Vec<String>,
    /// How the error ends, or nothing if the recovery works.
    error: Option<&'static str>,
    databases: bool,
}

fn case(scenario: &'static str, attempts: usize, removed: &[&str]) -> Case {
    Case {
        scenario,
        runtime: "docker",
        attempts,
        removed: strings(removed),
        error: None,
        databases: false,
    }
}

fn refused(scenario: &'static str, error: &'static str) -> Case {
    Case {
        error: Some(error),
        ..case(scenario, 1, &[])
    }
}

const REFUSED: &str =
    "refusing recovery of a network that is not empty and managed by this Compose project";

fn cases() -> Vec<Case> {
    let (ones, twos) = ("1".repeat(64), "2".repeat(64));
    let failed =
        "docker compose --profile cli up -d --no-build --wait --wait-timeout 600: exit status 1";
    let retried = "--force-recreate -d --no-build --wait --wait-timeout 600: exit status 1";
    vec![
        case("two", 3, &[FIRST, SECOND]),
        case("absent", 2, &[]),
        case("flood", 2, &[FIRST]).failing(retried),
        refused("foreign", REFUSED),
        refused("active", REFUSED),
        refused("external", REFUSED),
        refused("unmanaged", REFUSED),
        refused("wrong name", REFUSED),
        refused("unknown containers", REFUSED),
        refused("wrong ID", REFUSED),
        refused("inspect denied", "aaaa: exit status 1"),
        refused("inspect denied with ID", "aaaa: exit status 1"),
        refused(
            "malformed",
            "invalid character 'i' looking for beginning of value",
        ),
        case("remove failure", 1, &[FIRST]).failing("aaaa: exit status 1"),
        case("repeated", 2, &[FIRST]).failing(retried),
        refused("unrelated", failed),
        refused("service diagnostic", failed),
        Case {
            runtime: "podman",
            ..refused("two", "exit status 1")
        },
        Case {
            databases: true,
            ..case("two", 3, &[FIRST, SECOND])
        },
        case("budget", 3, &[&ones, &twos]).failing(retried),
    ]
}

impl Case {
    fn failing(self, error: &'static str) -> Self {
        Self {
            error: Some(error),
            ..self
        }
    }

    fn check(&self, env: &mut TestEnv) {
        let home = tempfile::tempdir().unwrap();
        env.set("ROOT", home.path())
            .set("SCENARIO", self.scenario)
            .set("FIRST", FIRST)
            .set("SECOND", SECOND);
        let mut compose = scripted(home.path(), self.runtime, DOCKER);
        let result = match self.databases {
            true => compose.up_databases(),
            false => compose.up(&["cli"]),
        };
        let name = self.scenario;
        match (self.error, result) {
            (None, result) => result.unwrap(),
            (Some(want), Ok(())) => panic!("{name}: no error, want {want}"),
            (Some(want), Err(err)) => assert!(err.to_string().ends_with(want), "{name}: {err}"),
        }
        let calls = std::fs::read_to_string(home.path().join("calls")).unwrap();
        self.check_calls(&calls);
    }

    fn check_calls(&self, calls: &str) {
        let name = self.scenario;
        let has = |line: &str, word: &str| line.split(' ').any(|arg| arg == word);
        let removed: Vec<&str> = calls
            .lines()
            .filter_map(|line| line.strip_prefix("network rm "))
            .collect();
        assert_eq!(removed, self.removed, "{name}");
        let ups: Vec<&str> = calls.lines().filter(|line| has(line, "up")).collect();
        assert_eq!(ups.len(), self.attempts, "{name}");
        assert!(ups.iter().skip(1).all(|line| has(line, "--force-recreate")));
        let services = if self.databases {
            " postgres neo4j"
        } else {
            ""
        };
        assert!(ups.iter().all(|line| line.ends_with(services)), "{ups:?}");
        for line in calls.lines() {
            let recovery = has(line, "config") || has(line, "network");
            let unrelated = ["service diagnostic", "unrelated"].contains(&name);
            assert!(
                !recovery || !unrelated && self.runtime == "docker",
                "{line}"
            );
            let selected = self.databases || line.contains("--profile cli");
            assert!(!has(line, "config") || selected, "{line}");
            let unsafe_words = ["down", "prune", "--volumes"];
            assert!(!unsafe_words.iter().any(|word| has(line, word)), "{line}");
        }
    }
}

#[test]
fn up_recovers_only_missing_managed_docker_networks() {
    let mut env = plain_env();
    env.set("DECEPTICON_COMPOSE_PROJECT", "decepticon-fixture")
        .unset("DECEPTICON_STARTUP_TIMEOUT_SECONDS");
    for case in cases() {
        case.check(&mut env);
    }
}

#[test]
fn oversized_configuration_is_refused() {
    let mut env = plain_env();
    let home = tempfile::tempdir().unwrap();
    env.set("FIRST", FIRST);
    let body = r#"case " $* " in *' config '*) head -c 4194305 /dev/zero; exit 0;; esac
echo "Error response from daemon: network $FIRST not found" >&2; exit 1"#;
    let err = scripted(home.path(), "docker", body)
        .up(&["cli"])
        .unwrap_err();
    let want = "reading Compose networks: network recovery command output exceeded its limit";
    assert!(err.to_string().ends_with(want), "{err}");
}
