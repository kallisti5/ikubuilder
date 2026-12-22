//! ikubuilder buildmaster — a long-running server that schedules mass builds.
//!
//! Instead of restarting haikuporter once per buildrun from a shell loop, the
//! buildmaster owns persistent state, exposes an HTTP API and dashboard, and
//! hands work to pull-based builders.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use ikubuilder_core::config::Config;
use ikubuilder_core::platform::Platform;
use ikubuilder_protocol::{EnqueueMode, EnqueueRequest};
use tokio::net::TcpListener;
use tokio::sync::RwLock;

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

    /// Additional target architectures to support (repeatable).
    #[arg(long = "architecture", value_name = "ARCH")]
    architectures: Vec<String>,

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

    /// Seconds without log output before a running job is marked stalled (0 disables).
    #[arg(long, default_value_t = 6 * 60 * 60)]
    stall_timeout: u64,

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

    let mut config = Config::load(args.config.as_deref())?;
    let initial_platform = Platform::detect(&config, true)?;
    let default_architecture = initial_platform
        .target_architecture
        .as_str()
        .to_ascii_lowercase();
    let configured_architectures =
        normalize_architectures(&default_architecture, &args.architectures)?;

    let store = std::sync::Arc::new(Store::open_with_architecture(
        &data_dir,
        Some(&default_architecture),
    )?);
    tracing::debug!("using state database {}", store.database_path().display());

    // The buildmaster owns its own package and repository directories.
    config.output_directory = data_dir;
    config.packages_path = store.repositories_dir.clone();
    config.repository_path = store.repository_dir.clone();

    let base_platform = Platform::detect(&config, true)?;

    let mut state = store.load()?;
    let (origin, head) = scheduler::git_tree_info(&config.tree_path);
    state.ports_tree_origin = origin;
    state.ports_tree_head = head;
    store.save(&state)?;

    let app_state = AppState {
        store: store.clone(),
        state: Arc::new(RwLock::new(state)),
        repositories: Arc::new(RwLock::new(BTreeMap::new())),
        base_config: config.clone(),
        base_platform,
        configured_architectures: configured_architectures.clone(),
        default_architecture: default_architecture.clone(),
        system_packages_root,
        token: token.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        max_attempts: args.max_attempts,
    };
    for architecture in app_state.known_architectures().await {
        app_state
            .store
            .ensure_architecture_repository(&architecture)?;
    }
    for architecture in &configured_architectures {
        app_state
            .ensure_repository(architecture)
            .await
            .map_err(|failure| anyhow::anyhow!(failure.message))?;
    }

    if args.everything_on_start {
        let request = EnqueueRequest {
            mode: EnqueueMode::Everything,
            ports: Vec::new(),
            architectures: Vec::new(),
            revision: None,
            force: false,
        };
        let response = api::enqueue_request(&app_state, request)
            .await
            .map_err(|failure| anyhow::anyhow!(failure.message))?;
        tracing::info!(
            "enqueued {} jobs ({} skipped)",
            response.jobs,
            response.skipped.len()
        );
    }

    let _ticker = api::spawn_lease_ticker(
        app_state.clone(),
        args.heartbeat_timeout,
        args.max_attempts,
        args.stall_timeout,
    );
    let _tree_ticker = api::spawn_tree_sync_ticker(app_state.clone(), args.sync_interval);

    let app = api::router(app_state.clone(), args.mcp);
    let listener = TcpListener::bind(&args.bind)
        .await
        .with_context(|| format!("binding {}", args.bind))?;
    tracing::info!(
        "buildmaster listening on http://{} (tree {}, architectures {}, sync every {}s, MCP {})",
        args.bind,
        config.tree_path.display(),
        configured_architectures.join(","),
        args.sync_interval,
        if args.mcp {
            "enabled at /mcp"
        } else {
            "disabled"
        }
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

fn normalize_architectures(default: &str, additional: &[String]) -> Result<Vec<String>> {
    let mut architectures = BTreeSet::new();
    for value in std::iter::once(default.to_string()).chain(additional.iter().cloned()) {
        let architecture = value.trim().to_ascii_lowercase();
        if architecture.is_empty() {
            continue;
        }
        if architecture.contains('/')
            || architecture.contains('\\')
            || architecture == "."
            || architecture == ".."
        {
            anyhow::bail!("invalid architecture '{}'", value);
        }
        architectures.insert(architecture);
    }
    Ok(architectures.into_iter().collect())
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
