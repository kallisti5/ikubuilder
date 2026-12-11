//! ikubuilder builder — a pull-based agent for an ikubuilder buildmaster.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::Parser;

mod agent;
mod client;

#[derive(Debug, Parser)]
#[command(name = "ikubuilder-builder", version, about)]
struct Args {
    /// Buildmaster base URL.
    #[arg(
        long,
        default_value = "http://127.0.0.1:8080",
        env = "IKUBUILDER_SERVER"
    )]
    server: String,

    /// Unique builder name.
    #[arg(long, env = "IKUBUILDER_BUILDER_NAME")]
    name: String,

    /// Shared authentication token.
    #[arg(long, env = "IKUBUILDER_TOKEN")]
    token: Option<String>,

    /// File containing the shared authentication token.
    #[arg(long)]
    token_file: Option<PathBuf>,

    /// Path to the ports tree checkout.
    #[arg(long)]
    ports_tree: PathBuf,

    /// Directory for build work dirs and downloaded dependencies.
    #[arg(long, default_value = "builder-work")]
    build_dir: PathBuf,

    /// haikuports.conf to use. If omitted a builder configuration is derived
    /// from the ports tree.
    #[arg(long, env = "IKUBUILDER_CONFIG")]
    config: Option<PathBuf>,

    /// Directory containing well-known license files.
    #[arg(long)]
    licenses: Option<PathBuf>,

    /// Number of parallel build jobs (0 = number of CPUs).
    #[arg(long, default_value_t = 0)]
    jobs: usize,

    /// Claim at most one job and exit.
    #[arg(long)]
    once: bool,

    /// Seconds to wait between claim attempts.
    #[arg(long, default_value_t = 5)]
    poll_interval: u64,

    /// Labels advertised to the buildmaster (repeatable).
    #[arg(long = "label")]
    labels: Vec<String>,

    /// Build without the Haiku chroot sandbox (debugging only).
    #[arg(short = 'C', long)]
    no_chroot: bool,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let jobs = if args.jobs == 0 {
        std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1)
    } else {
        args.jobs
    };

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

    let config = agent::AgentConfig {
        server: args.server,
        name: args.name,
        token,
        ports_tree: args.ports_tree,
        build_dir: args.build_dir,
        haikuports_config: args.config,
        licenses_directory: args.licenses,
        jobs,
        once: args.once,
        poll_interval: Duration::from_secs(args.poll_interval),
        labels: args.labels,
        sandbox: !args.no_chroot,
    };

    agent::run(config)
}
