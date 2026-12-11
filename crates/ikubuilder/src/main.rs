//! ikubuilder command line interface.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

mod commands;

#[derive(Debug, Parser)]
#[command(name = "ikubuilder", version, about = "Build HaikuPorts recipes")]
struct Cli {
    /// Path to haikuports.conf (defaults to the standard search path).
    #[arg(long, global = true, env = "IKUBUILDER_CONFIG")]
    config: Option<PathBuf>,

    /// Override TREE_PATH from the configuration.
    #[arg(long, global = true)]
    ports_tree: Option<PathBuf>,

    /// Number of parallel build jobs.
    #[arg(short = 'j', long, global = true)]
    jobs: Option<usize>,

    /// Suppress build output.
    #[arg(short = 'q', long, global = true)]
    quiet: bool,

    /// Require strict packaging policy adherence.
    #[arg(short = 'S', long = "strict-policy", global = true)]
    strict_policy: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Build one or more ports.
    Build(BuildArgs),
    /// List available ports.
    List(ListArgs),
    /// Search for ports.
    Search(SearchArgs),
    /// Show information about a port.
    About(AboutArgs),
    /// Show the build dependency plan for a port.
    Deps(DepsArgs),
    /// Validate recipes.
    Lint(LintArgs),
    /// Print the location of the ports tree.
    Tree,
    /// Fetch or update the ports tree.
    Get,
    /// Remove a port's work directory.
    Clean(PortArg),
    /// Remove a port's work directory and downloaded sources.
    Purge(PortArg),
    /// List ports affected by the given files.
    PortsForFiles(FilesArgs),
    /// List ports producing the given packages.
    PortsForPackages(PackagesArgs),
}

#[derive(Debug, Args)]
struct BuildArgs {
    /// Ports to build (`name`, `name-version` or `name-version-revision`).
    #[arg(required = true)]
    ports: Vec<String>,

    /// Run recipe tests after building.
    #[arg(long)]
    test: bool,

    /// Do not apply patches.
    #[arg(long)]
    no_patch: bool,

    /// Do not build.
    #[arg(long)]
    no_build: bool,

    /// Do not create packages.
    #[arg(long)]
    no_package: bool,

    /// Force all stages to run again.
    #[arg(long)]
    force: bool,

    /// Do not create an implicit git repository for patches.
    #[arg(long)]
    no_git_repo: bool,

    /// Build without the Haiku chroot sandbox (debugging only).
    #[arg(short = 'C', long)]
    no_chroot: bool,

    /// Build missing dependencies before the requested ports.
    #[arg(long)]
    all_dependencies: bool,

    /// Explicitly build only the specified ports (the default).
    #[arg(long)]
    no_dependencies: bool,

    /// Create source packages.
    #[arg(long)]
    source_packages: bool,

    /// Do not create source packages.
    #[arg(long)]
    no_source_packages: bool,

    /// Answer yes to prompts (accepted for compatibility).
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(Debug, Args)]
struct ListArgs {
    /// List packages instead of ports.
    #[arg(long)]
    packages: bool,

    /// Print package filenames instead of names.
    #[arg(long)]
    print_filenames: bool,
}

#[derive(Debug, Args)]
struct SearchArgs {
    /// Regular expression to search for.
    pattern: String,

    /// Search package names instead of port names.
    #[arg(long)]
    packages: bool,

    /// Print package filenames instead of names.
    #[arg(long)]
    print_filenames: bool,
}

#[derive(Debug, Args)]
struct AboutArgs {
    port: String,
}

#[derive(Debug, Args)]
struct DepsArgs {
    port: String,
}

#[derive(Debug, Args)]
struct LintArgs {
    /// Limit validation to one port.
    port: Option<String>,
}

#[derive(Debug, Args)]
struct PortArg {
    port: String,
}

#[derive(Debug, Args)]
struct FilesArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
}

#[derive(Debug, Args)]
struct PackagesArgs {
    #[arg(required = true)]
    packages: Vec<String>,
}

fn main() {
    let cli = Cli::parse();
    if let Err(error) = run(cli) {
        eprintln!("ikubuilder: {:#}", error);
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Build(args) => commands::build(
            cli.config,
            cli.ports_tree,
            cli.jobs,
            cli.quiet,
            cli.strict_policy,
            args,
        ),
        Command::List(args) => commands::list(cli.config, cli.ports_tree, cli.jobs, args),
        Command::Search(args) => commands::search(cli.config, cli.ports_tree, cli.jobs, args),
        Command::About(args) => commands::about(cli.config, cli.ports_tree, cli.jobs, args),
        Command::Deps(args) => commands::deps(cli.config, cli.ports_tree, cli.jobs, args),
        Command::Lint(args) => commands::lint(cli.config, cli.ports_tree, cli.jobs, args),
        Command::Tree => commands::tree(cli.config, cli.ports_tree, cli.jobs),
        Command::Get => commands::get(cli.config, cli.ports_tree, cli.jobs),
        Command::Clean(args) => commands::clean(cli.config, cli.ports_tree, cli.jobs, args),
        Command::Purge(args) => commands::purge(cli.config, cli.ports_tree, cli.jobs, args),
        Command::PortsForFiles(args) => {
            commands::ports_for_files(cli.config, cli.ports_tree, cli.jobs, args)
        }
        Command::PortsForPackages(args) => {
            commands::ports_for_packages(cli.config, cli.ports_tree, cli.jobs, args)
        }
    }
}
