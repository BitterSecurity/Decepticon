use super::super::discovery::is_plain_hostname;
use super::super::scope_targets::{
    build_scope_lists, is_dead_pattern, looks_like_ipv6, normalize_scope_target,
};
use super::{rows, strings};

#[test]
fn targets_normalize_as_in_go() {
    for row in rows("targets.json") {
        let input = row["in"].as_str().unwrap();
        let (out, error) = match normalize_scope_target(input) {
            Ok(out) => (out, None),
            Err(error) => (String::new(), Some(error.to_string())),
        };
        assert_eq!(out, row["out"], "{input:?}");
        assert_eq!(error.as_deref(), row["err"].as_str(), "{input:?}");
        assert_eq!(is_dead_pattern(input), row["dead"], "{input:?}");
        assert_eq!(is_plain_hostname(input), row["plain"], "{input:?}");
        assert_eq!(looks_like_ipv6(input), row["v6"], "{input:?}");
    }
}

#[test]
fn scope_lists_match_go() {
    for row in rows("scope_lists.json") {
        let field = |name: &str| row[name].as_str().unwrap();
        let built = build_scope_lists(field("targets"), field("out_of_scope"));
        match built {
            Ok(lists) => {
                assert!(row["err"].is_null(), "{row}");
                assert_eq!(lists.in_scope, strings(&row["in"]));
                assert_eq!(lists.out_of_scope, strings(&row["out"]));
                assert_eq!(lists.dropped, strings(&row["dropped"]));
            }
            Err(error) => assert_eq!(error.to_string(), row["err"]),
        }
    }
}
