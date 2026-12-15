#[path = "server.rs"]
mod server;

use std::io::Read;

use decepticon_quantum_runtime::owned_api::{self, OwnedKeys, OwnedScope};
use quantum_agent_api::launch::{self, LaunchOptions, Setup};

fn run() -> Result<(), String> {
    if std::env::var("DECEPTICON_OWNED_BOOTSTRAP").as_deref() != Ok("1") {
        return Err("The owned desktop server requires a desktop bootstrap channel.".into());
    }
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if !args.iter().any(|arg| arg == "--port") {
        return Err("The owned desktop server requires an explicit port.".into());
    }
    let options = LaunchOptions::parse(args)?;
    if options.host != "127.0.0.1"
        || options
            .port
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .is_none()
    {
        return Err("The owned desktop server must bind a nonzero IPv4 loopback port.".into());
    }
    let scope = OwnedScope::new(
        std::env::var("DECEPTICON_ENGAGEMENT").map_err(|_| "The owned engagement is missing.")?,
        std::env::var("DECEPTICON_RUNTIME_WORKSPACE_PATH")
            .map_err(|_| "The owned workspace is missing.")?,
    )?;
    let mut master = [0_u8; 32];
    std::io::stdin()
        .read_exact(&mut master)
        .map_err(|_| "The desktop bootstrap channel is incomplete.")?;
    let keys = OwnedKeys::new(master);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|_| "Could not start the owned server runtime.")?;
    runtime.block_on(async move {
        let mut setup = Setup::default();
        server::configure(&mut setup)?;
        let mut config = launch::config_with(setup, &options).await?;
        let meta = config.meta.clone();
        let routes = owned_api::routes(meta, scope, keys.clone());
        config.http.app = Some(match config.http.app.take() {
            Some(existing) => existing.merge(routes),
            None => routes,
        });
        config.http.options.enable_custom_route_auth = true;
        config
            .http
            .options
            .logging_headers
            .excludes
            .push("x-decepticon-desktop-auth".into());
        config
            .http
            .options
            .configurable_headers
            .excludes
            .push("x-decepticon-desktop-auth".into());
        config.auth = Some(keys.auth());
        quantum_agent_api::serve(config, &format!("{}:{}", options.host, options.port))
            .await
            .map_err(|_| "The owned desktop server stopped unexpectedly.".into())
    })
}

fn main() {
    if let Err(message) = run() {
        eprintln!("{message}");
        std::process::exit(1);
    }
}
