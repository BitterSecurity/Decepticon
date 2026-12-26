//! One-shot local hydration of the indexed reference repositories.

use std::path::Path;

use serde::Serialize;

use super::{fetch, h1, methodology, oneliners, payloads, poc};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HydrationResult {
    pub slug: String,
    pub ok: bool,
    pub present: bool,
    pub size_bytes: u64,
    pub error: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct HydrationReport {
    pub results: Vec<HydrationResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_error: Option<String>,
}

impl HydrationReport {
    pub fn success(&self) -> bool {
        self.index_error.is_none() && self.results.iter().all(|result| result.ok)
    }

    pub fn format_text(&self) -> String {
        let mut lines = vec!["Reference cache hydration:".to_owned()];
        for result in &self.results {
            let mark = if result.ok { "OK " } else { "ERR" };
            let extra = if result.error.is_empty() {
                String::new()
            } else {
                format!(" — {}", result.error)
            };
            lines.push(format!(
                "  [{mark}] {:<26} {:>8.1} MB{extra}",
                result.slug,
                result.size_bytes as f64 / (1024.0 * 1024.0)
            ));
        }
        if let Some(error) = &self.index_error {
            lines.push(format!("  [ERR] poc_index.json — {error}"));
        }
        lines.join("\n")
    }
}

pub fn hydrate(
    root: Option<&Path>,
    slugs: &[&str],
    rebuild_poc_index: bool,
) -> Result<HydrationReport, String> {
    hydrate_with_git(root, slugs, rebuild_poc_index, &fetch::Git::default())
}

pub(super) fn invalidate_readers(root: &Path, slug: &str) {
    match slug {
        "hackerone-reports" => h1::invalidate_cache_for_root(root),
        "all-about-bug-bounty" => methodology::invalidate_cache_for_root(root),
        "book-of-secret-knowledge" => oneliners::invalidate_cache_for_root(root),
        "payloads-all-the-things" => payloads::invalidate_cache_for_root(root),
        "trickest-cve" | "penetration-testing-poc" => poc::invalidate_cache_for_root(root),
        _ => {}
    }
}

pub(super) fn hydrate_with_git(
    root: Option<&Path>,
    slugs: &[&str],
    rebuild_poc_index: bool,
    git: &fetch::Git,
) -> Result<HydrationReport, String> {
    let root = fetch::cache_root(root)?;
    let targets: Vec<&str> = if slugs.is_empty() {
        fetch::INDEXED_SOURCES
            .iter()
            .map(|entry| entry.slug)
            .collect()
    } else {
        slugs.to_vec()
    };
    let mut results = Vec::with_capacity(targets.len());
    for slug in targets {
        let result = match fetch::source(slug) {
            Some(entry) => match git.ensure_cached(&root, entry) {
                Ok(status) => HydrationResult {
                    slug: slug.to_owned(),
                    ok: true,
                    present: true,
                    size_bytes: status.size_bytes,
                    error: String::new(),
                },
                Err(error) => {
                    let size = fetch::cached_size(&root, entry);
                    HydrationResult {
                        slug: slug.to_owned(),
                        ok: false,
                        present: size.is_some(),
                        size_bytes: size.unwrap_or(0),
                        error,
                    }
                }
            },
            None => HydrationResult {
                slug: slug.to_owned(),
                ok: false,
                present: false,
                size_bytes: 0,
                error: "unknown reference slug".into(),
            },
        };
        if result.ok {
            invalidate_readers(&root, slug);
        }
        results.push(result);
    }

    let poc_touched = results.iter().any(|result| {
        result.ok
            && matches!(
                result.slug.as_str(),
                "trickest-cve" | "penetration-testing-poc"
            )
    });
    let index_error = if rebuild_poc_index && poc_touched {
        let index = poc::build_index(Some(&root));
        if index.size() > 0 {
            poc::save_index(&index, &root)
                .err()
                .map(|error| error.to_string())
        } else {
            None
        }
    } else {
        None
    };
    Ok(HydrationReport {
        results,
        index_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[cfg(unix)]
    fn fake_git(root: &Path, remote: &str, fail: &str) -> fetch::Git {
        let script = root.join("fake-git");
        let commands = root.join("commands");
        let environment = root.join("git-environment");
        let source = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{commands}'\nprintf '%s|%s|%s|%s|%s|%s\\n' \"$GIT_TERMINAL_PROMPT\" \"$GIT_ALLOW_PROTOCOL\" \"$GIT_CONFIG_NOSYSTEM\" \"$GIT_CONFIG_GLOBAL\" \"$GIT_CONFIG_COUNT\" \"$GIT_ASKPASS\" > '{environment}'\ncase \"$*\" in\n  *remote.origin.url*) printf '%s\\n' '{remote}';;\n  *clone*) if [ '{fail}' = clone ]; then exit 19; fi; for arg in \"$@\"; do target=\"$arg\"; done; mkdir -p \"$target/.git\" \"$target/2021\"; printf 'CVE-2021-44228 https://example.test/poc\\n' > \"$target/2021/CVE-2021-44228.md\";;\n  *pull*) if [ '{fail}' = pull ]; then exit 29; fi;;\nesac\n",
            commands = commands.display(),
            environment = environment.display(),
        );
        fs::write(&script, source).unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script, permissions).unwrap();
        fetch::Git::at(script)
    }

    #[test]
    fn defaults_match_python_order_and_source_urls() {
        let slugs: Vec<_> = fetch::INDEXED_SOURCES
            .iter()
            .map(|entry| entry.slug)
            .collect();
        assert_eq!(
            slugs,
            [
                "payloads-all-the-things",
                "trickest-cve",
                "penetration-testing-poc",
                "hackerone-reports",
                "book-of-secret-knowledge",
                "redteam-tools",
                "all-about-bug-bounty",
            ]
        );
        assert!(
            fetch::INDEXED_SOURCES
                .iter()
                .all(|entry| entry.url.starts_with("https://github.com/"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn clone_subset_rebuilds_poc_index_and_is_repeatable() {
        let root = tempfile::tempdir().unwrap();
        let git = fake_git(root.path(), "https://github.com/trickest/cve", "");
        let report = hydrate_with_git(Some(root.path()), &["trickest-cve"], true, &git).unwrap();
        assert!(report.success());
        assert_eq!(report.results[0].slug, "trickest-cve");
        assert!(root.path().join("poc_index.json").is_file());
        assert_eq!(
            poc::lookup_poc("CVE-2021-44228", Some(root.path())),
            vec!["https://example.test/poc"]
        );
        let again = hydrate_with_git(Some(root.path()), &["trickest-cve"], true, &git).unwrap();
        assert!(again.success());
        assert!(again.results[0].present);
        let commands = fs::read_to_string(root.path().join("commands")).unwrap();
        assert!(commands.contains("clone --quiet --depth 1 -- https://github.com/trickest/cve"));
        assert!(commands.contains("pull --ff-only origin HEAD"));
        assert!(commands.contains("-c core.hooksPath=/dev/null"));
        assert!(commands.contains("-c credential.helper="));
        assert_eq!(
            fs::read_to_string(root.path().join("git-environment"))
                .unwrap()
                .trim(),
            "0|https:http|1|/dev/null|0|/bin/true"
        );
    }

    #[cfg(unix)]
    #[test]
    fn mismatch_and_git_failure_are_not_reported_as_success() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("trickest-cve");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join("README.md"), "already cached").unwrap();
        let mismatch = fake_git(root.path(), "https://evil.test/other", "");
        let report =
            hydrate_with_git(Some(root.path()), &["trickest-cve"], false, &mismatch).unwrap();
        assert!(!report.success());
        assert!(report.results[0].present);
        assert!(report.results[0].size_bytes >= "already cached".len() as u64);
        assert!(report.results[0].error.contains("remote URL mismatch"));
        let failing = fake_git(root.path(), "https://github.com/trickest/cve", "pull");
        let report =
            hydrate_with_git(Some(root.path()), &["trickest-cve"], false, &failing).unwrap();
        assert!(!report.success());
        assert!(report.results[0].present);
        assert!(report.results[0].size_bytes >= "already cached".len() as u64);
        assert!(report.results[0].error.contains("git exited"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_unknown_slug_do_not_escape_cache_root() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root.path().join("all-about-bug-bounty")).unwrap();
        let git = fake_git(root.path(), "", "");
        let report = hydrate_with_git(
            Some(root.path()),
            &["all-about-bug-bounty", "../../outside"],
            false,
            &git,
        )
        .unwrap();
        assert!(!report.success());
        assert_eq!(report.results.len(), 2);
        assert!(!report.results[0].present);
        assert!(!report.results[1].present);
        assert!(!outside.path().join(".git").exists());
    }

    #[cfg(unix)]
    #[test]
    fn existing_git_metadata_symlink_is_rejected_before_pull() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let git_dir = root.path().join("trickest-cve/.git");
        fs::create_dir_all(&git_dir).unwrap();
        symlink(outside.path(), git_dir.join("objects")).unwrap();
        let git = fake_git(root.path(), "https://github.com/trickest/cve", "");
        let report = hydrate_with_git(Some(root.path()), &["trickest-cve"], false, &git).unwrap();
        assert!(!report.success());
        assert!(report.results[0].error.contains("symlink"));
        assert!(!root.path().join("commands").exists());
    }

    #[cfg(unix)]
    #[test]
    fn partial_failure_preserves_successful_results() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("hackerone-reports/.git")).unwrap();
        let git = fake_git(
            root.path(),
            "https://github.com/reddelexc/hackerone-reports",
            "",
        );
        let report = hydrate_with_git(
            Some(root.path()),
            &["hackerone-reports", "bogus"],
            false,
            &git,
        )
        .unwrap();
        assert_eq!(report.results.len(), 2);
        assert!(report.results[0].ok);
        assert!(!report.results[1].ok);
        assert!(!report.success());
    }

    #[cfg(unix)]
    #[test]
    fn failed_clone_does_not_leave_a_checkout() {
        let root = tempfile::tempdir().unwrap();
        let git = fake_git(root.path(), "", "clone");
        let report =
            hydrate_with_git(Some(root.path()), &["hackerone-reports"], false, &git).unwrap();
        assert!(!report.success());
        assert!(!root.path().join("hackerone-reports").exists());
    }

    #[cfg(unix)]
    #[test]
    fn successful_update_invalidates_cached_methodology_even_if_repo_mtime_is_stable() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("all-about-bug-bounty");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join("SSRF.md"), "old chapter").unwrap();
        assert_eq!(
            methodology::load_chapters(Some(root.path()))[0].body,
            "old chapter"
        );
        fs::write(repo.join("SSRF.md"), "new chapter").unwrap();
        let git = fake_git(
            root.path(),
            "https://github.com/daffainfo/AllAboutBugBounty",
            "",
        );
        let report =
            hydrate_with_git(Some(root.path()), &["all-about-bug-bounty"], false, &git).unwrap();
        assert!(report.success());
        assert_eq!(
            methodology::load_chapters(Some(root.path()))[0].body,
            "new chapter"
        );
    }
}
