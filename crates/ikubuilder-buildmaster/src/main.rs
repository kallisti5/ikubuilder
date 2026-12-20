//! ikubuilder buildmaster — a long-running server that schedules mass builds.
//!
//! Instead of restarting haikuporter once per buildrun from a shell loop, the
//! buildmaster owns persistent state, exposes an HTTP API and dashboard, and
//! hands work to pull-based builders.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use ikubuilder_core::config::Config;
use ikubuilder_core::platform::Platform;
use ikubuilder_core::port::PortOptions;
use ikubuilder_core::repository::Repository;
use ikubuilder_core::util;
use ikubuilder_protocol::{EnqueueMode, EnqueueRequest};
use tokio::net::TcpListener;

mod api;
mod artifact;
mod mcp;
mod scheduler;
mod state;

use api::AppState;
use state::Store;

#[derive(Debug, Parser)]
#[command(name = "ikubuilder-buildmaster", version, about)]
struct Args {
    /// Path to haikuports.conf (defaults to the standard search path).
    #[arg(long, env = "IKUBUILDER_CONFIG")]
    config: Option<PathBuf>,

    /// Directory for persistent state, packages, logs and repositories.
    #[arg(long, default_value = "buildmaster-data")]
    data_dir: PathBuf,

    /// Address to bind the HTTP server to.
    #[arg(long, default_value = "127.0.0.1:8080")]
    bind: String,

    /// Optional shared token required by builders and enqueue requests.
    #[arg(long, env = "IKUBUILDER_TOKEN")]
    token: Option<String>,

    /// File containing the shared token.
    #[arg(long)]
    token_file: Option<PathBuf>,

    /// Directory containing the system packages used for dependency solving.
    #[arg(long)]
    system_packages_directory: Option<PathBuf>,

    /// Seconds without a heartbeat before a builder is considered lost.
    #[arg(long, default_value_t = 180)]
    heartbeat_timeout: u64,

    /// Number of attempts before a job is failed instead of requeued.
    #[arg(long, default_value_t = 3)]
    max_attempts: u32,

    /// Seconds between automatic git pulls and changed-port builds (0 disables).
    #[arg(long, default_value_t = 900)]
    sync_interval: u64,

    /// Expose the optional Model Context Protocol endpoint at /mcp.
    #[arg(long)]
    mcp: bool,

    /// Enqueue every active port immediately after startup.
    #[arg(long)]
    everything_on_start: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();

    if args.system_packages_directory.is_none() {
        tracing::warn!(
            "Warning: system-packages-directory is unspecified; only packages in the data directory will be treated as available"
        );
    }

    let token = match (&args.token, &args.token_file) {
        (Some(token), _) => Some(token.clone()),
        (None, Some(path)) => Some(
            std::fs::read_to_string(path)
                .with_context(|| format!("reading token file {}", path.display()))?
                .trim()
                .to_string(),
        ),
        (None, None) => None,
    };

    let data_dir = std::path::absolute(&args.data_dir)
        .with_context(|| format!("resolving data directory {}", args.data_dir.display()))?;
    let system_packages_root = args
        .system_packages_directory
        .as_ref()
        .map(|path| {
            std::path::absolute(path)
                .with_context(|| format!("resolving system packages directory {}", path.display()))
        })
        .transpose()?;
    let store = std::sync::Arc::new(Store::open(&data_dir)?);
    tracing::debug!("using state database {}", store.database_path().display());

    let mut config = Config::load(args.config.as_deref())?;
    // The buildmaster owns its own package and repository directories.
    config.output_directory = data_dir;
    config.packages_path = store.packages_dir.clone();
    config.repository_path = store.repository_dir.clone();

    let platform = Platform::detect(&config, true)?;
    let system_packages_directory = system_packages_root
        .as_ref()
        .map(|root| root.join(platform.target_architecture.as_str()));
    let platform = platform.with_system_packages_directory(system_packages_directory);
    let repository = std::sync::Arc::new(Repository::scan(
        config,
        platform,
        PortOptions {
            jobs: 1,
            quiet: true,
        },
    )?);

    let mut state = store.load()?;
    let (origin, head) = scheduler::git_tree_info(&repository.config.tree_path);
    state.ports_tree_origin = origin;
    state.ports_tree_head = head;
    state.available.extend(store.scan_available());
    store.save(&state)?;

    if args.everything_on_start {
        enqueue_everything(&repository, &store, &mut state)?;
    }

    let app_state = AppState {
        store: store.clone(),
        state: std::sync::Arc::new(tokio::sync::RwLock::new(state)),
        repository: std::sync::Arc::new(tokio::sync::RwLock::new(repository.clone())),
        system_packages_root,
        token: token.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        max_attempts: args.max_attempts,
    };
    let _ticker =
        api::spawn_lease_ticker(app_state.clone(), args.heartbeat_timeout, args.max_attempts);
    let _tree_ticker = api::spawn_tree_sync_ticker(app_state.clone(), args.sync_interval);

    let app = api::router(app_state.clone(), args.mcp);
    let listener = TcpListener::bind(&args.bind)
        .await
        .with_context(|| format!("binding {}", args.bind))?;
    tracing::info!(
        "buildmaster listening on http://{} (tree {}, sync every {}s, MCP {})",
        args.bind,
        repository.config.tree_path.display(),
        args.sync_interval,
        if args.mcp { "enabled at /mcp" } else { "disabled" }
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("running HTTP server")?;

    let state = app_state.state.read().await;
    store.save(&state)?;
    tracing::info!("buildmaster stopped");
    Ok(())
}

fn enqueue_everything(
    repository: &Repository,
    store: &Store,
    state: &mut state::State,
) -> Result<()> {
    let targets: Vec<String> = repository
        .active_ports()
        .context("loading active ports")?
        .into_iter()
        .map(|port| port.name)
        .collect();
    if targets.is_empty() {
        tracing::warn!("no active ports found; nothing to enqueue");
        return Ok(());
    }
    tracing::info!("planning {} ports", targets.len());
    let plan = repository
        .build_plan(&targets)
        .context("computing build plan")?;
    let request = EnqueueRequest {
        mode: EnqueueMode::Everything,
        ports: Vec::new(),
        revision: None,
        force: false,
    };
    let response =
        scheduler::apply_plan(state, store, plan, &request, repository, util::now_secs())
            .context("enqueuing build plan")?;
    tracing::info!(
        "enqueued {} jobs ({} skipped)",
        response.jobs,
        response.skipped.len()
    );
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("installing ctrl-c handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("installing SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
