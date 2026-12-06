use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use decepticon_sandbox_web::fetch_envelope::fetch_envelope;
use decepticon_sandbox_web::planner::DeviceClass;
use decepticon_sandbox_web::pooled_grid::{run_pooled_fetch_tiers, run_pooled_grid};
use decepticon_sandbox_web::reporting::FetchResult;
use decepticon_sandbox_web::safety::SafetyPolicy;
use decepticon_sandbox_web::scheduler::GridOptions;
use decepticon_sandbox_web::search_envelope::{SearchOptions, search_envelope};
use decepticon_sandbox_web::session_pool::SessionPool;
use decepticon_sandbox_web::waf_detector::ProfileCatalog;
use serde_json::Value;

#[derive(Parser)]
#[command(
    name = "decepticon-sandbox-web",
    about = "Guarded public web fetch and search"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Fetch {
        url: String,
        #[arg(long = "selector")]
        selectors: Vec<String>,
        #[arg(long, value_enum, default_value_t = Device::Auto)]
        device: Device,
        #[command(flatten)]
        common: Common,
    },
    Search {
        query: String,
        #[arg(long, default_value = "duckduckgo")]
        provider: String,
        #[command(flatten)]
        common: Common,
    },
}

#[derive(Args)]
struct Common {
    #[arg(long)]
    workspace: Option<PathBuf>,
    #[arg(long, default_value_t = 25, value_parser = clap::value_parser!(u16).range(1..=300))]
    timeout: u16,
    #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u16).range(1..=1000))]
    max_attempts: u16,
    #[arg(long = "no-playwright")]
    _no_playwright: bool,
    #[arg(long)]
    no_phase0: bool,
    #[arg(long = "json")]
    _json: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Device {
    Auto,
    Desktop,
    Mobile,
}

impl From<Device> for DeviceClass {
    fn from(value: Device) -> Self {
        match value {
            Device::Auto => Self::Auto,
            Device::Desktop => Self::Desktop,
            Device::Mobile => Self::Mobile,
        }
    }
}

struct FetchRequest<'a> {
    url: &'a str,
    timeout: Duration,
    max_attempts: usize,
    device: DeviceClass,
    selectors: &'a [String],
    phase0: bool,
}

async fn fetch(
    pool: &SessionPool,
    policy: &SafetyPolicy<decepticon_sandbox_web::safety::SystemResolver>,
    catalog: &ProfileCatalog,
    request: FetchRequest<'_>,
) -> FetchResult {
    let selectors = request
        .selectors
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let options = GridOptions {
        device_class: request.device,
        success_selectors: &selectors,
        timeout: request.timeout,
        max_attempts: Some(request.max_attempts),
        ..GridOptions::default()
    };
    let outcome = if request.phase0 {
        run_pooled_fetch_tiers(pool, policy, catalog, request.url, &options, None, 10)
            .await
            .map(|outcome| outcome.result())
    } else {
        run_pooled_grid(pool, policy, catalog, request.url, &options, None, 10)
            .await
            .map(|outcome| outcome.result())
    };
    outcome.unwrap_or_else(|error| FetchResult {
        ok: false,
        content: String::new(),
        final_url: request.url.to_owned(),
        verdict: "error".to_owned(),
        profile_used: None,
        trace: Vec::new(),
        summary: error.to_string(),
        planned_attempts: 0,
        executed_attempts: 0,
        grid_exhausted: false,
        stop_reason: "invalid_url".to_owned(),
        untried_routes: Vec::new(),
        needs_agent_browser: false,
    })
}

fn print_result(envelope: &Value, exit_code: i32) -> ! {
    println!("{envelope}");
    std::process::exit(exit_code);
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if std::env::var("DECEPTICON_MANAGED_SESSION").is_ok_and(|value| value == "1")
        && !std::env::var("DECEPTICON_OPEN_WEB_SESSION").is_ok_and(|value| value == "1")
    {
        eprintln!("sandbox web CLI requires a public-web session in a managed sandbox");
        std::process::exit(2);
    }
    let pool = SessionPool::from_environment();
    let policy = SafetyPolicy::from_environment();
    let catalog = ProfileCatalog::bundled();
    match cli.command {
        Command::Fetch {
            url,
            selectors,
            device,
            common,
        } => {
            let result = fetch(
                &pool,
                &policy,
                &catalog,
                FetchRequest {
                    url: &url,
                    timeout: Duration::from_secs(common.timeout.into()),
                    max_attempts: common.max_attempts.into(),
                    device: device.into(),
                    selectors: &selectors,
                    phase0: !common.no_phase0,
                },
            )
            .await;
            let mut hasher = DefaultHasher::new();
            url.hash(&mut hasher);
            let workspace = common
                .workspace
                .or_else(|| std::env::var_os("DECEPTICON_WORKSPACE_PATH").map(PathBuf::from));
            let output = fetch_envelope(&result, workspace.as_deref(), hasher.finish());
            print_result(&output.envelope, output.exit_code);
        }
        Command::Search {
            query,
            provider,
            common,
        } => {
            let options = SearchOptions {
                timeout: common.timeout.into(),
                max_attempts: common.max_attempts.into(),
                enable_playwright: false,
            };
            let output = search_envelope(&provider, &query, options, |request| async move {
                fetch(
                    &pool,
                    &policy,
                    &catalog,
                    FetchRequest {
                        url: &request.url,
                        timeout: Duration::from_secs(common.timeout.into()),
                        max_attempts: common.max_attempts.into(),
                        device: request.device_class,
                        selectors: &[],
                        phase0: false,
                    },
                )
                .await
            })
            .await;
            print_result(&output.envelope, output.exit_code);
        }
    }
}
