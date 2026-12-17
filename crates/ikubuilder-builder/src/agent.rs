//! The pull-based builder agent.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use ikubuilder_core::architecture::Arch;
use ikubuilder_core::build::{self, BuildOptions};
use ikubuilder_core::config::{AllowNetwork, Config};
use ikubuilder_core::platform::Platform;
use ikubuilder_core::policy::Policy;
use ikubuilder_core::port::PortOptions;
use ikubuilder_core::repository::Repository;
use ikubuilder_protocol::{
    ArtifactMeta, BuildJob, BuilderRegistration, ClaimRequest, ClaimResponse, Heartbeat,
    HeartbeatResponse, JobCompletion, LogChunk, SystemPackagesResponse,
};
use uuid::Uuid;

use crate::client::Client;

/// Everything the agent needs to know.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub server: String,
    pub name: String,
    pub token: Option<String>,
    pub ports_tree: PathBuf,
    pub build_dir: PathBuf,
    pub haikuports_config: Option<PathBuf>,
    pub licenses_directory: Option<PathBuf>,
    pub jobs: usize,
    pub once: bool,
    pub poll_interval: Duration,
    pub labels: Vec<String>,
    pub sandbox: bool,
}

/// Run the agent loop.
pub fn run(args: AgentConfig) -> Result<()> {
    let (config, platform) = load_config(&args)?;
    if !config.tree_path.is_dir() {
        bail!("ports tree {} does not exist", config.tree_path.display());
    }
    if !config.tree_path.join(".git").exists() {
        tracing::warn!(
            "ports tree {} is not a git checkout; the agent will not sync revisions",
            config.tree_path.display()
        );
    }
    fs::create_dir_all(&config.packages_path)
        .with_context(|| format!("creating {}", config.packages_path.display()))?;

    let client = Client::new(args.server.clone(), args.token.clone());

    let registration = BuilderRegistration {
        name: args.name.clone(),
        hostname: hostname(),
        architecture: platform.architecture.to_string(),
        target_architecture: platform.target_architecture.to_string(),
        secondary_architectures: platform
            .secondary_target_architectures
            .iter()
            .map(ToString::to_string)
            .collect(),
        capacity: 1,
        labels: args.labels.clone(),
        token: args.token.clone(),
    };

    let info = client
        .post_json::<_, ikubuilder_protocol::BuilderInfo>(
            "/api/v1/builders/register",
            &registration,
        )
        .context("registering with buildmaster")?;
    tracing::info!(
        "registered as {} ({}, generation {}) with {}",
        info.name,
        info.id,
        info.generation,
        args.server
    );

    let heartbeat = HeartbeatMonitor::start(
        client.clone(),
        info.id,
        info.generation,
        Duration::from_secs(20),
    );

    loop {
        if heartbeat.is_cancelled() {
            tracing::warn!("buildmaster requested cancellation; stopping");
            break;
        }

        let claim = client.post_json::<_, ClaimResponse>(
            "/api/v1/jobs/claim",
            &ClaimRequest {
                builder_id: info.id,
                labels: args.labels.clone(),
                builder_generation: info.generation,
            },
        );
        let job = match claim {
            Ok(response) => response.job,
            Err(error) => {
                tracing::error!("claiming a job failed: {:#}", error);
                std::thread::sleep(args.poll_interval);
                continue;
            }
        };

        let Some(job) = job else {
            if args.once {
                break;
            }
            std::thread::sleep(args.poll_interval);
            continue;
        };

        tracing::info!(
            "claimed {} ({})",
            job.spec.port_id,
            job.spec.target_architecture
        );
        heartbeat.set_job(Some(job.id));
        if let Err(error) = execute_job(
            &client,
            &job,
            &config,
            &platform,
            &args,
            info.id,
            info.generation,
        ) {
            tracing::error!("job {} failed to run: {:#}", job.spec.port_id, error);
        }
        heartbeat.set_job(None);

        if args.once {
            break;
        }
    }

    Ok(())
}

fn load_config(args: &AgentConfig) -> Result<(Config, Platform)> {
    let ports_tree = std::path::absolute(&args.ports_tree)
        .with_context(|| format!("resolving ports tree {}", args.ports_tree.display()))?;
    let build_dir = std::path::absolute(&args.build_dir)
        .with_context(|| format!("resolving build directory {}", args.build_dir.display()))?;
    match &args.haikuports_config {
        Some(path) => {
            let mut config = Config::load(Some(path))?;
            config.tree_path = ports_tree;
            config.output_directory = build_dir.clone();
            config.packages_path = build_dir.join("packages");
            config.repository_path = build_dir.join("repository");
            if let Some(licenses) = &args.licenses_directory {
                config.licenses_directory = Some(licenses.clone());
            }
            let platform = Platform::detect(&config, false)?;
            Ok((config, platform))
        }
        None => {
            let platform = Platform::detect_local();
            let packager = format!(
                "Builder {} <builder-{}@haikuports.local>",
                args.name,
                sanitize_name(&args.name)
            );
            let licenses = args.licenses_directory.clone().or_else(|| {
                Some(PathBuf::from("/boot/system/data/licenses")).filter(|p| p.is_dir())
            });
            let config = Config::for_builder(
                ports_tree,
                build_dir,
                packager,
                platform.target_architecture.clone(),
                platform.secondary_target_architectures.clone(),
                licenses,
            )?;
            Ok((config, platform))
        }
    }
}

fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn hostname() -> String {
    if let Ok(name) = fs::read_to_string("/etc/hostname") {
        let name = name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    Command::new("uname")
        .arg("-n")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn execute_job(
    client: &Client,
    job: &BuildJob,
    config: &Config,
    platform: &Platform,
    args: &AgentConfig,
    builder_id: Uuid,
    builder_generation: u64,
) -> Result<()> {
    let mut log = LogForwarder::new(client.clone(), job.id);
    log.push(&format!(
        "ikubuilder builder {} building {} for {}",
        args.name, job.spec.port_id, job.spec.target_architecture
    ));

    let started = std::time::Instant::now();
    let result = run_build(client, job, config, platform, args, &mut log);

    match result {
        Ok(outputs) => {
            log.push("build succeeded; uploading packages");
            let artifacts = match upload_artifacts(
                client,
                job,
                &outputs,
                builder_id,
                builder_generation,
                &mut log,
            ) {
                Ok(artifacts) => artifacts,
                Err(error) => {
                    log.push(&format!("upload failed: {:#}", error));
                    log.flush();
                    complete_job(
                        client,
                        job,
                        builder_id,
                        builder_generation,
                        false,
                        Some(format!("upload failed: {:#}", error)),
                        Vec::new(),
                        started.elapsed().as_secs(),
                    )?;
                    return Ok(());
                }
            };
            log.flush();
            complete_job(
                client,
                job,
                builder_id,
                builder_generation,
                true,
                None,
                artifacts,
                started.elapsed().as_secs(),
            )?;
            tracing::info!("build succeeded: {}", job.spec.port_id);
        }
        Err(error) => {
            log.push(&format!("build failed: {:#}", error));
            log.flush();
            complete_job(
                client,
                job,
                builder_id,
                builder_generation,
                false,
                Some(format!("{:#}", error)),
                Vec::new(),
                started.elapsed().as_secs(),
            )?;
            tracing::error!("build failed: {}: {:#}", job.spec.port_id, error);
        }
    }
    Ok(())
}

fn run_build(
    client: &Client,
    job: &BuildJob,
    config: &Config,
    platform: &Platform,
    args: &AgentConfig,
    log: &mut LogForwarder,
) -> Result<Vec<PathBuf>> {
    sync_ports_tree(&config.tree_path, job.spec.tree_revision.as_deref(), log)?;
    let mut platform = platform.clone();
    if let Some(system_directory) =
        sync_system_packages(client, config, &job.spec.target_architecture, log)?
    {
        platform.system_packages_directory = Some(system_directory);
    }
    download_dependencies(client, job, config, &platform, log)?;

    // Produce exactly the package set the buildmaster planned for this job.
    // In particular, source packages are optional in a local config, but the
    // job specification decides whether the buildmaster expects one.
    let mut config = config.clone();
    configure_source_packages(&mut config, job);

    let repository = Repository::scan(
        config.clone(),
        platform.clone(),
        PortOptions {
            jobs: args.jobs,
            quiet: false,
        },
    )
    .context("scanning ports tree")?;

    let secondary = job.spec.secondary_architecture.as_deref().map(Arch::new);
    let mut port = repository
        .load_port(&job.spec.port_name, &job.spec.version, secondary)
        .with_context(|| format!("loading port {}", job.spec.port_id))?;

    let sandbox = args.sandbox && platform.is_haiku() && !config.is_cross_build_repository;
    let sandbox_packages = if sandbox {
        log.push("resolving sandbox package set...");
        port.parse()
            .with_context(|| format!("parsing {}", job.spec.port_id))?;
        repository
            .activation_packages_with_progress(&port, false, &mut |message| log.push(message))
            .with_context(|| format!("resolving sandbox packages for {}", job.spec.port_id))?
    } else {
        Vec::new()
    };

    let mut policy = Policy::new(false);
    let options = BuildOptions {
        sandbox,
        sandbox_packages,
        allow_network: config.allow_network_in_chroot == AllowNetwork::Yes,
        ..BuildOptions::default()
    };
    let outputs = build::build_port(&mut port, &options, &mut policy, |line| log.push(line))?;
    Ok(outputs)
}

fn configure_source_packages(config: &mut Config, job: &BuildJob) {
    config.create_source_packages = job
        .spec
        .artifacts
        .iter()
        .any(|artifact| artifact.extension == "source" || artifact.architecture == "source");
}

fn sync_ports_tree(tree: &Path, revision: Option<&str>, log: &mut LogForwarder) -> Result<()> {
    if !tree.join(".git").exists() {
        return Ok(());
    }
    if let Some(revision) = revision {
        if !revision.is_empty() && !revision.starts_with('<') {
            log.push(&format!("syncing ports tree to {}", revision));
            let _ = Command::new("git")
                .args(["fetch", "--all", "--tags"])
                .current_dir(tree)
                .output();
            let output = Command::new("git")
                .args(["checkout", revision])
                .current_dir(tree)
                .output()
                .context("running git checkout")?;
            if !output.status.success() {
                bail!(
                    "unable to checkout {}: {}",
                    revision,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
    }
    Ok(())
}

fn sync_system_packages(
    client: &Client,
    config: &Config,
    architecture: &str,
    log: &mut LogForwarder,
) -> Result<Option<PathBuf>> {
    if architecture.is_empty()
        || architecture.contains('/')
        || architecture.contains('\\')
        || architecture == "."
        || architecture == ".."
    {
        bail!("invalid target architecture '{}'", architecture);
    }
    let response: SystemPackagesResponse = client
        .get_json(&format!(
            "/api/v1/system-packages?architecture={}",
            architecture
        ))
        .context("listing buildmaster system packages")?;
    if response.packages.is_empty() {
        log.push(&format!(
            "buildmaster has no base system packages for {}; using local system packages",
            architecture
        ));
        return Ok(None);
    }

    let directory = config
        .output_directory
        .join("system-packages")
        .join(architecture);
    fs::create_dir_all(&directory).with_context(|| format!("creating {}", directory.display()))?;

    let mut wanted = std::collections::BTreeSet::new();
    for name in &response.packages {
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name == "."
            || name == ".."
        {
            bail!("invalid system package name '{}' from buildmaster", name);
        }
        wanted.insert(name.clone());
    }
    for entry in
        fs::read_dir(&directory).with_context(|| format!("reading {}", directory.display()))?
    {
        let entry = entry.with_context(|| format!("reading {}", directory.display()))?;
        if !entry.path().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !wanted.contains(&name) {
            let _ = fs::remove_file(entry.path());
        }
    }

    let mut downloaded = 0usize;
    let mut cached = 0usize;
    for name in &response.packages {
        let target = directory.join(name);
        if target.is_file() {
            cached += 1;
            continue;
        }
        log.push(&format!("system package: downloading {}", name));
        client
            .download_to(
                &format!(
                    "/api/v1/packages/{}?architecture={}",
                    name, architecture
                ),
                &target,
            )
            .with_context(|| format!("downloading system package {}", name))?;
        downloaded += 1;
    }
    log.push(&format!(
        "system packages synchronized ({} total, {} fetched, {} cached)",
        response.packages.len(),
        downloaded,
        cached
    ));
    Ok(Some(directory))
}

fn download_dependencies(
    client: &Client,
    job: &BuildJob,
    config: &Config,
    platform: &Platform,
    log: &mut LogForwarder,
) -> Result<()> {
    let total = job.spec.dependencies.len();
    if total == 0 {
        log.push("job has no dependency packages");
        return Ok(());
    }

    log.push(&format!("job has {} dependency package(s)", total));
    let mut downloaded = 0usize;
    let mut cached = 0usize;
    for (index, dependency) in job.spec.dependencies.iter().enumerate() {
        let target = config.packages_path.join(&dependency.hpkg_name);
        if target.is_file() {
            cached += 1;
            log.push(&format!(
                "dependency {}/{} already present: {}",
                index + 1,
                total,
                dependency.hpkg_name
            ));
            continue;
        }
        if let Ok(system_directory) = platform.find_directory("B_SYSTEM_PACKAGES_DIRECTORY") {
            if system_directory.join(&dependency.hpkg_name).is_file() {
                cached += 1;
                log.push(&format!(
                    "dependency {}/{} using system package: {}",
                    index + 1,
                    total,
                    dependency.hpkg_name
                ));
                continue;
            }
        }
        log.push(&format!(
            "dependency {}/{}: downloading {}",
            index + 1,
            total,
            dependency.hpkg_name
        ));
        client
            .download_to(
                &format!(
                    "/api/v1/packages/{}?architecture={}",
                    dependency.hpkg_name, job.spec.target_architecture
                ),
                &target,
            )
            .with_context(|| format!("downloading {}", dependency.hpkg_name))?;
        downloaded += 1;
    }
    log.push(&format!(
        "dependency download complete ({} fetched, {} cached)",
        downloaded, cached
    ));
    Ok(())
}

fn upload_artifacts(
    client: &Client,
    job: &BuildJob,
    outputs: &[PathBuf],
    builder_id: Uuid,
    builder_generation: u64,
    log: &mut LogForwarder,
) -> Result<Vec<ArtifactMeta>> {
    let mut metas = Vec::new();
    for path in outputs {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .context("package path has no filename")?;
        log.push(&format!("uploading {}", name));
        let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let meta: ArtifactMeta = client.put_bytes(
            &format!(
                "/api/v1/jobs/{}/artifacts/{}?builder_id={}&builder_generation={}&attempt={}",
                job.id, name, builder_id, builder_generation, job.attempts
            ),
            &bytes,
        )?;
        metas.push(meta);
    }
    Ok(metas)
}

#[allow(clippy::too_many_arguments)]
fn complete_job(
    client: &Client,
    job: &BuildJob,
    builder_id: Uuid,
    builder_generation: u64,
    success: bool,
    error: Option<String>,
    artifacts: Vec<ArtifactMeta>,
    duration_secs: u64,
) -> Result<()> {
    let completion = JobCompletion {
        builder_id,
        success,
        error,
        artifacts,
        duration_secs,
        builder_generation,
        attempt: job.attempts,
    };
    const ATTEMPTS: u32 = 5;
    let mut attempt = 1;
    loop {
        match client.post_json_ok(&format!("/api/v1/jobs/{}/complete", job.id), &completion) {
            Ok(()) => return Ok(()),
            Err(error) if attempt >= ATTEMPTS => {
                return Err(error).with_context(|| format!("completing job {}", job.id));
            }
            Err(error) => {
                tracing::warn!(
                    "completing job {} failed (attempt {}/{}): {:#}",
                    job.id,
                    attempt,
                    ATTEMPTS,
                    error
                );
                std::thread::sleep(Duration::from_secs(1 << (attempt - 1)));
                attempt += 1;
            }
        }
    }
}

/// Forwards build output to the server in batches.
struct LogForwarder {
    client: Client,
    job_id: Uuid,
    sequence: u64,
    buffer: Vec<String>,
    last_flush: std::time::Instant,
}

impl LogForwarder {
    fn new(client: Client, job_id: Uuid) -> Self {
        LogForwarder {
            client,
            job_id,
            sequence: 0,
            buffer: Vec::new(),
            last_flush: std::time::Instant::now(),
        }
    }

    fn push(&mut self, line: &str) {
        tracing::info!("{}", line);
        self.buffer.push(line.to_string());
        if self.buffer.len() >= 20 || self.last_flush.elapsed() >= Duration::from_secs(2) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let lines = std::mem::take(&mut self.buffer);
        let chunk = LogChunk {
            sequence: self.sequence,
            lines,
        };
        self.sequence += 1;
        if let Err(error) = self
            .client
            .post_json_ok(&format!("/api/v1/jobs/{}/log", self.job_id), &chunk)
        {
            tracing::warn!("failed to forward build log: {:#}", error);
        }
        self.last_flush = std::time::Instant::now();
    }
}

/// Background heartbeat thread.
struct HeartbeatMonitor {
    stop: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    current_job: Arc<Mutex<Option<Uuid>>>,
}

impl HeartbeatMonitor {
    fn start(client: Client, builder_id: Uuid, builder_generation: u64, interval: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let current_job = Arc::new(Mutex::new(None));

        let thread_stop = stop.clone();
        let thread_cancelled = cancelled.clone();
        let thread_job = current_job.clone();
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                std::thread::sleep(interval);
                if thread_stop.load(Ordering::Relaxed) {
                    break;
                }
                let job = *thread_job.lock().unwrap();
                let heartbeat = Heartbeat {
                    builder_id,
                    builder_generation,
                    current_job: job,
                };
                match client.post_json::<_, HeartbeatResponse>(
                    &format!("/api/v1/builders/{}/heartbeat", builder_id),
                    &heartbeat,
                ) {
                    Ok(response) => {
                        if response.cancel {
                            thread_cancelled.store(true, Ordering::Relaxed);
                        }
                    }
                    Err(error) => {
                        tracing::warn!("heartbeat failed: {:#}", error);
                    }
                }
            }
        });

        HeartbeatMonitor {
            stop,
            cancelled,
            current_job,
        }
    }

    fn set_job(&self, job: Option<Uuid>) {
        *self.current_job.lock().unwrap() = job;
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

impl Drop for HeartbeatMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ikubuilder_protocol::{ArtifactSpec, JobSpec, JobState};

    fn job_with_artifacts(artifacts: Vec<ArtifactSpec>) -> BuildJob {
        BuildJob::new(
            JobSpec {
                port_id: "foo-1.0".to_string(),
                port_name: "foo".to_string(),
                version: "1.0".to_string(),
                revision: 1,
                category: "test".to_string(),
                recipe_path: "test/foo/foo-1.0.recipe".to_string(),
                target_architecture: "x86_64".to_string(),
                secondary_architecture: None,
                tree_revision: None,
                artifacts,
                dependencies: Vec::new(),
                produces: Vec::new(),
                missing: Vec::new(),
                present: Vec::new(),
            },
            JobState::Assigned,
            0,
        )
    }

    fn artifact(name: &str, architecture: &str, extension: &str) -> ArtifactSpec {
        ArtifactSpec {
            name: name.to_string(),
            version: "1.0".to_string(),
            versioned_name: format!("{name}-1.0-1"),
            hpkg_name: format!("{name}-1.0-1-{architecture}.hpkg"),
            architecture: architecture.to_string(),
            extension: extension.to_string(),
        }
    }

    #[test]
    fn source_package_generation_follows_job_artifacts() {
        let mut config = Config::for_builder(
            PathBuf::from("/tmp/tree"),
            PathBuf::from("/tmp/work"),
            "Test <test@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        assert!(!config.create_source_packages);

        let normal_job = job_with_artifacts(vec![artifact("foo", "x86_64", "")]);
        configure_source_packages(&mut config, &normal_job);
        assert!(!config.create_source_packages);

        let source_job = job_with_artifacts(vec![
            artifact("foo", "x86_64", ""),
            artifact("foo_source", "source", "source"),
        ]);
        configure_source_packages(&mut config, &source_job);
        assert!(config.create_source_packages);
    }
}
