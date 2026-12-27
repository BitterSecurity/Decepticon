use super::langgraph_base_url;
use crate::internal::config::Env;
use crate::internal::platform::testenv::TestEnv;

#[test]
fn the_process_port_wins_over_the_file() {
    let mut env = TestEnv::lock();
    let file = Env::from([("LANGGRAPH_PORT".to_owned(), "3000".to_owned())]);
    for (process, file, port) in [
        (None, &Env::new(), "2024"),
        (None, &file, "3000"),
        (Some("4000"), &file, "4000"),
        (Some(""), &file, "2024"),
    ] {
        match process {
            Some(value) => env.set("LANGGRAPH_PORT", value),
            None => env.unset("LANGGRAPH_PORT"),
        };
        assert_eq!(langgraph_base_url(file), format!("http://127.0.0.1:{port}"));
    }
}
