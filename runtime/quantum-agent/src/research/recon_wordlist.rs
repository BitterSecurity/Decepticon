use std::collections::HashSet;

use quantum_agent_harness::prelude::{Fail, ToolRef, tool_fn};
use quantum_agent_harness::quantum_agent_llm::tool::ToolRuntime;
use serde_json::{Map, Value, json};

const TOOL_NAME: &str = "recon_wordlist_generate";
const TOOL_DOC: &str = "Generate a custom wordlist for directory/endpoint bruteforcing.\n\nCombines common API paths, technology-specific admin panels, backup\nfile patterns, and version-specific paths into a single list.\n\nArgs:\n    target: Domain or application name (used in backup-file naming).\n    technology: Detected technology stack (e.g. ``\"wordpress\"``,\n        ``\"spring\"``, ``\"laravel\"``).  Case-insensitive.";

const COMMON_API_PATHS: &[&str] = &[
    "/api",
    "/api/v1",
    "/api/v2",
    "/api/v3",
    "/graphql",
    "/graphiql",
    "/swagger",
    "/swagger-ui",
    "/swagger.json",
    "/swagger.yaml",
    "/openapi.json",
    "/openapi.yaml",
    "/api-docs",
    "/health",
    "/healthz",
    "/ready",
    "/readyz",
    "/metrics",
    "/prometheus",
    "/status",
    "/debug",
    "/debug/pprof",
    "/debug/vars",
    "/.well-known/openid-configuration",
    "/.well-known/jwks.json",
    "/actuator",
    "/actuator/env",
    "/actuator/health",
    "/info",
    "/env",
    "/trace",
    "/admin",
    "/admin/login",
    "/administrator",
    "/console",
    "/dashboard",
    "/wp-admin",
    "/wp-login.php",
    "/robots.txt",
    "/sitemap.xml",
    "/server-status",
    "/server-info",
    "/.git/HEAD",
    "/.git/config",
    "/.env",
    "/.env.bak",
    "/.env.local",
    "/.DS_Store",
    "/web.config",
    "/crossdomain.xml",
];

struct TechPaths {
    name: &'static str,
    paths: &'static [&'static str],
}

const TECH_PATHS: &[TechPaths] = &[
    TechPaths {
        name: "wordpress",
        paths: &[
            "/wp-json/wp/v2/users",
            "/wp-json/wp/v2/posts",
            "/wp-content/uploads/",
            "/wp-includes/",
            "/xmlrpc.php",
            "/wp-cron.php",
            "/wp-config.php.bak",
            "/wp-config.php~",
            "/wp-admin/install.php",
            "/wp-admin/setup-config.php",
        ],
    },
    TechPaths {
        name: "drupal",
        paths: &[
            "/user/login",
            "/admin/config",
            "/core/install.php",
            "/update.php",
            "/CHANGELOG.txt",
            "/README.txt",
            "/sites/default/files/",
            "/sites/default/settings.php",
        ],
    },
    TechPaths {
        name: "joomla",
        paths: &[
            "/administrator/",
            "/configuration.php",
            "/README.txt",
            "/htaccess.txt",
            "/api/index.php/v1/config/application",
        ],
    },
    TechPaths {
        name: "laravel",
        paths: &[
            "/_ignition/health-check",
            "/_ignition/execute-solution",
            "/telescope",
            "/horizon",
            "/storage/logs/laravel.log",
            "/.env",
        ],
    },
    TechPaths {
        name: "django",
        paths: &[
            "/admin/",
            "/admin/login/",
            "/__debug__/",
            "/api-auth/",
            "/static/admin/",
        ],
    },
    TechPaths {
        name: "rails",
        paths: &[
            "/rails/info/properties",
            "/rails/info/routes",
            "/rails/mailers",
            "/sidekiq",
        ],
    },
    TechPaths {
        name: "spring",
        paths: &[
            "/actuator",
            "/actuator/env",
            "/actuator/health",
            "/actuator/beans",
            "/actuator/configprops",
            "/actuator/mappings",
            "/actuator/trace",
            "/actuator/heapdump",
            "/actuator/threaddump",
            "/jolokia",
            "/jolokia/list",
            "/h2-console",
        ],
    },
    TechPaths {
        name: "express",
        paths: &["/graphql", "/graphiql", "/__coverage__", "/socket.io/"],
    },
    TechPaths {
        name: "tomcat",
        paths: &[
            "/manager/html",
            "/manager/status",
            "/host-manager/html",
            "/examples/",
            "/docs/",
            "/WEB-INF/web.xml",
        ],
    },
    TechPaths {
        name: "nginx",
        paths: &["/nginx_status", "/.nginx.conf"],
    },
    TechPaths {
        name: "apache",
        paths: &["/server-status", "/server-info", "/.htaccess", "/.htpasswd"],
    },
    TechPaths {
        name: "iis",
        paths: &[
            "/web.config",
            "/iisstart.htm",
            "/aspnet_client/",
            "/trace.axd",
        ],
    },
    TechPaths {
        name: "nextjs",
        paths: &[
            "/_next/data/",
            "/_next/static/",
            "/api/auth/session",
            "/api/auth/providers",
        ],
    },
    TechPaths {
        name: "flask",
        paths: &["/console", "/static/", "/debug"],
    },
];

const BACKUP_PATTERNS: &[&str] = &[
    "/{name}.bak",
    "/{name}.old",
    "/{name}.orig",
    "/{name}.save",
    "/{name}.swp",
    "/{name}~",
    "/{name}.tar.gz",
    "/{name}.zip",
    "/backup/",
    "/backups/",
    "/db.sql",
    "/dump.sql",
    "/database.sql",
];

fn python_strip(text: &str) -> &str {
    text.trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}'))
}

fn strip_wildcard(target: &str) -> String {
    python_strip(target.strip_prefix("*.").unwrap_or(target)).to_lowercase()
}

fn tech_paths(tech: &str) -> Option<&'static [&'static str]> {
    if tech.is_empty() {
        return None;
    }
    if let Some(entry) = TECH_PATHS.iter().find(|entry| entry.name == tech) {
        return Some(entry.paths);
    }
    TECH_PATHS
        .iter()
        .find(|entry| tech.contains(entry.name) || entry.name.contains(tech))
        .map(|entry| entry.paths)
}

fn dedupe(paths: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for path in paths {
        if seen.insert(path.clone()) {
            unique.push(path);
        }
    }
    unique
}

fn dump_result(target: &str, technology: &str, paths: Vec<String>) -> String {
    let total_count = paths.len();
    let mut root = Map::new();
    root.insert("target".into(), Value::String(target.to_owned()));
    root.insert("technology".into(), Value::String(technology.to_owned()));
    root.insert(
        "paths".into(),
        Value::Array(paths.into_iter().map(Value::String).collect()),
    );
    root.insert("total_count".into(), json!(total_count));
    serde_json::to_string_pretty(&Value::Object(root)).expect("recon wordlist json")
}

pub fn recon_wordlist_generate(target: &str, technology: &str) -> String {
    let target = strip_wildcard(target);
    let tech = python_strip(technology).to_lowercase();
    let mut paths: Vec<String> = COMMON_API_PATHS
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
    if let Some(extra) = tech_paths(&tech) {
        paths.extend(extra.iter().map(|path| (*path).to_owned()));
    }
    let base_name = target.split('.').next().unwrap_or("");
    for pattern in BACKUP_PATTERNS {
        paths.push(pattern.replace("{name}", base_name));
    }
    let unique = dedupe(paths);
    let technology_label = if tech.is_empty() {
        "generic"
    } else {
        tech.as_str()
    };
    dump_result(&target, technology_label, unique)
}

fn required_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(string_type_error(name, value));
            None
        }
        None => {
            errors.push(missing_error(name, args));
            None
        }
    }
}

fn optional_str<'a>(
    args: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
    errors: &mut Vec<String>,
) -> Option<&'a str> {
    match args.get(name) {
        None => Some(default),
        Some(Value::String(value)) => Some(value),
        Some(value) => {
            errors.push(string_type_error(name, value));
            None
        }
    }
}

fn missing_error(name: &str, args: &Map<String, Value>) -> String {
    format!(
        "{name}\n  Field required [type=missing, input_value={}, input_type=dict]",
        truncate_input_value(&python_repr(&Value::Object(args.clone())))
    )
}

fn string_type_error(name: &str, value: &Value) -> String {
    format!(
        "{name}\n  Input should be a valid string [type=string_type, input_value={}, input_type={}]",
        truncate_input_value(&python_repr(value)),
        fail_type(value)
    )
}

fn truncate_input_value(repr: &str) -> String {
    if repr.len() <= 50 {
        return repr.to_owned();
    }
    format!("{}...{}", prefix_bytes(repr, 25), suffix_bytes(repr, 24))
}

fn prefix_bytes(text: &str, max_bytes: usize) -> &str {
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        let next = index + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &text[..end]
}

fn suffix_bytes(text: &str, max_bytes: usize) -> &str {
    let mut start = text.len();
    for (index, _) in text.char_indices().rev() {
        if text.len() - index > max_bytes {
            break;
        }
        start = index;
    }
    &text[start..]
}

fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => python_repr_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", python_repr_str(key), python_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_ascii_control() || c == '\u{7f}' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn is_python_int(number: &serde_json::Number) -> bool {
    let text = number.to_string();
    !text.contains('.') && !text.contains('e') && !text.contains('E')
}

fn fail_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if is_python_int(number) => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn validation_error(errors: &[String]) -> Fail {
    let noun = if errors.len() == 1 { "error" } else { "errors" };
    Fail::Py(
        "ValidationError",
        format!(
            "{} validation {noun} for {TOOL_NAME}\n{}",
            errors.len(),
            errors.join("\n")
        ),
    )
}

fn invoke(args: &Map<String, Value>) -> Result<String, Fail> {
    let mut errors = Vec::new();
    let target = required_str(args, "target", &mut errors);
    let technology = optional_str(args, "technology", "", &mut errors);
    match (target, technology) {
        (Some(target), Some(technology)) if errors.is_empty() => {
            Ok(recon_wordlist_generate(target, technology))
        }
        _ => Err(validation_error(&errors)),
    }
}

pub fn tool() -> ToolRef {
    tool_fn(
        TOOL_NAME,
        TOOL_DOC,
        json!({
            "type": "object"
        }),
        |args, _runtime: ToolRuntime| async move {
            match invoke(&args) {
                Ok(dump) => Ok::<_, Fail>(Value::String(dump)),
                Err(Fail::Py(_, message)) => Ok(Value::String(message)),
                Err(other) => Err(other),
            }
        },
    )
    .into_ref()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use quantum_agent_harness::prelude::{
        BackendRef, GenericFakeChatModel, ModelInfo, StateBackend, messages,
    };
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::roles;
    use crate::{AgentBuild, build_agent};

    fn sha256_hex(text: &str) -> String {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }

    fn assert_dump(target: &str, technology: &str, expected: &str) {
        let dump = recon_wordlist_generate(target, technology);
        assert_eq!(sha256_hex(&dump), expected, "{dump}");
        assert!(!dump.ends_with('\n'));
    }

    fn expect_validation(args: Value, expected: &str) {
        match invoke(args.as_object().unwrap()) {
            Err(Fail::Py(kind, message)) => {
                assert_eq!(kind, "ValidationError");
                assert_eq!(message, expected);
            }
            other => panic!("expected ValidationError, got {other:?}"),
        }
    }

    fn parsed(target: &str, technology: &str) -> Value {
        serde_json::from_str(&recon_wordlist_generate(target, technology)).unwrap()
    }

    #[test]
    fn fixture_hashes_match_python_oracle() {
        const DEFAULT: &str = "e2fe6a5ff27a596ce80ad51d42311cfcd5248078e4876ce2165b7aeb595b724a";
        const WORDPRESS: &str = "281d660fcbae72c34ea2db788781801a5dea78d59ea8bd0955a054acff26b025";
        const EMPTY_TARGET: &str =
            "80603fe6d0cb4f8f18a27d02bff4eb0e737ee6d9c077b3eaec1b1ae2d0d0ea61";
        assert_dump("example.com", "", DEFAULT);
        assert_dump("*.Example.COM", "", DEFAULT);
        assert_dump("  Example.COM  ", "", DEFAULT);
        assert_dump("\texample.com\n", "", DEFAULT);
        assert_dump("example.com", "   ", DEFAULT);
        assert_dump("example.com", "wordpress", WORDPRESS);
        assert_dump("example.com", "WORDPRESS", WORDPRESS);
        assert_dump(
            "example.com",
            "  laravel  ",
            "e44a71204e79fe8113552d19b65de0abbc10f161cdf3feb4537d292a9aaecffc",
        );
        assert_dump(
            "example.com",
            "spring boot",
            "e01e764eabcf316439ab64167ac249e2a34d402adf530ec01f481dbf14cdb66c",
        );
        assert_dump(
            "example.com",
            "Spring Boot",
            "e01e764eabcf316439ab64167ac249e2a34d402adf530ec01f481dbf14cdb66c",
        );
        assert_dump(
            "example.com",
            "word",
            "03d89fa554b1e73c7f1a0d2eb99423d7a87be7360efd46deda97ab7208e5459c",
        );
        assert_dump(
            "example.com",
            "press",
            "cae3ad9df1da7bc4cea8ec7759dae785ab6726a3936bd97ba4a26c7de2ab4a6d",
        );
        assert_dump(
            "example.com",
            "js",
            "7121e3dc5c0fbdd9118d49c2e2e25748c95f302d6a8851960f69566aef7a5bda",
        );
        assert_dump(
            "example.com",
            "a",
            "6a07fa863dbe02449e6e43987081ed4df72a63aedd89b511b560c5d587d97cf4",
        );
        assert_dump(
            "example.com",
            "i",
            "975550369944c93c4284cb50fcf4db81d93ae0c7bc062e20c3a8b6d14ba1e9c9",
        );
        assert_dump(
            "example.com",
            "sql",
            "33748004e465dcbee34979307e561bef73ccd5745299685c117172a06d5b33a0",
        );
        assert_dump(
            "example.com",
            "wordpress laravel",
            "5487e06b56ab42fb5b4adcfd393be68ebda4e4b36bfc73570ded9b8eb688ee27",
        );
        assert_dump(
            "example.com",
            "boot spring",
            "d5a902cc82bf45257534ec412e2bdcda0bd6fc0e5e9d68639a5245e377488217",
        );
        assert_dump(
            "예시.한국",
            "",
            "a1d37665de984412ed158fd9436ba74bae00a8e60b4fa560be58cd235222d16f",
        );
        assert_dump(
            "예시.한국",
            "django",
            "9da1dd0682b149ed8ae0619a04aeca68d1989292ad6c471f9b41bd02102a05fb",
        );
        assert_dump("", "", EMPTY_TARGET);
        assert_dump("   ", "", EMPTY_TARGET);
        assert_dump("*.", "", EMPTY_TARGET);
        assert_dump(
            "*",
            "",
            "14302e550214fc5982edf0d7f27804be4a3917268940bd0310291339c6fffae7",
        );
        assert_dump(
            "*.*.example.com",
            "",
            "b8c1eb9d8c4b181c216f53da8f9674e3f7b12904d1f1928e550c00a9876e0b2e",
        );
        assert_dump(
            "ex ample.com",
            "",
            "ff7c6dba2616c11bed79458af96021282631a21ebd3275afc34a20682975e9f5",
        );
        assert_dump(
            "*.foo.bar",
            "",
            "cab341d08cd678e2f13170efa81c247a63293d9ed27b58fbe96cc374038dfb05",
        );
        assert_dump(
            "localhost",
            "",
            "2b0b431d75ecfbeeafdeb4a2f73a600e7061335a4c063fb13ef6833b9b9a4987",
        );
        assert_dump(
            ".hidden",
            "",
            "665ae0322136148eb7cbae0e4cd4fefd6e217eb5b22ce5f803adbeac93b19fc9",
        );
        assert_dump(
            "example.com.",
            "",
            "e3f3f0ae9cd420787ba1b9e2f81e91b642acb5f7523b0608e6e9a728e4abc52e",
        );
        assert_dump(
            "foo.bar.baz",
            "spring",
            "3a14d937443bf4950d3cce8767052a707ec345dc913aa99d71fc5f8a910b43af",
        );
        assert_dump(
            "example.com",
            "nextjs",
            "1a8ad37f2fa59de9ea4d1bcc2cd1da6a37ec20fbed04dd560da223687ff72a7b",
        );
        assert_dump(
            "example.com",
            "flask",
            "cf002d324034df75e04b0d88f72a36ded58d1fecbcc485307d432678af7cbbac",
        );
        assert_dump(
            "example.com",
            "express",
            "999fbba96b0b14da67ebd4f0a5886eba20e220cecf7102f920571db0d375cca3",
        );
        assert_dump(
            "example.com",
            "apache",
            "2989b5e5902fe03209faad0657c42d51c4dd79dce9f2db6cfd3920996dcb21e6",
        );
        assert_dump(
            "example.com",
            "iis",
            "8346d089ae0d5ab5c2dcdec46129aefd2be4306de8cd2ed1f4be896141c09aab",
        );
        assert_dump(
            "example.com",
            "tomcat",
            "df63a18e41a5fa931ac25e5eb9d3cd5900bab11788345469b9f8f6261d967f7b",
        );
        assert_dump(
            "example.com",
            "nginx",
            "1b5eac10d334970b034835edbd0a71cd20199b3605322287bcc646e210886a4c",
        );
        assert_dump(
            "example.com",
            "drupal",
            "261f0b9da21c9b78f6f1542d052f77191573a45870e7df6d443cf0e63c32ea85",
        );
        assert_dump(
            "example.com",
            "joomla",
            "f4f50b588a2e2bab898bc2ce94d921d598c1ea8b900aef81654bd8c50d4a9294",
        );
        assert_dump(
            "example.com",
            "rails",
            "d47e1cfed85cc43dc5454f6364f35c00d7b09dd40d822669172f3866d826df37",
        );
        assert_dump(
            "APP.EXAMPLE.COM",
            "LARAVEL",
            "9ed3834d36eec373f04647f493b51d718e3d882a3440ba9540207350cf47da5a",
        );
        assert_dump(
            "ex\"ample.com",
            "",
            "214535fe594d98bc1fb755b17dd391a616cbe441b7b9c9c3ab2ff62baa072e64",
        );
        assert_dump(
            "example.com",
            "워드프레스",
            "8d72ea1fe0fdb995eed0945b4b7cd42521ea24dea131e83fcc4dcd7201a4f793",
        );
        assert_dump(
            "example.com",
            "WordPress CMS",
            "1224d7e1c0825d8047df122313be2f69d59539e7f033267c176622c99b189c4d",
        );
        assert_dump(
            "my-app.io",
            "express.js",
            "2f1d6386c9f694f63de864b0609a7e5c0fd1cf95a4bb9df2c731624bf5c73d1b",
        );
        assert_dump("example.com", "\u{1c}", DEFAULT);
        assert_dump("\u{1c}example.com", "", DEFAULT);
        assert_dump("example.com\u{1c}", "", DEFAULT);
        assert_dump("\u{1c}", "", EMPTY_TARGET);
        let hangul = recon_wordlist_generate("예시.한국", "");
        assert_eq!(hangul.chars().count(), 1214);
        assert!(hangul.contains("예시.한국"));
        assert!(!hangul.contains("\\u"));
    }

    #[test]
    fn omitted_technology_and_invoke_defaults() {
        let omitted = invoke(json!({"target": "example.com"}).as_object().unwrap()).unwrap();
        assert_eq!(
            sha256_hex(&omitted),
            "e2fe6a5ff27a596ce80ad51d42311cfcd5248078e4876ce2165b7aeb595b724a"
        );
        let empty = invoke(
            json!({"target": "example.com", "technology": ""})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(omitted, empty);
        let extra = invoke(
            json!({"target": "example.com", "nope": 1})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(omitted, extra);
        let parsed_dump: Value = serde_json::from_str(&omitted).unwrap();
        let keys: Vec<_> = parsed_dump.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["target", "technology", "paths", "total_count"]);
        assert_eq!(parsed_dump["technology"], "generic");
        assert_eq!(parsed_dump["total_count"], 63);
        assert!(omitted.starts_with("{\n  \"target\": \"example.com\""));
        let wordpress = invoke(
            json!({"target": "example.com", "technology": "wordpress"})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            sha256_hex(&wordpress),
            "281d660fcbae72c34ea2db788781801a5dea78d59ea8bd0955a054acff26b025"
        );
    }

    #[test]
    fn technology_match_and_backup_name_follow_python() {
        let spring = parsed("example.com", "spring boot");
        assert_eq!(spring["technology"], "spring boot");
        let spring_paths: Vec<_> = spring["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap())
            .collect();
        assert!(spring_paths.contains(&"/actuator/beans"));
        assert!(spring_paths.contains(&"/h2-console"));

        let laravel = parsed("example.com", "laravel");
        let laravel_paths: Vec<_> = laravel["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap())
            .collect();
        assert_eq!(
            laravel_paths
                .iter()
                .filter(|path| **path == "/.env")
                .count(),
            1
        );
        assert!(laravel_paths.contains(&"/telescope"));

        let first_key = parsed("example.com", "wordpress laravel");
        let first_paths: Vec<_> = first_key["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap())
            .collect();
        assert_eq!(first_key["technology"], "wordpress laravel");
        assert!(first_paths.contains(&"/xmlrpc.php"));
        assert!(!first_paths.contains(&"/telescope"));

        let unmatched = parsed("example.com", "sql");
        assert_eq!(unmatched["technology"], "sql");
        assert_eq!(unmatched["total_count"], 63);

        let hidden = parsed(".hidden", "");
        let hidden_paths: Vec<_> = hidden["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap())
            .collect();
        assert!(hidden_paths.contains(&"/.bak"));
        assert!(hidden_paths.contains(&"/~"));

        let nested_wildcard = parsed("*.*.example.com", "");
        assert_eq!(nested_wildcard["target"], "*.example.com");
        let nested_paths: Vec<_> = nested_wildcard["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap())
            .collect();
        assert!(nested_paths.contains(&"/*.bak"));
    }

    #[test]
    fn docstring_and_tool_name_stay_unattached() {
        assert!(TOOL_DOC.contains("Case-insensitive."));
        assert!(TOOL_DOC.contains("``\"wordpress\"``"));
        assert_eq!(tool().name(), "recon_wordlist_generate");
        assert_eq!(super::super::tool().name(), "google_dork_target");
        assert_eq!(crate::research::scanner::tool().name(), "rank_candidates");
    }

    #[test]
    fn raise_paths_keep_validation_error() {
        expect_validation(
            json!({}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Field required [type=missing, input_value={}, input_type=dict]",
        );
        expect_validation(
            json!({"target": null}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]",
        );
        expect_validation(
            json!({"target": 1}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]",
        );
        expect_validation(
            json!({"target": true}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=True, input_type=bool]",
        );
        expect_validation(
            json!({"target": false}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=False, input_type=bool]",
        );
        expect_validation(
            json!({"target": 1.5}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=1.5, input_type=float]",
        );
        expect_validation(
            json!({"target": ["example.com"]}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=['example.com'], input_type=list]",
        );
        expect_validation(
            json!({"target": {"d": "example.com"}}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value={'d': 'example.com'}, input_type=dict]",
        );
        expect_validation(
            json!({"target": ["a", 1]}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=['a', 1], input_type=list]",
        );
        expect_validation(
            json!({"target": "example.com", "technology": null}),
            "1 validation error for recon_wordlist_generate\ntechnology\n  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]",
        );
        expect_validation(
            json!({"target": "example.com", "technology": 1}),
            "1 validation error for recon_wordlist_generate\ntechnology\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]",
        );
        expect_validation(
            json!({"target": "example.com", "technology": true}),
            "1 validation error for recon_wordlist_generate\ntechnology\n  Input should be a valid string [type=string_type, input_value=True, input_type=bool]",
        );
        expect_validation(
            json!({"target": "example.com", "technology": false}),
            "1 validation error for recon_wordlist_generate\ntechnology\n  Input should be a valid string [type=string_type, input_value=False, input_type=bool]",
        );
        expect_validation(
            json!({"target": "example.com", "technology": ["wordpress"]}),
            "1 validation error for recon_wordlist_generate\ntechnology\n  Input should be a valid string [type=string_type, input_value=['wordpress'], input_type=list]",
        );
        expect_validation(
            json!({"target": "example.com", "technology": {"a": 1}}),
            "1 validation error for recon_wordlist_generate\ntechnology\n  Input should be a valid string [type=string_type, input_value={'a': 1}, input_type=dict]",
        );
        expect_validation(
            json!({"target": 1, "technology": null}),
            "2 validation errors for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\ntechnology\n  Input should be a valid string [type=string_type, input_value=None, input_type=NoneType]",
        );
        expect_validation(
            json!({"technology": 1}),
            "2 validation errors for recon_wordlist_generate\ntarget\n  Field required [type=missing, input_value={'technology': 1}, input_type=dict]\ntechnology\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]",
        );
        expect_validation(
            json!({"target": ["example.com"], "technology": ["wordpress"]}),
            "2 validation errors for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=['example.com'], input_type=list]\ntechnology\n  Input should be a valid string [type=string_type, input_value=['wordpress'], input_type=list]",
        );
        expect_validation(
            json!({"target": {"d": "example.com"}, "technology": {"a": 1}}),
            "2 validation errors for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value={'d': 'example.com'}, input_type=dict]\ntechnology\n  Input should be a valid string [type=string_type, input_value={'a': 1}, input_type=dict]",
        );
        expect_validation(
            json!({"target": 100000000000000000000u128}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=100000000000000000000, input_type=int]",
        );
        expect_validation(
            json!({"target": ["\u{1}"]}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=['\\x01'], input_type=list]",
        );
        expect_validation(
            json!({"target": ["x".repeat(80)]}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=['xxxxxxxxxxxxxxxxxxxxxxx...xxxxxxxxxxxxxxxxxxxxxx'], input_type=list]",
        );
        expect_validation(
            json!({"target": ["예예예예예예예예예예예예예예예예"]}),
            "1 validation error for recon_wordlist_generate\ntarget\n  Input should be a valid string [type=string_type, input_value=['예예예예예예예...예예예예예예예'], input_type=list]",
        );
    }

    #[test]
    fn recon_wordlist_generate_stays_off_live_role_inventories() {
        let backend: BackendRef = Arc::new(StateBackend);
        let roster = roles::builtin_roster();
        assert_eq!(roster.specs.len(), 23);
        for spec in roster.specs {
            let standard: Vec<_> = roles::standard_tools(&spec.name, &[], &[], &[], &backend)
                .iter()
                .map(|attached| attached.name().to_string())
                .collect();
            let selected: Vec<_> = roles::tools_for_role(&spec.name, &[], &[], &[], &backend)
                .iter()
                .map(|attached| attached.name().to_string())
                .collect();
            assert!(
                !standard.iter().any(|name| name == TOOL_NAME),
                "{} standard_tools attached {TOOL_NAME}",
                spec.name
            );
            assert!(
                !selected.iter().any(|name| name == TOOL_NAME),
                "{} tools_for_role attached {TOOL_NAME}",
                spec.name
            );
        }
        assert_eq!(crate::research::scanner::tool().name(), "rank_candidates");
    }

    async fn invoke_tool_path(args: Value) -> String {
        let graph = build_agent(AgentBuild {
            model: Arc::new(GenericFakeChatModel::new([
                messages::ai(
                    "",
                    None,
                    &[messages::ToolCall::new(TOOL_NAME, args, "recon-wordlist-1")],
                ),
                json!("Done."),
            ])),
            role: "analyst".into(),
            system_prompt: "Generate a recon wordlist.".into(),
            backend: Arc::new(StateBackend) as BackendRef,
            subagents: vec![],
            tools: vec![tool()],
            model_info: ModelInfo::default(),
            step_budget: None,
            budget: None,
            sandbox_notification: None,
            model_override: None,
            run_controls: None,
        })
        .unwrap();
        let state = Arc::new(graph)
            .invoke(json!({"messages":[{"role":"user","content":"Generate a recon wordlist"}]}))
            .await
            .unwrap()
            .value;
        let reply = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(Value::as_str) == Some("recon-wordlist-1")
            })
            .unwrap();
        let text = messages::content_text(reply);
        text.split_once("<untrusted_tool_output>\n")
            .and_then(|(_, rest)| rest.rsplit_once("\n</untrusted_tool_output>"))
            .map(|(payload, _)| payload.to_owned())
            .unwrap_or(text)
    }

    #[tokio::test]
    async fn tool_call_path_matches_python_default_and_wordpress() {
        let default = invoke_tool_path(json!({"target": "example.com"})).await;
        assert_eq!(
            sha256_hex(&default),
            "e2fe6a5ff27a596ce80ad51d42311cfcd5248078e4876ce2165b7aeb595b724a"
        );
        let wordpress =
            invoke_tool_path(json!({"target": "example.com", "technology": "wordpress"})).await;
        assert_eq!(
            sha256_hex(&wordpress),
            "281d660fcbae72c34ea2db788781801a5dea78d59ea8bd0955a054acff26b025"
        );
    }

    #[tokio::test]
    async fn graph_invoke_returns_python_validation_error_core() {
        let raises = [
            json!({}),
            json!({"target": null}),
            json!({"target": 1}),
            json!({"target": true}),
            json!({"target": false}),
            json!({"target": 1.5}),
            json!({"target": ["example.com"]}),
            json!({"target": {"d": "example.com"}}),
            json!({"target": ["a", 1]}),
            json!({"target": "example.com", "technology": null}),
            json!({"target": "example.com", "technology": 1}),
            json!({"target": "example.com", "technology": true}),
            json!({"target": "example.com", "technology": false}),
            json!({"target": "example.com", "technology": ["wordpress"]}),
            json!({"target": "example.com", "technology": {"a": 1}}),
            json!({"target": 1, "technology": null}),
            json!({"technology": 1}),
            json!({"target": ["example.com"], "technology": ["wordpress"]}),
            json!({"target": {"d": "example.com"}, "technology": {"a": 1}}),
            json!({"target": 1, "technology": 1}),
            json!({"target": null, "technology": null}),
            json!({"target": 100000000000000000000u128}),
            json!({"target": ["\u{1}"]}),
            json!({"target": ["x".repeat(80)]}),
            json!({"target": ["예예예예예예예예예예예예예예예예"]}),
            json!({"technology": "x".repeat(80)}),
        ];
        for args in raises {
            let expected = match invoke(args.as_object().unwrap()) {
                Err(Fail::Py(kind, message)) => {
                    assert_eq!(kind, "ValidationError");
                    message
                }
                other => panic!("expected ValidationError, got {other:?}"),
            };
            let got = invoke_tool_path(args.clone()).await;
            assert_eq!(got, expected, "{args}");
            assert!(
                !got.contains("Error invoking tool"),
                "graph returned ToolInvocationError text: {got}"
            );
        }
    }

    #[test]
    fn emit_compare_dumps() {
        let Some(dir) = std::env::var_os("RECON_WORDLIST_COMPARE_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cases = [
            ("example.com", ""),
            ("*.Example.COM", ""),
            ("  Example.COM  ", ""),
            ("\texample.com\n", ""),
            ("example.com", "wordpress"),
            ("example.com", "WORDPRESS"),
            ("example.com", "  laravel  "),
            ("example.com", "spring boot"),
            ("example.com", "word"),
            ("example.com", "press"),
            ("example.com", "js"),
            ("example.com", "a"),
            ("example.com", "i"),
            ("example.com", "sql"),
            ("example.com", "wordpress laravel"),
            ("example.com", "boot spring"),
            ("example.com", "   "),
            ("예시.한국", ""),
            ("예시.한국", "django"),
            ("", ""),
            ("   ", ""),
            ("*.", ""),
            ("*", ""),
            ("*.*.example.com", ""),
            ("ex ample.com", ""),
            ("*.foo.bar", ""),
            ("localhost", ""),
            (".hidden", ""),
            ("example.com.", ""),
            ("foo.bar.baz", "spring"),
            ("example.com", "nextjs"),
            ("example.com", "flask"),
            ("example.com", "express"),
            ("example.com", "apache"),
            ("example.com", "iis"),
            ("example.com", "tomcat"),
            ("example.com", "nginx"),
            ("example.com", "drupal"),
            ("example.com", "joomla"),
            ("example.com", "rails"),
            ("example.com", "Spring Boot"),
            ("APP.EXAMPLE.COM", "LARAVEL"),
            ("ex\"ample.com", ""),
            ("example.com", "워드프레스"),
            ("example.com", "WordPress CMS"),
            ("my-app.io", "express.js"),
            ("example.com", "\u{1c}"),
            ("\u{1c}example.com", ""),
            ("example.com\u{1c}", ""),
            ("\u{1c}", ""),
        ];
        for (index, (target, technology)) in cases.iter().enumerate() {
            let dump = recon_wordlist_generate(target, technology);
            std::fs::write(dir.join(format!("{index:02}.json")), dump).unwrap();
        }
        let omitted = invoke(json!({"target": "example.com"}).as_object().unwrap()).unwrap();
        std::fs::write(dir.join("omitted.json"), omitted).unwrap();
        let raises = [
            json!({}),
            json!({"target": null}),
            json!({"target": 1}),
            json!({"target": true}),
            json!({"target": false}),
            json!({"target": 1.5}),
            json!({"target": ["example.com"]}),
            json!({"target": {"d": "example.com"}}),
            json!({"target": ["a", 1]}),
            json!({"target": "example.com", "technology": null}),
            json!({"target": "example.com", "technology": 1}),
            json!({"target": "example.com", "technology": true}),
            json!({"target": "example.com", "technology": false}),
            json!({"target": "example.com", "technology": ["wordpress"]}),
            json!({"target": "example.com", "technology": {"a": 1}}),
            json!({"target": 1, "technology": null}),
            json!({"technology": 1}),
            json!({"target": ["example.com"], "technology": ["wordpress"]}),
            json!({"target": {"d": "example.com"}, "technology": {"a": 1}}),
            json!({"target": 1, "technology": 1}),
            json!({"target": null, "technology": null}),
            json!({"target": 100000000000000000000u128}),
            json!({"target": ["\u{1}"]}),
            json!({"target": ["x".repeat(80)]}),
            json!({"target": ["예예예예예예예예예예예예예예예예"]}),
            json!({"technology": "x".repeat(80)}),
        ];
        for (index, args) in raises.iter().enumerate() {
            match invoke(args.as_object().unwrap()) {
                Err(Fail::Py(kind, message)) => {
                    std::fs::write(
                        dir.join(format!("raise-{index:02}.txt")),
                        format!("{kind}\n{message}"),
                    )
                    .unwrap();
                }
                other => panic!("expected ValidationError, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn emit_graph_compare_dumps() {
        let Some(dir) = std::env::var_os("RECON_WORDLIST_GRAPH_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let successes = [
            json!({"target": "example.com"}),
            json!({"target": "example.com", "technology": "wordpress"}),
            json!({"target": "example.com", "technology": "wp"}),
            json!({"target": "example.com", "technology": "press"}),
            json!({"target": "example.com", "technology": "spring boot"}),
            json!({"target": "예시.한국"}),
        ];
        for (index, args) in successes.iter().enumerate() {
            let dump = invoke_tool_path(args.clone()).await;
            std::fs::write(dir.join(format!("graph-ok-{index:02}.json")), dump).unwrap();
        }
        let raises = [
            json!({}),
            json!({"target": null}),
            json!({"target": 1}),
            json!({"target": true}),
            json!({"target": false}),
            json!({"target": 1.5}),
            json!({"target": ["example.com"]}),
            json!({"target": {"d": "example.com"}}),
            json!({"target": ["a", 1]}),
            json!({"target": "example.com", "technology": null}),
            json!({"target": "example.com", "technology": 1}),
            json!({"target": "example.com", "technology": true}),
            json!({"target": "example.com", "technology": false}),
            json!({"target": "example.com", "technology": ["wordpress"]}),
            json!({"target": "example.com", "technology": {"a": 1}}),
            json!({"target": 1, "technology": null}),
            json!({"technology": 1}),
            json!({"target": ["example.com"], "technology": ["wordpress"]}),
            json!({"target": {"d": "example.com"}, "technology": {"a": 1}}),
            json!({"target": 1, "technology": 1}),
            json!({"target": null, "technology": null}),
            json!({"target": 100000000000000000000u128}),
            json!({"target": ["\u{1}"]}),
            json!({"target": ["x".repeat(80)]}),
            json!({"target": ["예예예예예예예예예예예예예예예예"]}),
            json!({"technology": "x".repeat(80)}),
        ];
        for (index, args) in raises.iter().enumerate() {
            let text = invoke_tool_path(args.clone()).await;
            std::fs::write(dir.join(format!("graph-raise-{index:02}.txt")), text).unwrap();
        }
    }
}
