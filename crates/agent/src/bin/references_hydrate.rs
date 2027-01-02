//! Populate Decepticon's local reference cache on operator request.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use decepticon_quantum_runtime::references::hydrate;
use serde_json::json;

#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    root: Option<PathBuf>,
    slugs: Vec<String>,
    json: bool,
    help: bool,
}

fn usage() -> &'static str {
    "Usage: references_hydrate [--root PATH] [--slug SLUG]... [--json]\n\
     Fetch or update the seven indexed public reference repositories.\n\
     With no --slug, hydrate all seven. Cache root defaults to\n\
     DECEPTICON_REFERENCES_ROOT or ~/.decepticon/references."
}

fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut args = args.into_iter();
    let mut parsed = Args::default();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--root") => {
                parsed.root = Some(PathBuf::from(args.next().ok_or("--root requires a path")?));
            }
            Some("--slug") => {
                let value = args.next().ok_or("--slug requires a value")?;
                parsed.slugs.push(
                    value
                        .into_string()
                        .map_err(|_| "--slug must be valid UTF-8")?,
                );
            }
            Some("--json") => parsed.json = true,
            Some("-h" | "--help") => parsed.help = true,
            _ => return Err(format!("unknown argument: {}", arg.to_string_lossy())),
        }
    }
    Ok(parsed)
}

fn main() -> ExitCode {
    let args = match parse(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    if args.help {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let slugs: Vec<&str> = args.slugs.iter().map(String::as_str).collect();
    let report = match hydrate::hydrate(args.root.as_deref(), &slugs, true) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("reference hydration failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "report": report.format_text(),
                "results": &report.results,
                "index_error": &report.index_error,
            }))
            .expect("serializable hydration report")
        );
    } else {
        println!("{}", report.format_text());
    }
    if report.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_subset_root_and_json_without_network() {
        let args = parse(
            [
                "--root",
                "/tmp/references",
                "--slug",
                "trickest-cve",
                "--json",
            ]
            .map(OsString::from),
        )
        .unwrap();
        assert_eq!(args.root, Some(PathBuf::from("/tmp/references")));
        assert_eq!(args.slugs, ["trickest-cve"]);
        assert!(args.json);
    }

    #[test]
    fn rejects_unknown_arguments_and_missing_values() {
        assert!(parse([OsString::from("--bad")]).is_err());
        assert!(parse([OsString::from("--slug")]).is_err());
        assert!(parse([OsString::from("--root")]).is_err());
    }
}
