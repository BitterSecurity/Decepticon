//! `decepticon-cli blue-engagement`.
//!
//! The configuration rules are part of the AutoBot package, which has no Rust
//! version. As in Python without that package, every action fails.

use std::io;

use super::argparse::{Argument, Kind, Parser};
use super::{Console, parse_or_return};

const NOT_INSTALLED: &str = "Blue engagement configuration requires the AutoBot package. Install it with: pip install decepticon[blue]  (or install autobot from the BitterSecurity/AutoBot repository)";

pub(super) static PARSER: Parser = Parser {
    prog: "blue-engagement",
    help: include_str!("help/blue-engagement.txt"),
    arguments: &[],
    commands: Some((
        "action",
        &[
            (
                "create",
                Parser {
                    prog: "blue-engagement create",
                    help: include_str!("help/blue-engagement-create.txt"),
                    arguments: &[
                        Argument::option("label", &["--label"]).required(true),
                        Argument::option("target", &["--target"]).required(true),
                        Argument::option("logs", &["--logs"]),
                        Argument::option("rules", &["--rules"]),
                        Argument::option("watch_interval", &["--watch-interval"]).kind(Kind::Float),
                        Argument::option("watch_batch", &["--watch-batch"]).kind(Kind::Int),
                        Argument::flag("dry_run", &["--dry-run"]),
                    ],
                    commands: None,
                },
            ),
            (
                "env",
                Parser {
                    prog: "blue-engagement env",
                    help: include_str!("help/blue-engagement-env.txt"),
                    arguments: &[Argument::positional("target_id").required(false)],
                    commands: None,
                },
            ),
        ],
    )),
};

pub(super) fn run(args: &[String], console: &mut Console<'_>) -> io::Result<u8> {
    parse_or_return!(console, &PARSER, args);
    writeln!(console.err, "RuntimeError: {NOT_INSTALLED}")?;
    Ok(1)
}
