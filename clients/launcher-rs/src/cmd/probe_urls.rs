//! Where a service that containers reach through `host.docker.internal` answers
//! on the host itself.

use crate::internal::platform::gourl::GoUrl;
use crate::internal::platform::{is_wsl, wsl_host_ip};

const CONTAINER_ALIAS: &str = "host.docker.internal";

/// The address itself, then the ones that replace the alias: the Windows host
/// under WSL, and this machine.
pub fn candidate_probe_urls(raw: &str) -> Vec<String> {
    let windows_host = if is_wsl() {
        wsl_host_ip()
    } else {
        String::new()
    };
    candidates_for(raw, &windows_host)
}

fn candidates_for(raw: &str, windows_host: &str) -> Vec<String> {
    let mut candidates = vec![raw.to_owned()];
    let Ok(mut url) = GoUrl::parse(raw) else {
        return candidates;
    };
    let port = match url.host.strip_prefix(CONTAINER_ALIAS) {
        Some("") => String::new(),
        Some(port) if port.starts_with(':') && !port[1..].contains(':') => port.to_owned(),
        _ => return candidates,
    };
    // An empty port is dropped, as in Go.
    let port = if port == ":" { "" } else { &port };
    for host in [windows_host, "127.0.0.1"] {
        if host.is_empty() {
            continue;
        }
        url.host = if host.contains(':') && !port.is_empty() {
            format!("[{host}]{port}")
        } else {
            format!("{host}{port}")
        };
        let candidate = url.to_string();
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::candidates_for;

    #[test]
    fn the_container_alias_is_replaced_by_host_addresses() {
        let alias = "http://host.docker.internal:11434";
        let wsl = "http://172.29.176.1:11434";
        let local = "http://127.0.0.1:11434";
        let cases: [(&str, &str, &[&str]); 9] = [
            ("http://10.0.0.5:11434", "", &["http://10.0.0.5:11434"]),
            (alias, "", &[alias, local]),
            (alias, "172.29.176.1", &[alias, wsl, local]),
            // The resolver of a WSL distribution can already be this machine.
            (alias, "127.0.0.1", &[alias, local]),
            (alias, "fd00::1", &[alias, "http://[fd00::1]:11434", local]),
            (
                "http://host.docker.internal",
                "",
                &["http://host.docker.internal", "http://127.0.0.1"],
            ),
            (
                "https://host.docker.internal:11434/v1",
                "",
                &[
                    "https://host.docker.internal:11434/v1",
                    "https://127.0.0.1:11434/v1",
                ],
            ),
            (
                "http://host.docker.internal:/x",
                "",
                &["http://host.docker.internal:/x", "http://127.0.0.1/x"],
            ),
            ("http://%zz", "172.29.176.1", &["http://%zz"]),
        ];
        for (raw, windows_host, want) in cases {
            assert_eq!(candidates_for(raw, windows_host), want, "{raw}");
        }
    }
}
