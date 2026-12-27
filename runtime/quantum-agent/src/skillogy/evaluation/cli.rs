//! Command line of the retrieval evaluation.

use std::io;

use quantum_agent_harness::prelude::Fail;

use super::{EvaluationSuite, evaluate_suite, validate_dataset_paths};
use crate::cli::Console;
use crate::cli::argparse::{Argument, Parsed, Parser};
use crate::python_file::{python_path, read_text};
use crate::python_object::error_line;
use crate::skillogy::SkillogyClient;

const DEFAULT_URL: &str = "http://localhost:9100";

static PARSER: Parser = Parser {
    prog: "skillogy_evaluation",
    help: include_str!("help.txt"),
    arguments: &[
        Argument::positional("dataset"),
        Argument::option("skills_root", &["--skills-root"]).required(true),
        Argument::option("source_revision", &["--source-revision"]).required(true),
        Argument::option("url", &["--url"]),
        Argument::option("api_key", &["--api-key"]),
        Argument::flag("check_dataset", &["--check-dataset"]),
    ],
    commands: None,
};

/// Runs one command line and gives its exit code.
pub async fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    let args = match console.parse(&PARSER, args)? {
        Ok(args) => args,
        Err(code) => return Ok(code),
    };
    match evaluate(&args, console).await {
        Ok(output) => {
            writeln!(console.out, "{output}")?;
            Ok(0)
        }
        Err(error) => {
            writeln!(console.err, "{}", error_line(&error))?;
            Ok(1)
        }
    }
}

async fn evaluate(args: &Parsed, console: &Console<'_>) -> Result<String, Fail> {
    let given = |name: &str| args.get(name).unwrap_or_default();
    let suite = EvaluationSuite::from_json(&read_text(&python_path(given("dataset")))?)?;
    validate_dataset_paths(&suite, &python_path(given("skills_root")))?;
    if args.is_set("check_dataset") {
        let count = suite.cases.len();
        return Ok(format!(r#"{{"version": 1, "case_count": {count}}}"#));
    }
    let variable = |name: &str| console.env.get(name).map(String::as_str);
    let url = args.get("url").or(variable("DECEPTICON_SKILLOGY_URL"));
    let api_key = args.get("api_key").or(variable("SKILLOGY_API_KEY"));
    let client = SkillogyClient::new(url.unwrap_or(DEFAULT_URL), api_key.map(str::to_owned))?;
    let report = evaluate_suite(&client, &suite, given("source_revision")).await?;
    Ok(report.to_json())
}
