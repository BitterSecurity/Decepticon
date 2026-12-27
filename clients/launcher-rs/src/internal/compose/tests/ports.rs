use std::net::TcpListener;

use super::super::port_recovery::ALLOCATED_PORT;
use super::*;

/// Fails to publish `$ORIGINAL`. With `$FIXED`, no setting changes the port.
const DOCKER: &str = r#"case " $* " in
  *' config '*)
    port="$LANGGRAPH_PORT"; [ "$FIXED" = 1 ] && port="$ORIGINAL"
    printf '{"services":{"langgraph":{"ports":[{"host_ip":"%s","published":"%s","target":2024,"protocol":"tcp"}]}%s}}' \
      "${BOUND:-127.0.0.1}" "$port" "$OTHER"
    exit 0;;
  *' up '*)
    [ "$LANGGRAPH_PORT" = "$ORIGINAL" ] || exit 0
    echo "Error response from daemon: Bind for 127.0.0.1:$LANGGRAPH_PORT failed: port is already allocated" >&2
    exit 1;;
esac
exit 99
"#;

/// Two listeners on neighbouring ports.
fn occupied() -> (TcpListener, TcpListener, u16) {
    for _ in 0..50 {
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = first.local_addr().unwrap().port();
        if let Some(next) = port.checked_add(1)
            && let Ok(second) = TcpListener::bind(("127.0.0.1", next))
        {
            return (first, second, port);
        }
    }
    panic!("no two neighbouring ports are free");
}

fn port_env(port: &str) -> TestEnv {
    let mut env = plain_env();
    env.set("LANGGRAPH_PORT", port)
        .set("ORIGINAL", port)
        .unset("FIXED")
        .unset("BOUND")
        .unset("OTHER");
    env
}

#[test]
fn recovery_saves_the_port_and_rewires_startup() {
    let (_first, _second, first) = occupied();
    let port = first.to_string();
    let _env = port_env(&port);
    let home = tempfile::tempdir().unwrap();
    let mut compose = scripted(home.path(), "docker", DOCKER);
    let path = compose.env_file.clone();
    let kept = "# preserve comment\nTOKEN='synthetic-test-value'";
    std::fs::write(&path, format!("{kept}\nLANGGRAPH_PORT={port}\n")).unwrap();
    compose.up(&[profiles::CLI]).unwrap();

    let saved = || config::load_env(&path).unwrap()["LANGGRAPH_PORT"].clone();
    let next = saved();
    assert!(next.parse::<u16>().unwrap() > first + 1, "{next}");
    assert!(std::fs::read_to_string(&path).unwrap().contains(kept));
    let mut loaded = Env::from([("LANGGRAPH_PORT".to_string(), port)]);
    compose.refresh_ports(&mut loaded);
    assert_eq!(loaded["LANGGRAPH_PORT"], next);
    assert_eq!(loaded.len(), 1);
    assert_eq!(go::getenv("LANGGRAPH_PORT"), next);
    compose.up(&[profiles::CLI]).unwrap();
    assert_eq!(saved(), next);
}

#[test]
fn refresh_prefers_the_remap_then_the_shell() {
    let mut env = port_env("1111");
    env.set("NEO4J_HTTP_PORT", "");
    for key in [
        "LITELLM_PORT",
        "POSTGRES_PORT",
        "NEO4J_BOLT_PORT",
        "SKILLOGY_REST_PORT",
    ] {
        env.unset(key);
    }
    let home = tempfile::tempdir().unwrap();
    let mut compose = scripted(home.path(), "docker", "");
    let saved = "LANGGRAPH_PORT=1\nNEO4J_HTTP_PORT=2\nPOSTGRES_PORT=3\nOTHER=4\n";
    std::fs::write(&compose.env_file, saved).unwrap();
    compose.extra_env = strings(&["LANGGRAPH_PORT=2222", "LANGGRAPH_PORT=3333"]);
    let mut ports = Env::new();
    compose.refresh_ports(&mut ports);
    let want = [
        ("LANGGRAPH_PORT", "3333"),
        ("NEO4J_HTTP_PORT", ""),
        ("POSTGRES_PORT", "3"),
    ];
    let want: Env = want.map(|(k, v)| (k.to_string(), v.to_string())).into();
    assert_eq!(ports, want);
}

#[test]
fn only_a_loopback_bind_error_matches() {
    for message in [
        "Bind for 0.0.0.0:7474 failed: port is already allocated",
        "unhealthy container",
        "port 7474 permission denied",
    ] {
        assert!(!ALLOCATED_PORT.is_match(message.as_bytes()), "{message}");
    }
    let message = "listen tcp 127.0.0.1:7474: bind: address already in use";
    assert!(ALLOCATED_PORT.is_match(message.as_bytes()));
}

/// The recovery fails with `want` and changes nothing.
fn assert_refused(env: &mut TestEnv, port: &str, want: &str) {
    let home = tempfile::tempdir().unwrap();
    let mut compose = scripted(home.path(), "docker", DOCKER);
    let original = format!("LANGGRAPH_PORT={port}\n");
    std::fs::write(&compose.env_file, &original).unwrap();
    env.set("LANGGRAPH_PORT", port).set("ORIGINAL", port);
    let err = compose.up(&[profiles::CLI]).unwrap_err().to_string();
    assert!(err.contains("; port recovery: "), "{err}");
    assert!(err.ends_with(want), "{err}");
    let saved = std::fs::read_to_string(&compose.env_file).unwrap();
    assert_eq!(saved, original);
    assert_eq!(go::getenv("LANGGRAPH_PORT"), port);
    assert!(compose.extra_env.is_empty());
}

#[test]
fn hardcoded_overlay_is_refused_without_editing_env() {
    let mut env = port_env("23456");
    env.set("FIXED", "1");
    let want = "LANGGRAPH_PORT does not control this binding; check Compose overrides";
    assert_refused(&mut env, "23456", want);
}

#[test]
fn foreign_or_shared_ports_are_refused() {
    let mut env = port_env("23456");
    env.set("BOUND", "0.0.0.0");
    let want = "host port 23456 is not a launcher-managed loopback TCP binding";
    assert_refused(&mut env, "23456", want);

    env.unset("BOUND");
    let want = "cannot safely identify a unique configurable host port 23456";
    for (service, target) in [("custom", 80), ("litellm", 4000)] {
        let other = format!(
            r#","{service}":{{"ports":[{{"host_ip":"127.0.0.1","published":"23456","target":{target},"protocol":"tcp"}}]}}"#
        );
        env.set("OTHER", other);
        assert_refused(&mut env, "23456", want);
    }
}

#[test]
fn recovery_does_not_wrap_past_65535() {
    let mut env = port_env("65535");
    let want = "no available host port above 65535 for langgraph";
    assert_refused(&mut env, "65535", want);
}
