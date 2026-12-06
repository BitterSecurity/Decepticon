use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use decepticon_sandbox_web::fetch_envelope::fetch_envelope;
use decepticon_sandbox_web::learning::{LearningStore, is_real_failure};
use decepticon_sandbox_web::planner::{DeviceClass, PriorityRoute};
use decepticon_sandbox_web::pooled_grid::{run_pooled_fetch_tiers, run_pooled_grid};
use decepticon_sandbox_web::reporting::FetchResult;
use decepticon_sandbox_web::safety::SafetyPolicy;
use decepticon_sandbox_web::scheduler::GridOptions;
use decepticon_sandbox_web::search_envelope::{SearchOptions, search_envelope};
use decepticon_sandbox_web::session_pool::SessionPool;
use decepticon_sandbox_web::waf_detector::ProfileCatalog;
use serde_json::{Map, Value, json};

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

fn workspace(cli_path: Option<PathBuf>) -> Option<PathBuf> {
    cli_path.or_else(|| std::env::var_os("DECEPTICON_WORKSPACE_PATH").map(PathBuf::from))
}

fn learning_store(workspace: Option<&Path>) -> Option<LearningStore> {
    if std::env::var("INSANE_LEARN")
        .is_ok_and(|value| matches!(value.as_str(), "0" | "false" | "no"))
    {
        return None;
    }
    let path = std::env::var_os("INSANE_LEARNED_PATH")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| workspace.map(|path| path.join(".scratch/web_learned.json")))?;
    let ttl_days = std::env::var("INSANE_LEARN_TTL_DAYS")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(30);
    let max_entries = std::env::var("INSANE_LEARN_MAX")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(500);
    Some(LearningStore::with_limits(path, ttl_days, max_entries))
}

fn device_name(device: DeviceClass) -> &'static str {
    if device == DeviceClass::Mobile {
        "mobile"
    } else {
        "desktop"
    }
}

fn saved_route(route: Map<String, Value>, catalog: &ProfileCatalog) -> Option<PriorityRoute> {
    let transform = route.get("transform")?.as_str()?;
    let impersonate = route.get("impersonate")?.as_str()?;
    let referer = route.get("referer")?.as_str()?;
    if !matches!(referer, "self_root" | "google_search" | "none") {
        return None;
    }
    if transform != "original"
        && !catalog.profiles().any(|(_, profile)| {
            profile
                .url_transform_order
                .iter()
                .any(|item| item == transform)
        })
    {
        return None;
    }
    if !catalog.profiles().any(|(_, profile)| {
        profile
            .tls_impersonate_candidates
            .iter()
            .flatten()
            .any(|item| item == impersonate)
    }) {
        return None;
    }
    Some(PriorityRoute {
        transform: transform.to_owned(),
        impersonate: impersonate.to_owned(),
        referer: referer.to_owned(),
    })
}

fn winning_route(result: &FetchResult) -> Option<Map<String, Value>> {
    result.trace.iter().rev().find_map(|attempt| {
        let impersonate = attempt.impersonate.as_ref()?;
        if !matches!(attempt.verdict.as_str(), "strong_ok" | "weak_ok")
            || !matches!(attempt.phase.as_str(), "probe" | "grid")
            || attempt.executor != "curl_cffi"
        {
            return None;
        }
        json!({
            "transform": attempt.url_transform,
            "impersonate": impersonate,
            "referer": attempt.referer,
            "phase": attempt.phase,
        })
        .as_object()
        .cloned()
    })
}

async fn fetch(
    pool: &SessionPool,
    policy: &SafetyPolicy<decepticon_sandbox_web::safety::SystemResolver>,
    catalog: &ProfileCatalog,
    learning: Option<&LearningStore>,
    request: FetchRequest<'_>,
) -> FetchResult {
    let device = device_name(request.device);
    let priority = learning
        .and_then(|store| store.lookup(request.url, device))
        .and_then(|route| saved_route(route, catalog));
    let selectors = request
        .selectors
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let options = GridOptions {
        device_class: request.device,
        impersonate_first: priority.as_ref().map(|route| route.impersonate.as_str()),
        referer_strategy: priority.as_ref().map(|route| route.referer.as_str()),
        priority: priority.as_ref(),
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
    let result = outcome.unwrap_or_else(|error| FetchResult {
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
    });
    if let Some(store) = learning {
        if result.ok {
            if let Some(route) = winning_route(&result) {
                store.record_success(request.url, device, route);
            }
        } else if priority.is_some() {
            store.record_failure(request.url, device, is_real_failure(&result.stop_reason));
        }
    }
    result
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
            let workspace = workspace(common.workspace);
            let learning = learning_store(workspace.as_deref());
            let result = fetch(
                &pool,
                &policy,
                &catalog,
                learning.as_ref(),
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
            let output = fetch_envelope(&result, workspace.as_deref(), hasher.finish());
            print_result(&output.envelope, output.exit_code);
        }
        Command::Search {
            query,
            provider,
            common,
        } => {
            let workspace = workspace(common.workspace);
            let learning = learning_store(workspace.as_deref());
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
                    learning.as_ref(),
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
