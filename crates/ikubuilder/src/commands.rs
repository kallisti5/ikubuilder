//! Implementations of the CLI subcommands.

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, Context as _, Result};
use ikubuilder_core::build::{self, BuildOptions};
use ikubuilder_core::config::{AllowNetwork, Config};
use ikubuilder_core::package::PackageType;
use ikubuilder_core::platform::Platform;
use ikubuilder_core::policy::Policy;
use ikubuilder_core::port::PortOptions;
use ikubuilder_core::repository::Repository;
use ikubuilder_core::source::{self, SourceLayout};
use ikubuilder_core::util;

use crate::{
    AboutArgs, BuildArgs, DepsArgs, FilesArgs, LintArgs, ListArgs, PackagesArgs, PortArg,
    SearchArgs,
};

const HAIKUPORTS_URL: &str = "https://github.com/haikuports/haikuports";

/// Print a planner progress message and flush so it appears immediately.
fn progress(message: &str) {
    println!("  {}", message);
    let _ = std::io::stdout().flush();
}

struct Context {
    config: Config,
    repository: Repository,
    strict: bool,
    jobs: usize,
}

impl Context {
    fn load(
        config_path: Option<PathBuf>,
        ports_tree: Option<PathBuf>,
        jobs: Option<usize>,
        quiet: bool,
        strict: bool,
        create_source_packages: Option<bool>,
    ) -> Result<Self> {
        let mut config = Config::load(config_path.as_deref()).context("loading configuration")?;
        if let Some(tree) = ports_tree {
            config.tree_path = std::path::absolute(&tree)
                .with_context(|| format!("resolving ports tree {}", tree.display()))?;
        }
        if let Some(create) = create_source_packages {
            config.create_source_packages = create;
        }

        let platform = Platform::detect(&config, false)?;
        let jobs = jobs.unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(1)
        });
        let options = PortOptions { jobs, quiet };
        let repository =
            Repository::scan(config.clone(), platform, options).context("scanning ports tree")?;

        Ok(Context {
            config,
            repository,
            strict,
            jobs,
        })
    }
}

pub fn build(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    quiet: bool,
    strict: bool,
    args: BuildArgs,
) -> Result<()> {
    let create_source_packages = if args.source_packages {
        Some(true)
    } else if args.no_source_packages {
        Some(false)
    } else {
        None
    };

    let context = Context::load(
        config,
        ports_tree,
        jobs,
        quiet,
        strict,
        create_source_packages,
    )?;
    build::check_build_environment(&context.config)?;
    lint_targets(&context.repository, &args.ports).context("linting requested ports")?;

    let targets = resolve_targets(&context.repository, &args.ports)?;

    let build_dependencies = args.all_dependencies && !args.no_dependencies;
    let port_ids = if !build_dependencies {
        println!(
            "building {} requested port(s) only (use --all-dependencies to build missing dependencies)",
            targets.len()
        );
        targets
    } else {
        println!(
            "resolving build dependencies for {} port(s)...",
            targets.len()
        );
        let plan = context
            .repository
            .build_plan_with_progress(&targets, progress)
            .context("computing build plan")?;
        println!("build plan ({} port(s)):", plan.len());
        for (index, item) in plan.iter().enumerate() {
            if item.missing.is_empty() {
                println!("  {}. {} (ready)", index + 1, item.port_id);
            } else {
                println!(
                    "  {}. {} (after: {})",
                    index + 1,
                    item.port_id,
                    item.missing.join(", ")
                );
            }
        }
        plan.into_iter().map(|item| item.port_id).collect()
    };

    let total = port_ids.len();
    println!(
        "building {} port(s) with up to {} parallel job(s) for {}",
        total,
        context.jobs,
        context
            .config
            .target_architecture
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| { context.repository.platform.target_architecture.to_string() })
    );

    let use_sandbox = !args.no_chroot
        && context.repository.platform.is_haiku()
        && !context.config.is_cross_build_repository;
    let allow_network = context.config.allow_network_in_chroot == AllowNetwork::Yes;
    let base_options = BuildOptions {
        patch: !args.no_patch,
        build: !args.no_build,
        package: !args.no_package && !args.no_build,
        test: args.test,
        force: args.force,
        quiet,
        no_git_repo: args.no_git_repo,
        sandbox: use_sandbox,
        sandbox_packages: Vec::new(),
        allow_network,
    };

    for (index, id) in port_ids.into_iter().enumerate() {
        let entry = context
            .repository
            .entry(&id)
            .ok_or_else(|| anyhow::anyhow!("{} not found in tree", id))?;
        let mut port = context
            .repository
            .load_port(&entry.name, &entry.version, None)
            .with_context(|| format!("loading {}", id))?;

        let label = port.versioned_name();
        println!();
        println!("{}", "=".repeat(70));
        println!("[{}/{}] {}::{}", index + 1, total, port.category, label);
        println!("{}", "=".repeat(70));
        println!("recipe: {}", port.recipe_path.display());

        let mut build_options = base_options.clone();
        if build_options.sandbox {
            println!("[{}] resolving sandbox package set...", label);
            port.parse().with_context(|| format!("parsing {}", id))?;
            build_options.sandbox_packages = context
                .repository
                .activation_packages_with_progress(&port, build_options.test, &mut |message| {
                    progress(message)
                })
                .with_context(|| format!("resolving sandbox packages for {}", id))?;
        }

        let mut policy = Policy::new(context.strict);
        let outputs = build::build_port(&mut port, &build_options, &mut policy, |line| {
            println!("[{}] {}", label, line);
            let _ = std::io::stdout().flush();
        })
        .with_context(|| format!("building {}", id))?;

        policy.report();
        for output in outputs {
            println!("[{}] package: {}", label, output.display());
        }

        // Later ports in this run must see packages just built here when the
        // sandbox activation set is resolved.
        context.repository.invalidate_present_cache();
    }

    Ok(())
}

pub fn list(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: ListArgs,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    let entries = if args.packages {
        context
            .repository
            .search_packages(None, args.print_filenames)?
    } else {
        context.repository.search_ports(None)?
    };
    for entry in entries {
        println!("{}", entry);
    }
    Ok(())
}

pub fn search(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: SearchArgs,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    let entries = if args.packages {
        context
            .repository
            .search_packages(Some(&args.pattern), args.print_filenames)?
    } else {
        context.repository.search_ports(Some(&args.pattern))?
    };
    for entry in entries {
        println!("{}", entry);
    }
    Ok(())
}

pub fn about(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: AboutArgs,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    let id = resolve_target(&context.repository, &args.port)?;
    let entry = context.repository.entry(&id).unwrap();
    let mut port = context
        .repository
        .load_port(&entry.name, &entry.version, None)?;
    let recipe = port.parse()?;

    println!("{}", "*".repeat(80));
    println!("VERSION: {}", port.versioned_name());
    println!("REVISION: {}", recipe.revision);
    println!("HOMEPAGE: {}", recipe.base.homepage.join(" "));
    for package in &port.all_packages {
        println!("{}", "-".repeat(80));
        println!("PACKAGE: {}", package.versioned_name());
        println!("SUMMARY: {}", package.keys.summary);
        println!(
            "STATUS: {}",
            package.status_for(
                &port.effective_target_architecture,
                port.secondary_architecture.as_ref()
            )
        );
        println!("ARCHITECTURE: {}", package.architecture);
        if matches!(package.package_type, PackageType::Source) {
            continue;
        }
    }
    println!("{}", "*".repeat(80));
    Ok(())
}

pub fn deps(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: DepsArgs,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    let targets = vec![resolve_target(&context.repository, &args.port)?];
    println!("resolving build dependencies for {}...", args.port);
    let plan = context
        .repository
        .build_plan_with_progress(&targets, progress)?;
    println!("build plan ({} ports):", plan.len());
    for (index, item) in plan.iter().enumerate() {
        println!("{}. {}", index + 1, item.port_id);
        if !item.missing.is_empty() {
            println!("   missing: {}", item.missing.join(", "));
        }
        if !item.present.is_empty() {
            println!("   present: {}", item.present.join(", "));
        }
        for artifact in &item.produces {
            println!("   produces: {}", artifact.hpkg_name);
        }
    }
    Ok(())
}

pub fn lint(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: LintArgs,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    if let Some(port) = args.port {
        let checked = lint_targets(&context.repository, &[port])?;
        for id in checked {
            println!("{}: ok", id);
        }
        Ok(())
    } else {
        let failures = context
            .repository
            .lint_with_progress(&mut |message| progress(message));
        for (id, error) in &failures {
            eprintln!("{}: {}", id, error);
        }
        if failures.is_empty() {
            println!("all recipes are valid");
            Ok(())
        } else {
            bail!("{} recipe(s) failed validation", failures.len())
        }
    }
}

pub fn tree(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    println!("{}", context.config.tree_path.display());
    Ok(())
}

pub fn get(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    let tree = &context.config.tree_path;
    if !util::command_available("git") {
        bail!("git is required to update the ports tree");
    }
    if tree.join(".git").is_dir() {
        println!("updating {}", tree.display());
        let mut command = Command::new("git");
        command.arg("-C").arg(tree).args(["pull", "--ff-only"]);
        let output = util::run_capture(&mut command).map_err(|e| anyhow::anyhow!("{}", e))?;
        print!("{}", output.stdout);
        eprint!("{}", output.stderr);
    } else {
        println!("cloning {} into {}", HAIKUPORTS_URL, tree.display());
        if let Some(parent) = tree.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut command = Command::new("git");
        command
            .args(["clone", "--depth", "1", HAIKUPORTS_URL])
            .arg(tree);
        let output = util::run_capture(&mut command).map_err(|e| anyhow::anyhow!("{}", e))?;
        print!("{}", output.stdout);
        eprint!("{}", output.stderr);
    }
    Ok(())
}

pub fn clean(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: PortArg,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    let id = resolve_target(&context.repository, &args.port)?;
    let entry = context.repository.entry(&id).unwrap();
    let port = context
        .repository
        .load_port(&entry.name, &entry.version, None)?;
    if port.work_dir.exists() {
        println!("cleaning work directory of {}", port.versioned_name());
        port.clean_work_directory()?;
    } else {
        println!("no work directory for {}", port.versioned_name());
    }
    Ok(())
}

pub fn purge(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: PortArg,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    let id = resolve_target(&context.repository, &args.port)?;
    let entry = context.repository.entry(&id).unwrap();
    let mut port = context
        .repository
        .load_port(&entry.name, &entry.version, None)?;
    let recipe = port.parse()?.clone();
    println!("removing sources of {}", port.versioned_name());
    for spec in &recipe.sources {
        let layout = SourceLayout::for_port(&port, spec);
        source::clean(&port, &layout);
    }
    port.clean_work_directory()?;
    Ok(())
}

pub fn ports_for_files(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: FilesArgs,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    let files: Vec<PathBuf> = args
        .files
        .into_iter()
        .map(|file| {
            if file.is_absolute() {
                file
            } else {
                context.config.tree_path.join(file)
            }
        })
        .collect();
    for port in context.repository.ports_for_files(&files)? {
        println!("{}", port);
    }
    Ok(())
}

pub fn ports_for_packages(
    config: Option<PathBuf>,
    ports_tree: Option<PathBuf>,
    jobs: Option<usize>,
    args: PackagesArgs,
) -> Result<()> {
    let context = Context::load(config, ports_tree, jobs, true, false, None)?;
    for port in context.repository.ports_for_packages(&args.packages)? {
        println!("{}", port);
    }
    Ok(())
}

fn lint_port_id(repository: &Repository, id: &str) -> Result<()> {
    let entry = repository
        .entry(id)
        .ok_or_else(|| anyhow::anyhow!("{} not found in tree", id))?;
    repository
        .load_port(&entry.name, &entry.version, None)
        .map(|_| ())
        .with_context(|| format!("recipe validation failed for {}", id))
}

fn lint_targets(repository: &Repository, specs: &[String]) -> Result<Vec<String>> {
    let mut checked = Vec::new();
    for spec in specs {
        if repository.entry(spec).is_some() {
            lint_port_id(repository, spec)?;
            checked.push(spec.clone());
            continue;
        }

        let versions = repository.versions_for(spec);
        if !versions.is_empty() {
            if let Some(version) = repository.active_version(spec) {
                let id = format!("{}-{}", spec, version);
                lint_port_id(repository, &id)?;
                checked.push(id);
                continue;
            }

            let mut failures = Vec::new();
            for version in versions.iter().rev() {
                let id = format!("{}-{}", spec, version);
                match lint_port_id(repository, &id) {
                    Ok(()) => checked.push(id),
                    Err(error) => failures.push(format!("{:#}", error)),
                }
            }
            if !failures.is_empty() {
                bail!("{}", failures.join("\n"));
            }
            bail!("no buildable version of {}", spec);
        }

        if let Some((name, version)) = spec.rsplit_once('-') {
            if repository
                .versions_for(name)
                .iter()
                .any(|candidate| candidate == version)
            {
                lint_port_id(repository, spec)?;
                checked.push(spec.clone());
                continue;
            }
        }
        bail!("{} not found in tree", spec);
    }
    Ok(checked)
}

fn resolve_targets(repository: &Repository, specs: &[String]) -> Result<Vec<String>> {
    specs
        .iter()
        .map(|spec| resolve_target(repository, spec))
        .collect()
}

fn resolve_target(repository: &Repository, spec: &str) -> Result<String> {
    if repository.entry(spec).is_some() {
        return Ok(spec.to_string());
    }
    if !repository.versions_for(spec).is_empty() {
        let version = repository
            .active_version(spec)
            .ok_or_else(|| anyhow::anyhow!("no buildable version of {}", spec))?;
        return Ok(format!("{}-{}", spec, version));
    }
    if let Some((name, version)) = spec.rsplit_once('-') {
        if repository
            .versions_for(name)
            .iter()
            .any(|candidate| candidate == version)
        {
            return Ok(spec.to_string());
        }
    }
    bail!("{} not found in tree", spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_recipe(tree: &std::path::Path, name: &str, provides: &str) {
        let dir = tree.join("haiku-apps").join(name);
        std::fs::create_dir_all(&dir).expect("create port dir");
        let recipe = format!(
            r#"
SUMMARY="Example {name} package"
DESCRIPTION="Example {name} package description"
HOMEPAGE="https://example.com/{name}"
COPYRIGHT="2026 Test"
LICENSE="MIT"
REVISION="1"
ARCHITECTURES="all"
PROVIDES="
	{name} = 1.0
	{provides}
	"
SOURCE_URI="https://example.com/{name}-1.0.tar.gz"
CHECKSUM_SHA256="0000000000000000000000000000000000000000000000000000000000000000"
"#
        );
        std::fs::write(dir.join(format!("{name}-1.0.recipe")), recipe).expect("write recipe");
    }

    fn test_repository(tree: &std::path::Path) -> Repository {
        let config = Config::for_builder(
            tree.to_path_buf(),
            tree.join("work"),
            "Test <test@example.com>".to_string(),
            ikubuilder_core::architecture::Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        let platform = Platform::detect(&config, false).expect("detect platform");
        Repository::scan(config, platform, PortOptions::default()).expect("scan repository")
    }

    fn temp_tree() -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ikubuilder-commands-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp tree");
        dir
    }

    #[test]
    fn lint_targets_reports_recipe_errors_before_build() {
        let tree = temp_tree();
        write_test_recipe(&tree, "broken", "cmd:broken-tool");

        let repository = test_repository(&tree);
        let error = lint_targets(&repository, &["broken".to_string()])
            .expect_err("broken recipe should fail lint");
        let message = format!("{:#}", error);
        assert!(message.contains("dashes are not allowed"), "{message}");
        assert!(message.contains("cmd:broken-tool"), "{message}");

        let _ = std::fs::remove_dir_all(tree);
    }

    #[test]
    fn lint_targets_accepts_valid_recipe() {
        let tree = temp_tree();
        write_test_recipe(&tree, "good", "cmd:good_tool");

        let repository = test_repository(&tree);
        let checked = lint_targets(&repository, &["good".to_string()]).expect("valid recipe");
        assert_eq!(checked, vec!["good-1.0".to_string()]);

        let _ = std::fs::remove_dir_all(tree);
    }
}
