//! Scheduling: turning a build plan into jobs and driving their lifecycle.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::process::Command;

use ikubuilder_core::dependency::BuildPlanItem;
use ikubuilder_core::repository::Repository;
use ikubuilder_core::util;
use ikubuilder_protocol::{
    ArtifactSpec, BuildJob, BuildRun, BuilderInfo, BuilderRegistration, BuilderState, EnqueueMode,
    EnqueueRequest, EnqueueResponse, JobCompletion, JobSpec, JobState, PackageRef, SkippedPort,
};
use uuid::Uuid;

use crate::state::{State, Store};

/// Read the ports tree's git origin and HEAD.
pub fn git_tree_info(tree: &Path) -> (String, String) {
    let origin = Command::new("git")
        .arg("remote")
        .arg("get-url")
        .arg("origin")
        .current_dir(tree)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_else(|| "<unknown>".to_string());
    let head = Command::new("git")
        .arg("rev-parse")
        .arg("HEAD")
        .current_dir(tree)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_else(|| "<unknown>".to_string());
    (origin, head)
}

/// Pull the ports tree from its upstream using a fast-forward-only update.
pub fn pull_tree(tree: &Path) -> ikubuilder_core::Result<()> {
    let output = Command::new("git")
        .arg("pull")
        .arg("--ff-only")
        .current_dir(tree)
        .output()
        .map_err(ikubuilder_core::Error::Io)?;
    if !output.status.success() {
        return Err(ikubuilder_core::Error::msg(format!(
            "git pull --ff-only failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

/// Files changed since `from` according to git.
pub fn changed_files(tree: &Path, from: &str) -> ikubuilder_core::Result<Vec<String>> {
    let output = Command::new("git")
        .arg("diff-tree")
        .arg("-z")
        .arg("-r")
        .arg("--name-only")
        .arg("--diff-filter=ACMTR")
        .arg(format!("{}..HEAD", from))
        .current_dir(tree)
        .output()
        .map_err(ikubuilder_core::Error::Io)?;
    if !output.status.success() {
        return Err(ikubuilder_core::Error::msg(format!(
            "git diff-tree failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(ToString::to_string)
        .collect())
}

fn active_port_names(repository: &Repository) -> ikubuilder_core::Result<Vec<String>> {
    Ok(repository
        .active_ports_with_progress(&mut |message| tracing::info!("{}", message))?
        .into_iter()
        .map(|port| port.name)
        .collect())
}

/// Determine the list of target ports for an enqueue request.
pub fn compute_targets(
    repository: &Repository,
    request: &EnqueueRequest,
    processed_revision: Option<&str>,
) -> ikubuilder_core::Result<Vec<String>> {
    let tree = &repository.config.tree_path;
    match request.mode {
        EnqueueMode::Ports => Ok(request.ports.clone()),
        EnqueueMode::Everything => active_port_names(repository),
        EnqueueMode::Repository => Ok(Vec::new()),
        EnqueueMode::Changed => {
            let from = request
                .revision
                .clone()
                .or_else(|| processed_revision.map(ToString::to_string));
            let Some(from) = from else {
                // No baseline: behave like "everything".
                return active_port_names(repository);
            };
            let files = changed_files(tree, &from)?;
            let paths: Vec<_> = files.into_iter().map(|file| tree.join(file)).collect();
            repository.ports_for_files(&paths)
        }
    }
}

/// A build plan for one target architecture.
pub struct PlannedArchitecture<'a> {
    pub repository: &'a Repository,
    pub plan: Vec<BuildPlanItem>,
}

/// Add a computed plan for one repository to the server state.
#[cfg(test)]
pub fn apply_plan(
    state: &mut State,
    store: &Store,
    plan: Vec<BuildPlanItem>,
    request: &EnqueueRequest,
    repository: &Repository,
    now: u64,
) -> ikubuilder_core::Result<EnqueueResponse> {
    apply_plans(
        state,
        store,
        vec![PlannedArchitecture { repository, plan }],
        request,
        now,
    )
}

/// Add computed plans for one or more target architectures to the server
/// state, creating a single build run containing all resulting jobs.
pub fn apply_plans(
    state: &mut State,
    store: &Store,
    plans: Vec<PlannedArchitecture<'_>>,
    request: &EnqueueRequest,
    now: u64,
) -> ikubuilder_core::Result<EnqueueResponse> {
    let run_id = Uuid::new_v4();
    let mut skipped = Vec::new();
    let mut job_ids = Vec::new();
    let mut run_architectures = Vec::new();
    let mut deferred_changed_revision = false;

    for planned in plans {
        let repository = planned.repository;
        let target_architecture = repository.platform.target_architecture.to_string();
        run_architectures.push(target_architecture.clone());
        let tree = &repository.config.tree_path;
        for item in planned.plan {
            if state.jobs.values().any(|job| {
                job.spec.port_id == item.port_id
                    && job.spec.target_architecture == target_architecture
                    && !job.state.is_terminal()
            }) {
                if request.mode == EnqueueMode::Changed {
                    // The active job was planned against an earlier source or
                    // recipe revision. This changed run cannot claim the new
                    // revision was processed until the port can be planned again.
                    deferred_changed_revision = true;
                }
                skipped.push(SkippedPort {
                    port: item.port_id.clone(),
                    architecture: Some(target_architecture.clone()),
                    reason: "already queued or building".to_string(),
                });
                continue;
            }

            let already_available = !request.force
                && !item.produces.is_empty()
                && item.produces.iter().all(|artifact| {
                    state.is_available(&target_architecture, &artifact.versioned_name)
                });
            if already_available {
                skipped.push(SkippedPort {
                    port: item.port_id.clone(),
                    architecture: Some(target_architecture.clone()),
                    reason: "all packages already exist (revision bump required)".to_string(),
                });
                continue;
            }

            let recipe_path = item
                .recipe_path
                .strip_prefix(tree)
                .unwrap_or(&item.recipe_path)
                .display()
                .to_string();

            let artifacts: Vec<ArtifactSpec> = item
                .produces
                .iter()
                .map(|artifact| ArtifactSpec {
                    name: artifact.name.clone(),
                    version: artifact.version.clone(),
                    versioned_name: artifact.versioned_name.clone(),
                    hpkg_name: artifact.hpkg_name.clone(),
                    architecture: artifact.architecture.clone(),
                    extension: artifact.extension.clone(),
                })
                .collect();

            let spec = JobSpec {
                port_id: item.port_id.clone(),
                port_name: item.port_name.clone(),
                version: item.version.clone(),
                revision: item.revision,
                category: item.category.clone(),
                recipe_path,
                target_architecture: target_architecture.clone(),
                secondary_architecture: None,
                tree_revision: if state.ports_tree_head.is_empty() {
                    None
                } else {
                    Some(state.ports_tree_head.clone())
                },
                artifacts,
                dependencies: item
                    .dependencies
                    .iter()
                    .map(|dependency| PackageRef {
                        versioned_name: dependency.versioned_name.clone(),
                        hpkg_name: dependency.hpkg_name.clone(),
                        present: dependency.present,
                    })
                    .collect(),
                produces: item
                    .produces
                    .iter()
                    .map(|artifact| artifact.versioned_name.clone())
                    .collect(),
                missing: item.missing.clone(),
                present: item.present.clone(),
            };

            let initial = if spec.missing.is_empty() {
                JobState::Ready
            } else {
                JobState::Blocked
            };
            let job = BuildJob::new(spec, initial, now);
            job_ids.push(job.id);
            state.jobs.insert(job.id, job);
        }
    }

    let effective_revision = if request.mode == EnqueueMode::Changed {
        if state.ports_tree_head.is_empty() {
            request.revision.clone()
        } else {
            Some(state.ports_tree_head.clone())
        }
    } else {
        request.revision.clone().or_else(|| {
            if state.ports_tree_head.is_empty() {
                None
            } else {
                Some(state.ports_tree_head.clone())
            }
        })
    };
    let sequence = state
        .runs
        .values()
        .map(|run| run.sequence)
        .max()
        .unwrap_or(0)
        + 1;

    // A changed run that skipped an actively building port must not advance
    // the baseline: doing so would permanently hide that port's newer source
    // or recipe revision. Leaving the run revision unset makes finish_runs
    // ignore it, so the next changed enqueue replans from the old baseline.
    let run_revision = if request.mode == EnqueueMode::Changed && deferred_changed_revision {
        None
    } else {
        effective_revision.clone()
    };
    let mut run = BuildRun {
        id: run_id,
        mode: request.mode,
        created_at: now,
        sequence,
        finished_at: None,
        revision: run_revision.clone(),
        architectures: run_architectures.clone(),
        job_ids: job_ids.clone(),
    };
    // A changed run with no jobs has nothing to wait for; its revision can be
    // recorded immediately unless it deferred an actively building port.
    if request.mode == EnqueueMode::Changed && job_ids.is_empty() {
        run.finished_at = Some(now);
        if let Some(revision) = run_revision {
            for architecture in &run_architectures {
                state.set_processed_revision(architecture, revision.clone());
            }
        }
    }
    state.runs.insert(run_id, run);

    recompute_ready(state, now);
    update_build_status(state);
    store.save(state)?;

    Ok(EnqueueResponse {
        run_id,
        jobs: job_ids.len(),
        skipped,
    })
}

/// Move blocked jobs to ready once all of their missing packages are
/// available.
pub fn recompute_ready(state: &mut State, now: u64) {
    let ready_jobs: Vec<Uuid> = state
        .jobs
        .values()
        .filter(|job| {
            job.state == JobState::Blocked
                && job
                    .spec
                    .missing
                    .iter()
                    .all(|name| state.is_available(&job.spec.target_architecture, name))
        })
        .map(|job| job.id)
        .collect();
    for job_id in ready_jobs {
        if let Some(job) = state.jobs.get_mut(&job_id) {
            job.state = JobState::Ready;
            job.updated_at = now;
        }
    }
}

/// Register (or re-register) a builder.
pub fn register_builder(
    state: &mut State,
    store: &Store,
    registration: BuilderRegistration,
    now: u64,
) -> ikubuilder_core::Result<BuilderInfo> {
    let existing = state
        .builders
        .values()
        .find(|builder| builder.name == registration.name)
        .map(|builder| builder.id);

    let id = existing.unwrap_or_else(Uuid::new_v4);
    let generation = existing
        .and_then(|id| state.builders.get(&id))
        .map(|builder| builder.generation.saturating_add(1))
        .unwrap_or(1)
        .max(1);

    // A re-registered builder is a fresh agent process; it cannot know about
    // a job owned by the previous process. Release any active job assigned to
    // the old process so it can be claimed again instead of keeping the
    // builder wedged behind a stale current_job. Bumping the generation above
    // also fences the old process off from heartbeats, claims, uploads and
    // completions.
    if existing.is_some() {
        let orphaned: Vec<Uuid> = state
            .jobs
            .values()
            .filter(|job| job.state.is_active() && job.assigned_to == Some(id))
            .map(|job| job.id)
            .collect();
        for job_id in orphaned {
            if let Some(job) = state.jobs.get_mut(&job_id) {
                job.assigned_to = None;
                job.started_at = None;
                job.state = JobState::Ready;
                job.updated_at = now;
            }
            store.discard_staged_job_artifacts(job_id);
        }
    }

    let info = BuilderInfo {
        id,
        name: registration.name,
        hostname: registration.hostname,
        architecture: registration.architecture,
        target_architecture: registration.target_architecture,
        secondary_architectures: registration.secondary_architectures,
        capacity: registration.capacity.max(1),
        labels: registration.labels,
        registered_at: existing
            .and_then(|id| state.builders.get(&id))
            .map(|builder| builder.registered_at)
            .unwrap_or(now),
        last_seen: now,
        state: BuilderState::Online,
        current_job: None,
        completed_jobs: state
            .builders
            .get(&id)
            .map(|builder| builder.completed_jobs)
            .unwrap_or(0),
        failed_jobs: state
            .builders
            .get(&id)
            .map(|builder| builder.failed_jobs)
            .unwrap_or(0),
        generation,
    };
    state.builders.insert(id, info.clone());
    update_build_status(state);
    store.save(state)?;
    Ok(info)
}

/// Release an active job the builder is no longer executing, for example
/// because the agent's completion request failed and it went back to asking
/// for work. Returns true if the job was failed because it exhausted its
/// attempts.
fn release_abandoned_job(
    state: &mut State,
    store: &Store,
    job_id: Uuid,
    builder_id: Uuid,
    now: u64,
    max_attempts: u32,
) -> bool {
    let mut failed = false;
    if let Some(job) = state.jobs.get_mut(&job_id) {
        if job.state.is_active() && job.assigned_to == Some(builder_id) {
            job.assigned_to = None;
            job.started_at = None;
            job.updated_at = now;
            job.error = None;
            if job.attempts >= max_attempts {
                job.state = JobState::Failed;
                job.finished_at = Some(now);
                job.error = Some("builder abandoned job too many times".to_string());
                failed = true;
            } else {
                job.state = JobState::Ready;
            }
            store.discard_staged_artifacts(job_id, job.attempts);
        }
    }
    if let Some(builder) = state.builders.get_mut(&builder_id) {
        if builder.current_job == Some(job_id) {
            builder.current_job = None;
            if builder.state == BuilderState::Busy {
                builder.state = BuilderState::Online;
            }
        }
    }
    failed
}

/// Claim the next ready job for a builder.
pub fn claim(
    state: &mut State,
    store: &Store,
    builder_id: Uuid,
    builder_generation: u64,
    now: u64,
    max_attempts: u32,
) -> ikubuilder_core::Result<Option<BuildJob>> {
    let Some(mut builder) = state.builders.get(&builder_id).cloned() else {
        return Err(ikubuilder_core::Error::msg("unknown builder"));
    };
    if builder.generation != builder_generation {
        return Err(ikubuilder_core::Error::msg("stale builder generation"));
    }
    if builder.state == BuilderState::Lost {
        return Err(ikubuilder_core::Error::msg("builder is marked lost"));
    }
    if let Some(current_job) = builder.current_job {
        let still_active = state
            .jobs
            .get(&current_job)
            .is_some_and(|job| job.state.is_active() && job.assigned_to == Some(builder_id));
        if still_active {
            // A builder only asks for work when it is idle. If the server still
            // thinks it owns an active job, the agent abandoned it (for example
            // its completion request failed). Requeue it instead of returning
            // no work forever while heartbeats keep the lease alive.
            let failed =
                release_abandoned_job(state, store, current_job, builder_id, now, max_attempts);
            if failed {
                propagate_lost(state, &current_job, now);
                finish_runs(state, now);
            }
            recompute_ready(state, now);
        }
        if let Some(stored) = state.builders.get_mut(&builder_id) {
            if stored.current_job == Some(current_job) {
                stored.current_job = None;
                if stored.state == BuilderState::Busy {
                    stored.state = BuilderState::Online;
                }
            }
            builder.state = stored.state;
        }
        builder.current_job = None;
    }

    let mut candidates: Vec<&BuildJob> = state
        .jobs
        .values()
        .filter(|job| job.state == JobState::Ready)
        .filter(|job| {
            builder.target_architecture.is_empty()
                || job.spec.target_architecture == builder.target_architecture
        })
        .collect();
    candidates.sort_by_key(|job| (job.created_at, job.spec.port_id.clone()));

    let Some(job) = candidates.first().cloned().cloned() else {
        // Keep the builder alive even when there is nothing to do.
        if let Some(builder) = state.builders.get_mut(&builder_id) {
            builder.last_seen = now;
        }
        update_build_status(state);
        store.save(state)?;
        return Ok(None);
    };

    let job_id = job.id;
    if let Some(job) = state.jobs.get_mut(&job_id) {
        job.state = JobState::Assigned;
        job.assigned_to = Some(builder_id);
        job.attempts += 1;
        job.started_at = None;
        job.last_log_at = None;
        job.updated_at = now;
    }
    if let Some(builder) = state.builders.get_mut(&builder_id) {
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);
        builder.last_seen = now;
    }
    update_build_status(state);
    store.save(state)?;
    Ok(state.jobs.get(&job_id).cloned())
}

/// Record a heartbeat from a builder.
pub fn heartbeat(
    state: &mut State,
    store: &Store,
    builder_id: Uuid,
    builder_generation: u64,
    current_job: Option<Uuid>,
    now: u64,
) -> ikubuilder_core::Result<bool> {
    let Some(builder) = state.builders.get_mut(&builder_id) else {
        return Err(ikubuilder_core::Error::msg("unknown builder"));
    };
    if builder.generation != builder_generation {
        // Tell a stale process to stop instead of letting it interfere with
        // the currently registered process.
        return Ok(true);
    }
    builder.last_seen = now;
    if builder.state == BuilderState::Lost {
        builder.state = BuilderState::Online;
    }

    let mut cancel = false;
    match current_job {
        Some(job_id) => match state.jobs.get_mut(&job_id) {
            Some(job) if job.assigned_to == Some(builder_id) && job.state.is_active() => {
                job.updated_at = now;
                if job.state == JobState::Assigned {
                    job.state = JobState::Running;
                    job.started_at = Some(now);
                }
                builder.state = BuilderState::Busy;
                builder.current_job = Some(job_id);
            }
            Some(job) if job.assigned_to == Some(builder_id) => {
                // Stale heartbeat racing with completion: the job is already
                // terminal. Tell the builder to stop if the job was stalled or
                // stopped with its run; otherwise keep an otherwise healthy
                // agent available for new work.
                if matches!(job.state, JobState::Stalled | JobState::Skipped) {
                    cancel = true;
                }
                if builder.current_job == Some(job_id) {
                    builder.current_job = None;
                    if builder.state == BuilderState::Busy {
                        builder.state = BuilderState::Online;
                    }
                }
            }
            _ => {
                cancel = true;
                if builder.current_job == Some(job_id) {
                    builder.current_job = None;
                    if builder.state == BuilderState::Busy {
                        builder.state = BuilderState::Online;
                    }
                }
            }
        },
        None => {
            // A heartbeat with no current job clears a stale pointer to a
            // finished or reassigned job, while not disturbing an active job
            // if this heartbeat raced with a just-claimed job.
            if let Some(job_id) = builder.current_job {
                let still_active = state.jobs.get(&job_id).is_some_and(|job| {
                    job.state.is_active() && job.assigned_to == Some(builder_id)
                });
                if !still_active {
                    builder.current_job = None;
                    if builder.state == BuilderState::Busy {
                        builder.state = BuilderState::Online;
                    }
                }
            }
        }
    }
    store.save(state)?;
    Ok(cancel)
}

/// Append a log chunk for a job.
pub fn append_log(
    state: &mut State,
    store: &Store,
    job_id: Uuid,
    sequence: u64,
    lines: Vec<String>,
    now: u64,
) -> ikubuilder_core::Result<()> {
    let job = state
        .jobs
        .get_mut(&job_id)
        .ok_or_else(|| ikubuilder_core::Error::msg("unknown job"))?;
    job.log_lines += lines.len() as u64;
    if !lines.is_empty() {
        job.last_log_at = Some(now);
    }
    job.updated_at = now;
    store.append_log(job_id, sequence, &lines)?;
    store.save(state)?;
    Ok(())
}

/// Complete (successfully or not) a job.
pub fn complete(
    state: &mut State,
    store: &Store,
    builder_id: Uuid,
    job_id: Uuid,
    completion: JobCompletion,
    now: u64,
) -> ikubuilder_core::Result<()> {
    let Some(builder_info) = state.builders.get(&builder_id) else {
        return Err(ikubuilder_core::Error::msg("unknown builder"));
    };
    if builder_info.generation != completion.builder_generation {
        return Err(ikubuilder_core::Error::msg("stale builder generation"));
    }
    let job = state
        .jobs
        .get(&job_id)
        .cloned()
        .ok_or_else(|| ikubuilder_core::Error::msg("unknown job"))?;
    if completion.attempt != job.attempts {
        return Err(ikubuilder_core::Error::msg("stale job attempt"));
    }
    if job.assigned_to != Some(builder_id) {
        return Err(ikubuilder_core::Error::msg(
            "job is not assigned to this builder",
        ));
    }
    let attempt = job.attempts;
    if job.state.is_terminal() {
        store.discard_staged_job_artifacts(job_id);
        return Ok(());
    }

    let mut success = completion.success;
    let mut error = completion.error.clone();

    if success {
        // Validate every staged artifact before publishing any of them.
        for artifact in &job.spec.artifacts {
            let Some(meta) = completion
                .artifacts
                .iter()
                .find(|meta| meta.hpkg_name == artifact.hpkg_name)
            else {
                success = false;
                error = Some(format!(
                    "missing artifact metadata for {}",
                    artifact.hpkg_name
                ));
                break;
            };
            let path = match store.staged_artifact_path(job_id, attempt, &artifact.hpkg_name) {
                Ok(path) => path,
                Err(artifact_error) => {
                    success = false;
                    error = Some(artifact_error.to_string());
                    break;
                }
            };
            if !path.is_file() {
                success = false;
                error = Some(format!("missing artifact {}", artifact.hpkg_name));
                break;
            }
            if let Err(validation_error) = crate::artifact::validate_hpkg(&path, artifact) {
                success = false;
                error = Some(validation_error.to_string());
                break;
            }
            let size = match std::fs::metadata(&path) {
                Ok(metadata) => metadata.len(),
                Err(metadata_error) => {
                    success = false;
                    error = Some(format!(
                        "reading artifact {} metadata: {}",
                        artifact.hpkg_name, metadata_error
                    ));
                    break;
                }
            };
            if meta.size != size {
                success = false;
                error = Some(format!(
                    "artifact {} has size {}, expected {}",
                    artifact.hpkg_name, size, meta.size
                ));
                break;
            }
            let actual = match util::sha256_file(&path) {
                Ok(hash) => hash,
                Err(hash_error) => {
                    success = false;
                    error = Some(format!(
                        "hashing artifact {}: {}",
                        artifact.hpkg_name, hash_error
                    ));
                    break;
                }
            };
            if meta.sha256.is_empty() || !actual.eq_ignore_ascii_case(&meta.sha256) {
                success = false;
                error = Some(format!("artifact {} checksum mismatch", artifact.hpkg_name));
                break;
            }
        }
    }

    if success {
        for artifact in &job.spec.artifacts {
            if let Err(promote_error) = store.promote_staged_artifact(
                job_id,
                attempt,
                &artifact.hpkg_name,
                &job.spec.target_architecture,
            ) {
                success = false;
                error = Some(format!(
                    "publishing artifact {}: {}",
                    artifact.hpkg_name, promote_error
                ));
                break;
            }
        }
    }
    store.discard_staged_job_artifacts(job_id);

    if let Some(job) = state.jobs.get_mut(&job_id) {
        job.finished_at = Some(now);
        job.updated_at = now;
        job.error = error.clone();
        if success {
            job.state = JobState::Succeeded;
        } else {
            job.state = JobState::Failed;
        }
    }

    if success {
        if job.spec.artifacts.is_empty() {
            for produce in &job.spec.produces {
                state.mark_available(&job.spec.target_architecture, produce.clone());
            }
        } else {
            for artifact in &job.spec.artifacts {
                let architecture = if artifact.architecture.is_empty() {
                    &job.spec.target_architecture
                } else {
                    &artifact.architecture
                };
                state.mark_available(architecture, artifact.versioned_name.clone());
            }
        }
    }

    if let Some(builder) = state.builders.get_mut(&builder_id) {
        builder.current_job = None;
        builder.state = BuilderState::Online;
        builder.last_seen = now;
        if success {
            builder.completed_jobs += 1;
        } else {
            builder.failed_jobs += 1;
        }
    }

    if !success {
        propagate_lost(state, &job_id, now);
    }
    recompute_ready(state, now);
    finish_runs(state, now);
    update_build_status(state);
    store.save(state)?;
    Ok(())
}

/// Mark jobs that depend on a failed job as lost, transitively.
fn propagate_lost(state: &mut State, failed_job_id: &Uuid, now: u64) {
    let Some(failed_job) = state.jobs.get(failed_job_id) else {
        return;
    };
    let failed_architecture = failed_job.spec.target_architecture.clone();
    let mut lost_packages: BTreeSet<String> = failed_job.spec.produces.iter().cloned().collect();

    let mut queue: VecDeque<String> = lost_packages.iter().cloned().collect();
    while let Some(package) = queue.pop_front() {
        let affected: Vec<Uuid> = state
            .jobs
            .values()
            .filter(|job| {
                job.spec.target_architecture == failed_architecture
                    && matches!(job.state, JobState::Blocked | JobState::Ready)
                    && job.spec.missing.contains(&package)
            })
            .map(|job| job.id)
            .collect();
        for job_id in affected {
            if let Some(job) = state.jobs.get_mut(&job_id) {
                job.state = JobState::Lost;
                job.updated_at = now;
                job.finished_at = Some(now);
                job.error = Some(format!("dependency '{}' failed to build", package));
                for produced in &job.spec.produces {
                    if lost_packages.insert(produced.clone()) {
                        queue.push_back(produced.clone());
                    }
                }
            }
        }
    }
}

fn finish_runs(state: &mut State, now: u64) {
    let terminal: BTreeSet<Uuid> = state
        .jobs
        .values()
        .filter(|job| job.state.is_terminal())
        .map(|job| job.id)
        .collect();
    let succeeded: BTreeSet<Uuid> = state
        .jobs
        .values()
        .filter(|job| job.state == JobState::Succeeded)
        .map(|job| job.id)
        .collect();

    for run in state.runs.values_mut() {
        if run.finished_at.is_none()
            && !run.job_ids.is_empty()
            && run.job_ids.iter().all(|id| terminal.contains(id))
        {
            run.finished_at = Some(now);
        }
    }

    // Pick the newest successful changed run for each architecture rather
    // than iterating old runs in UUID order. Older completed runs must never
    // overwrite a revision that was already processed for that architecture.
    let mut latest: BTreeMap<String, ((u64, u64, Uuid), String)> = BTreeMap::new();
    for run in state.runs.values() {
        if run.mode != EnqueueMode::Changed
            || run.finished_at.is_none()
            || !run.job_ids.iter().all(|id| succeeded.contains(id))
        {
            continue;
        }
        let Some(revision) = run.revision.as_ref() else {
            continue;
        };
        let key = (run.sequence, run.created_at, run.id);
        for architecture in &run.architectures {
            let newer = latest
                .get(architecture)
                .is_none_or(|(existing_key, _)| key > *existing_key);
            if newer {
                latest.insert(architecture.clone(), (key, revision.clone()));
            }
        }
    }

    for (architecture, (_, revision)) in latest {
        state.set_processed_revision(&architecture, revision);
    }
}

fn update_build_status(state: &mut State) {
    let counts = state.counts();
    state.build_status = if counts.assigned + counts.running > 0 {
        "building".to_string()
    } else if counts.ready + counts.blocked > 0 {
        "queued".to_string()
    } else if counts.failed + counts.lost + counts.stalled > 0 {
        "complete (with failures)".to_string()
    } else if counts.total == 0 {
        "idle".to_string()
    } else {
        "complete".to_string()
    };
}

/// Requeue jobs whose builders have gone away.
pub fn expire_leases(
    state: &mut State,
    store: &Store,
    now: u64,
    heartbeat_timeout: u64,
    max_attempts: u32,
) -> ikubuilder_core::Result<bool> {
    let stale: Vec<Uuid> = state
        .builders
        .values()
        .filter(|builder| {
            builder.state != BuilderState::Lost
                && now.saturating_sub(builder.last_seen) > heartbeat_timeout
        })
        .map(|builder| builder.id)
        .collect();

    let stale_set: BTreeSet<Uuid> = stale.iter().copied().collect();
    let mut changed = !stale_set.is_empty();
    for builder in state.builders.values_mut() {
        if stale_set.contains(&builder.id) {
            builder.state = BuilderState::Lost;
            builder.current_job = None;
        }
    }

    // Include jobs owned by builders that were already marked lost (for
    // example by persisted state from an earlier run) as well as stale and
    // missing builders. Otherwise an already-lost builder's job would never be
    // requeued because it is no longer in the stale set.
    let lost_builders: BTreeSet<Uuid> = state
        .builders
        .values()
        .filter(|builder| builder.state == BuilderState::Lost)
        .map(|builder| builder.id)
        .collect();

    let orphaned: Vec<(Uuid, u32)> = state
        .jobs
        .values()
        .filter(|job| {
            job.state.is_active()
                && match job.assigned_to {
                    Some(id) => !state.builders.contains_key(&id) || lost_builders.contains(&id),
                    None => true,
                }
        })
        .map(|job| (job.id, job.attempts))
        .collect();

    if !orphaned.is_empty() {
        changed = true;
    }

    let mut failed = Vec::new();
    for (job_id, attempt) in orphaned {
        if let Some(job) = state.jobs.get_mut(&job_id) {
            job.assigned_to = None;
            job.started_at = None;
            job.updated_at = now;
            if job.attempts >= max_attempts {
                job.state = JobState::Failed;
                job.finished_at = Some(now);
                job.error = Some("builder lost too many times".to_string());
                failed.push(job_id);
            } else {
                job.state = JobState::Ready;
            }
        }
        store.discard_staged_artifacts(job_id, attempt);
    }
    for builder in state.builders.values_mut() {
        if builder.state == BuilderState::Lost {
            builder.current_job = None;
        }
    }
    if !changed {
        return Ok(false);
    }
    for job_id in failed {
        propagate_lost(state, &job_id, now);
    }
    finish_runs(state, now);

    update_build_status(state);
    store.save(state)?;
    Ok(true)
}

/// Terminate builds that have not produced log output within the stall timeout.
/// The stalled job enters the terminal `Stalled` state and any affected build
/// run is stopped so it cannot hang or advance changed-build baselines.
pub fn expire_stalled_jobs(
    state: &mut State,
    store: &Store,
    now: u64,
    stall_timeout: u64,
) -> ikubuilder_core::Result<bool> {
    if stall_timeout == 0 {
        return Ok(false);
    }
    let stalled_ids: Vec<Uuid> = state
        .jobs
        .values()
        .filter(|job| {
            if !job.state.is_active() {
                return false;
            }
            let last_output = job.last_log_at.or(job.started_at).unwrap_or(job.updated_at);
            now.saturating_sub(last_output) > stall_timeout
        })
        .map(|job| job.id)
        .collect();
    if stalled_ids.is_empty() {
        return Ok(false);
    }

    let stalled_set: BTreeSet<Uuid> = stalled_ids.iter().copied().collect();
    let mut stopped_jobs = BTreeSet::new();
    for job_id in &stalled_ids {
        if let Some(job) = state.jobs.get_mut(job_id) {
            job.state = JobState::Stalled;
            job.finished_at = Some(now);
            job.updated_at = now;
            job.error = Some(format!(
                "no log output for more than {} seconds",
                stall_timeout
            ));
            stopped_jobs.insert(*job_id);
        }
    }

    let affected_runs: Vec<(Uuid, Vec<Uuid>, String)> = state
        .runs
        .values()
        .filter_map(|run| {
            let stalled_job = run
                .job_ids
                .iter()
                .find(|job_id| stalled_set.contains(job_id))?;
            let label = state
                .jobs
                .get(stalled_job)
                .map(|job| job.spec.port_id.clone())
                .unwrap_or_else(|| stalled_job.to_string());
            Some((run.id, run.job_ids.clone(), label))
        })
        .collect();

    for (run_id, job_ids, stalled_label) in &affected_runs {
        for job_id in job_ids {
            if stalled_set.contains(job_id) {
                continue;
            }
            if let Some(job) = state.jobs.get_mut(job_id) {
                if !job.state.is_terminal() {
                    job.state = JobState::Skipped;
                    job.finished_at = Some(now);
                    job.updated_at = now;
                    job.error = Some(format!(
                        "build run stopped because job '{}' stalled",
                        stalled_label
                    ));
                    stopped_jobs.insert(*job_id);
                }
            }
        }
        if let Some(run) = state.runs.get_mut(run_id) {
            run.finished_at = Some(now);
        }
    }

    for job_id in stopped_jobs {
        propagate_lost(state, &job_id, now);
    }
    finish_runs(state, now);
    update_build_status(state);
    store.save(state)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ikubuilder_core::architecture::Arch;
    use ikubuilder_core::config::Config;
    use ikubuilder_core::package::PackageArtifact;
    use ikubuilder_core::platform::{Platform, PlatformKind};
    use ikubuilder_core::port::PortOptions;
    use std::fs;
    use std::path::PathBuf;

    fn make_job(port: &str, state: JobState, missing: &[&str], produces: &[&str]) -> BuildJob {
        make_job_for_arch(port, "x86_64", state, missing, produces)
    }

    fn make_job_for_arch(
        port: &str,
        architecture: &str,
        state: JobState,
        missing: &[&str],
        produces: &[&str],
    ) -> BuildJob {
        let spec = JobSpec {
            port_id: format!("{}-1.0", port),
            port_name: port.to_string(),
            version: "1.0".to_string(),
            revision: 1,
            category: "test".to_string(),
            recipe_path: format!("test/{}/1.0.recipe", port),
            target_architecture: architecture.to_string(),
            secondary_architecture: None,
            tree_revision: None,
            artifacts: Vec::new(),
            dependencies: Vec::new(),
            produces: produces.iter().map(|value| value.to_string()).collect(),
            missing: missing.iter().map(|value| value.to_string()).collect(),
            present: Vec::new(),
        };
        BuildJob::new(spec, state, 0)
    }

    fn test_repository(dir: &std::path::Path) -> Repository {
        test_repository_for(dir, "x86_64")
    }

    fn test_repository_for(dir: &std::path::Path, architecture: &str) -> Repository {
        let tree = dir.join("tree");
        fs::create_dir_all(&tree).expect("create tree");
        let config = Config::for_builder(
            tree,
            dir.join("work"),
            "Test <test@example.com>".to_string(),
            Arch::new(architecture),
            Vec::new(),
            None,
        )
        .expect("builder config");
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new(architecture),
            machine_triple: format!("{architecture}-unknown-haiku"),
            target_architecture: Arch::new(architecture),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        Repository::scan(config, platform, PortOptions::default()).expect("scan repository")
    }

    fn plan_item(port: &str, version: &str, revision: u32, revisioned: &str) -> BuildPlanItem {
        plan_item_for_arch(port, version, revision, revisioned, "x86_64")
    }

    fn plan_item_for_arch(
        port: &str,
        version: &str,
        revision: u32,
        revisioned: &str,
        architecture: &str,
    ) -> BuildPlanItem {
        BuildPlanItem {
            port_id: format!("{}-{}", port, version),
            port_name: port.to_string(),
            version: version.to_string(),
            revision,
            category: "test".to_string(),
            recipe_path: PathBuf::from(format!("test/{}/{}-{}.recipe", port, port, version)),
            produces: vec![PackageArtifact {
                name: port.to_string(),
                version: version.to_string(),
                versioned_name: revisioned.to_string(),
                hpkg_name: format!("{}-{}.hpkg", revisioned, architecture),
                architecture: architecture.to_string(),
                extension: String::new(),
            }],
            dependencies: Vec::new(),
            missing: Vec::new(),
            present: Vec::new(),
        }
    }

    #[test]
    fn changed_revision_is_deferred_while_target_port_is_building() {
        let dir = std::env::temp_dir().join(format!(
            "ikubuilder-buildmaster-deferred-revision-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create test dir");
        let store = Store::open(dir.join("data")).expect("open store");
        let repository = test_repository(&dir);
        let mut state = State {
            ports_tree_head: "new-rev".to_string(),
            ..State::default()
        };

        let active = make_job("foo", JobState::Running, &[], &["foo-1.0-1"]);
        let active_id = active.id;
        state.jobs.insert(active_id, active);

        let request = EnqueueRequest {
            mode: EnqueueMode::Changed,
            ports: Vec::new(),
            architectures: Vec::new(),
            revision: None,
            force: false,
        };

        // A changed run containing only the actively building port must not
        // finish with the new revision marked as processed.
        let response = apply_plan(
            &mut state,
            &store,
            vec![plan_item("foo", "1.0", 2, "foo-1.0-2")],
            &request,
            &repository,
            10,
        )
        .expect("apply deferred changed plan");
        assert_eq!(response.jobs, 0);
        let run = &state.runs[&response.run_id];
        assert_eq!(run.revision, None);
        assert_eq!(run.finished_at, Some(10));
        assert_eq!(state.processed_revision_for("x86_64"), None);

        // Other jobs from the same changed run may finish, but the deferred
        // run still must not advance the baseline.
        let response = apply_plan(
            &mut state,
            &store,
            vec![
                plan_item("foo", "1.0", 2, "foo-1.0-2"),
                plan_item("bar", "1.0", 1, "bar-1.0-1"),
            ],
            &request,
            &repository,
            11,
        )
        .expect("apply partial changed plan");
        assert_eq!(response.jobs, 1);
        let run_id = response.run_id;
        assert_eq!(state.runs[&run_id].revision, None);
        let bar_job_id = state.runs[&run_id].job_ids[0];
        state.jobs.get_mut(&bar_job_id).unwrap().state = JobState::Succeeded;
        finish_runs(&mut state, 12);
        assert!(state.runs[&run_id].finished_at.is_some());
        assert_eq!(state.processed_revision_for("x86_64"), None);

        // Once the old job is terminal, a retry can plan the new revision and
        // advance the baseline after success.
        state.jobs.get_mut(&active_id).unwrap().state = JobState::Succeeded;
        let response = apply_plan(
            &mut state,
            &store,
            vec![plan_item("foo", "1.0", 2, "foo-1.0-2")],
            &request,
            &repository,
            13,
        )
        .expect("apply retried changed plan");
        assert_eq!(response.jobs, 1);
        let retry_run_id = response.run_id;
        assert_eq!(
            state.runs[&retry_run_id].revision.as_deref(),
            Some("new-rev")
        );
        let foo_job_id = state.runs[&retry_run_id].job_ids[0];
        state.jobs.get_mut(&foo_job_id).unwrap().state = JobState::Succeeded;
        finish_runs(&mut state, 14);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("new-rev")
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ready_promotion_waits_for_missing_packages() {
        let mut state = State::default();
        let job = make_job("bar", JobState::Blocked, &["foo-1.0"], &["bar-1.0"]);
        let id = job.id;
        state.jobs.insert(id, job);

        recompute_ready(&mut state, 1);
        assert_eq!(state.jobs[&id].state, JobState::Blocked);

        state
            .available
            .entry("x86_64".to_string())
            .or_default()
            .insert("foo-1.0".to_string());
        recompute_ready(&mut state, 2);
        assert_eq!(state.jobs[&id].state, JobState::Ready);
    }

    #[test]
    fn readiness_is_scoped_per_architecture() {
        let mut state = State::default();
        let x86 = make_job_for_arch(
            "bar",
            "x86_64",
            JobState::Blocked,
            &["foo-1.0"],
            &["bar-1.0"],
        );
        let riscv = make_job_for_arch(
            "bar",
            "riscv64",
            JobState::Blocked,
            &["foo-1.0"],
            &["bar-1.0"],
        );
        let x86_id = x86.id;
        let riscv_id = riscv.id;
        state.jobs.insert(x86_id, x86);
        state.jobs.insert(riscv_id, riscv);

        state.mark_available("x86_64", "foo-1.0");
        recompute_ready(&mut state, 2);
        assert_eq!(state.jobs[&x86_id].state, JobState::Ready);
        assert_eq!(state.jobs[&riscv_id].state, JobState::Blocked);

        state.mark_available("riscv64", "foo-1.0");
        recompute_ready(&mut state, 3);
        assert_eq!(state.jobs[&riscv_id].state, JobState::Ready);
    }

    #[test]
    fn failed_dependencies_mark_dependents_lost_transitively() {
        let mut state = State::default();

        let failed = make_job("foo", JobState::Failed, &[], &["foo-1.0"]);
        let failed_id = failed.id;
        state.jobs.insert(failed_id, failed);

        let direct = make_job("bar", JobState::Blocked, &["foo-1.0"], &["bar-1.0"]);
        let direct_id = direct.id;
        state.jobs.insert(direct_id, direct);

        let indirect = make_job("baz", JobState::Blocked, &["bar-1.0"], &["baz-1.0"]);
        let indirect_id = indirect.id;
        state.jobs.insert(indirect_id, indirect);

        propagate_lost(&mut state, &failed_id, 1);

        assert_eq!(state.jobs[&direct_id].state, JobState::Lost);
        assert_eq!(state.jobs[&indirect_id].state, JobState::Lost);
    }

    #[test]
    fn failure_propagation_is_scoped_per_architecture() {
        let mut state = State::default();
        let failed = make_job_for_arch("foo", "x86_64", JobState::Failed, &[], &["foo-1.0"]);
        let failed_id = failed.id;
        state.jobs.insert(failed_id, failed);
        let x86_dependent = make_job_for_arch(
            "bar",
            "x86_64",
            JobState::Blocked,
            &["foo-1.0"],
            &["bar-1.0"],
        );
        let riscv_dependent = make_job_for_arch(
            "bar",
            "riscv64",
            JobState::Blocked,
            &["foo-1.0"],
            &["bar-1.0"],
        );
        let x86_id = x86_dependent.id;
        let riscv_id = riscv_dependent.id;
        state.jobs.insert(x86_id, x86_dependent);
        state.jobs.insert(riscv_id, riscv_dependent);

        propagate_lost(&mut state, &failed_id, 1);

        assert_eq!(state.jobs[&x86_id].state, JobState::Lost);
        assert_eq!(state.jobs[&riscv_id].state, JobState::Blocked);
    }

    #[test]
    fn apply_plans_creates_jobs_per_architecture_and_checks_availability_per_arch() {
        let dir = std::env::temp_dir().join(format!(
            "ikubuilder-buildmaster-multi-plan-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create test dir");
        let store = Store::open(dir.join("data")).expect("open store");
        let x86_repository = test_repository_for(&dir, "x86_64");
        let riscv_repository = test_repository_for(&dir, "riscv64");
        let mut state = State::default();
        state.mark_available("x86_64", "foo-1.0-1");
        let request = EnqueueRequest {
            mode: EnqueueMode::Ports,
            ports: Vec::new(),
            architectures: Vec::new(),
            revision: None,
            force: false,
        };

        let response = apply_plans(
            &mut state,
            &store,
            vec![
                PlannedArchitecture {
                    repository: &x86_repository,
                    plan: vec![plan_item("foo", "1.0", 1, "foo-1.0-1")],
                },
                PlannedArchitecture {
                    repository: &riscv_repository,
                    plan: vec![plan_item_for_arch("foo", "1.0", 1, "foo-1.0-1", "riscv64")],
                },
            ],
            &request,
            10,
        )
        .expect("apply multi-arch plans");
        assert_eq!(response.jobs, 1);
        assert!(response.skipped.iter().any(|skipped| {
            skipped.port == "foo-1.0"
                && skipped.architecture.as_deref() == Some("x86_64")
                && skipped.reason.contains("already exist")
        }));
        let riscv_job = state.jobs.values().next().expect("riscv job");
        assert_eq!(riscv_job.spec.target_architecture, "riscv64");

        let duplicate = apply_plans(
            &mut state,
            &store,
            vec![PlannedArchitecture {
                repository: &riscv_repository,
                plan: vec![plan_item_for_arch("foo", "1.0", 1, "foo-1.0-1", "riscv64")],
            }],
            &request,
            11,
        )
        .expect("apply duplicate riscv plan");
        assert_eq!(duplicate.jobs, 0);
        assert!(duplicate.skipped.iter().any(|skipped| {
            skipped.architecture.as_deref() == Some("riscv64")
                && skipped.reason.contains("already queued")
        }));

        let mut forced = request;
        forced.force = true;
        let separate = apply_plans(
            &mut state,
            &store,
            vec![PlannedArchitecture {
                repository: &x86_repository,
                plan: vec![plan_item("foo", "1.0", 1, "foo-1.0-1")],
            }],
            &forced,
            12,
        )
        .expect("apply forced x86 plan");
        assert_eq!(separate.jobs, 1);
        assert_eq!(state.jobs.len(), 2);
        assert_eq!(
            state
                .jobs
                .values()
                .filter(|job| job.spec.port_id == "foo-1.0")
                .count(),
            2
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changed_runs_record_architectures_and_advance_only_selected_baselines() {
        let dir = std::env::temp_dir().join(format!(
            "ikubuilder-buildmaster-changed-architectures-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create test dir");
        let store = Store::open(dir.join("data")).expect("open store");
        let x86_repository = test_repository_for(&dir, "x86_64");
        let riscv_repository = test_repository_for(&dir, "riscv64");
        let mut state = State {
            ports_tree_head: "rev-one".to_string(),
            ..State::default()
        };
        let request = EnqueueRequest {
            mode: EnqueueMode::Changed,
            ports: Vec::new(),
            architectures: Vec::new(),
            revision: None,
            force: false,
        };

        let response = apply_plans(
            &mut state,
            &store,
            vec![PlannedArchitecture {
                repository: &x86_repository,
                plan: Vec::new(),
            }],
            &request,
            10,
        )
        .expect("apply selected changed plan");
        let run = &state.runs[&response.run_id];
        assert_eq!(run.revision.as_deref(), Some("rev-one"));
        assert_eq!(run.architectures, vec!["x86_64".to_string()]);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("rev-one")
        );
        assert_eq!(state.processed_revision_for("riscv64"), None);

        state.ports_tree_head = "rev-two".to_string();
        let response = apply_plans(
            &mut state,
            &store,
            vec![
                PlannedArchitecture {
                    repository: &x86_repository,
                    plan: Vec::new(),
                },
                PlannedArchitecture {
                    repository: &riscv_repository,
                    plan: Vec::new(),
                },
            ],
            &request,
            11,
        )
        .expect("apply all-architecture changed plan");
        assert_eq!(
            state.runs[&response.run_id].architectures,
            vec!["x86_64".to_string(), "riscv64".to_string()]
        );
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("rev-two")
        );
        assert_eq!(
            state.processed_revision_for("riscv64").map(String::as_str),
            Some("rev-two")
        );

        state.ports_tree_head = "rev-three".to_string();
        let response = apply_plans(
            &mut state,
            &store,
            vec![PlannedArchitecture {
                repository: &x86_repository,
                plan: vec![plan_item("baz", "1.0", 1, "baz-1.0-1")],
            }],
            &request,
            12,
        )
        .expect("apply selected changed job");
        let job_id = state.runs[&response.run_id].job_ids[0];
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("rev-two")
        );
        state.jobs.get_mut(&job_id).unwrap().state = JobState::Succeeded;
        finish_runs(&mut state, 13);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("rev-three")
        );
        assert_eq!(
            state.processed_revision_for("riscv64").map(String::as_str),
            Some("rev-two")
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn changed_revision_advances_only_after_success() {
        let mut state = State::default();
        let job = make_job("foo", JobState::Succeeded, &[], &["foo-1.0"]);
        let job_id = job.id;
        state.jobs.insert(job_id, job);

        let run = BuildRun {
            id: Uuid::new_v4(),
            mode: EnqueueMode::Changed,
            created_at: 0,
            sequence: 1,
            finished_at: None,
            revision: Some("abc123".to_string()),
            architectures: vec!["x86_64".to_string()],
            job_ids: vec![job_id],
        };
        state.runs.insert(run.id, run);

        finish_runs(&mut state, 1);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("abc123")
        );
    }

    #[test]
    fn changed_revision_does_not_advance_after_failure() {
        let mut state = State::default();
        let job = make_job("foo", JobState::Failed, &[], &["foo-1.0"]);
        let job_id = job.id;
        state.jobs.insert(job_id, job);

        let run = BuildRun {
            id: Uuid::new_v4(),
            mode: EnqueueMode::Changed,
            created_at: 0,
            sequence: 1,
            finished_at: None,
            revision: Some("def456".to_string()),
            architectures: vec!["x86_64".to_string()],
            job_ids: vec![job_id],
        };
        state.runs.insert(run.id, run);

        finish_runs(&mut state, 1);
        assert_eq!(state.processed_revision_for("x86_64"), None);
    }

    #[test]
    fn processed_revision_uses_newest_successful_changed_run() {
        let mut state = State::default();

        let old_job = make_job("foo", JobState::Succeeded, &[], &["foo-1.0"]);
        let old_job_id = old_job.id;
        state.jobs.insert(old_job_id, old_job);
        let new_job = make_job("bar", JobState::Succeeded, &[], &["bar-1.0"]);
        let new_job_id = new_job.id;
        state.jobs.insert(new_job_id, new_job);

        let old_run = BuildRun {
            id: Uuid::new_v4(),
            mode: EnqueueMode::Changed,
            created_at: 0,
            sequence: 1,
            finished_at: Some(1),
            revision: Some("old-rev".to_string()),
            architectures: vec!["x86_64".to_string()],
            job_ids: vec![old_job_id],
        };
        let new_run = BuildRun {
            id: Uuid::new_v4(),
            mode: EnqueueMode::Changed,
            created_at: 0,
            sequence: 2,
            finished_at: Some(2),
            revision: Some("new-rev".to_string()),
            architectures: vec!["x86_64".to_string()],
            job_ids: vec![new_job_id],
        };
        state.runs.insert(old_run.id, old_run);
        state.runs.insert(new_run.id, new_run);

        finish_runs(&mut state, 3);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("new-rev")
        );

        // A later completion of an older run must not move the baseline back.
        finish_runs(&mut state, 4);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("new-rev")
        );
    }

    #[test]
    fn older_run_finishing_later_does_not_regress_processed_revision() {
        let mut state = State::default();

        let old_job = make_job("foo", JobState::Succeeded, &[], &["foo-1.0"]);
        let old_job_id = old_job.id;
        state.jobs.insert(old_job_id, old_job);
        let new_job = make_job("bar", JobState::Succeeded, &[], &["bar-1.0"]);
        let new_job_id = new_job.id;
        state.jobs.insert(new_job_id, new_job);

        let old_run = BuildRun {
            id: Uuid::new_v4(),
            mode: EnqueueMode::Changed,
            created_at: 0,
            sequence: 1,
            finished_at: Some(1),
            revision: Some("old-rev".to_string()),
            architectures: vec!["x86_64".to_string()],
            job_ids: vec![old_job_id],
        };
        let new_run = BuildRun {
            id: Uuid::new_v4(),
            mode: EnqueueMode::Changed,
            created_at: 1,
            sequence: 2,
            finished_at: Some(2),
            revision: Some("new-rev".to_string()),
            architectures: vec!["x86_64".to_string()],
            job_ids: vec![new_job_id],
        };
        state.runs.insert(old_run.id, old_run);
        state.runs.insert(new_run.id, new_run);
        state.set_processed_revision("x86_64", "new-rev");

        finish_runs(&mut state, 3);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("new-rev")
        );
    }

    #[test]
    fn changed_revisions_are_tracked_per_architecture() {
        let mut state = State::default();
        let x86_job = make_job_for_arch("foo", "x86_64", JobState::Succeeded, &[], &["foo-1.0"]);
        let riscv_job = make_job_for_arch("foo", "riscv64", JobState::Succeeded, &[], &["foo-1.0"]);
        let x86_job_id = x86_job.id;
        let riscv_job_id = riscv_job.id;
        state.jobs.insert(x86_job_id, x86_job);
        state.jobs.insert(riscv_job_id, riscv_job);

        let x86_run = BuildRun {
            id: Uuid::new_v4(),
            mode: EnqueueMode::Changed,
            created_at: 0,
            sequence: 1,
            finished_at: None,
            revision: Some("x86-rev".to_string()),
            architectures: vec!["x86_64".to_string()],
            job_ids: vec![x86_job_id],
        };
        let riscv_run = BuildRun {
            id: Uuid::new_v4(),
            mode: EnqueueMode::Changed,
            created_at: 1,
            sequence: 2,
            finished_at: None,
            revision: Some("riscv-rev".to_string()),
            architectures: vec!["riscv64".to_string()],
            job_ids: vec![riscv_job_id],
        };
        state.runs.insert(x86_run.id, x86_run);
        state.runs.insert(riscv_run.id, riscv_run);

        finish_runs(&mut state, 3);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("x86-rev")
        );
        assert_eq!(
            state.processed_revision_for("riscv64").map(String::as_str),
            Some("riscv-rev")
        );
    }

    fn write_test_hpkg(
        path: &std::path::Path,
        name: &str,
        version: &str,
        revision: u32,
        architecture: &str,
    ) {
        use hpkg::hpkg_common::{ARCH_ANY, ARCH_X86_64};
        use hpkg::package_writer::PackageWriter;

        let arch = match architecture {
            "x86_64" => ARCH_X86_64,
            "any" => ARCH_ANY,
            _ => 0,
        };
        let mut writer = PackageWriter::new(path);
        writer
            .set_name(name)
            .set_summary("Test package")
            .set_architecture(arch)
            .set_compression(hpkg::hpkg_common::B_HPKG_COMPRESSION_NONE);
        let package_info = format!(
            "name\t\t\t{}\nversion\t\t\t{}-{}\narchitecture\t\t{}\n",
            name, version, revision, architecture
        );
        writer.add_file(".PackageInfo", package_info.as_bytes());
        writer.add_file("data/example", b"hello");
        writer.finish().expect("write test hpkg");
    }

    fn test_artifact(name: &str, version: &str, revision: u32, architecture: &str) -> ArtifactSpec {
        let versioned_name = format!("{}-{}-{}", name, version, revision);
        ArtifactSpec {
            name: name.to_string(),
            version: version.to_string(),
            versioned_name,
            hpkg_name: format!("{}-{}-{}-{}.hpkg", name, version, revision, architecture),
            architecture: architecture.to_string(),
            extension: String::new(),
        }
    }

    fn test_store() -> (Store, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("ikubuilder-buildmaster-test-{}", Uuid::new_v4()));
        let store = Store::open(&dir).expect("open test store");
        (store, dir)
    }

    fn register_test_builder(state: &mut State, store: &Store, now: u64) -> Uuid {
        register_builder(
            state,
            store,
            BuilderRegistration {
                name: "test-builder".to_string(),
                hostname: "test-host".to_string(),
                architecture: "x86_64".to_string(),
                target_architecture: "x86_64".to_string(),
                secondary_architectures: Vec::new(),
                capacity: 1,
                labels: Vec::new(),
                token: None,
            },
            now,
        )
        .expect("register builder")
        .id
    }

    fn builder_generation(state: &State, builder_id: Uuid) -> u64 {
        state.builders[&builder_id].generation
    }

    #[test]
    fn expired_builder_requeues_assigned_job() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 1;
        job.started_at = Some(0);
        state.jobs.insert(job_id, job);

        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let changed = expire_leases(&mut state, &store, 100, 10, 3).unwrap();
        assert!(changed);
        assert_eq!(state.builders[&builder_id].state, BuilderState::Lost);
        assert_eq!(state.builders[&builder_id].current_job, None);
        assert_eq!(state.jobs[&job_id].state, JobState::Ready);
        assert_eq!(state.jobs[&job_id].assigned_to, None);
        assert_eq!(state.jobs[&job_id].started_at, None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stalled_job_is_marked_stalled_and_stops_run() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut stalled_job = make_job("vim", JobState::Running, &[], &["vim-1.0"]);
        let stalled_id = stalled_job.id;
        stalled_job.assigned_to = Some(builder_id);
        stalled_job.started_at = Some(100);
        stalled_job.last_log_at = Some(200);
        stalled_job.updated_at = 900;
        state.jobs.insert(stalled_id, stalled_job);
        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(stalled_id);

        let other = make_job("other", JobState::Ready, &[], &["other-1.0"]);
        let other_id = other.id;
        state.jobs.insert(other_id, other);
        let dependent = make_job(
            "dependent",
            JobState::Blocked,
            &["vim-1.0"],
            &["dependent-1.0"],
        );
        let dependent_id = dependent.id;
        state.jobs.insert(dependent_id, dependent);

        let run_id = Uuid::new_v4();
        state.runs.insert(
            run_id,
            BuildRun {
                id: run_id,
                mode: EnqueueMode::Ports,
                created_at: 0,
                sequence: 1,
                finished_at: None,
                revision: Some("rev".to_string()),
                architectures: vec!["x86_64".to_string()],
                job_ids: vec![stalled_id, other_id],
            },
        );

        let stall_timeout = 6 * 60 * 60;
        assert!(
            !expire_stalled_jobs(&mut state, &store, 200 + stall_timeout, stall_timeout).unwrap()
        );
        assert_eq!(state.jobs[&stalled_id].state, JobState::Running);

        let now = 200 + stall_timeout + 1;
        assert!(expire_stalled_jobs(&mut state, &store, now, stall_timeout).unwrap());
        assert_eq!(state.jobs[&stalled_id].state, JobState::Stalled);
        assert_eq!(state.jobs[&stalled_id].finished_at, Some(now));
        assert!(state.jobs[&stalled_id]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("no log output"));
        assert_eq!(state.jobs[&other_id].state, JobState::Skipped);
        assert!(state.jobs[&other_id]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("build run stopped"));
        assert_eq!(state.runs[&run_id].finished_at, Some(now));
        assert_eq!(state.jobs[&dependent_id].state, JobState::Lost);
        assert_eq!(state.counts().stalled, 1);

        let generation = builder_generation(&state, builder_id);
        let cancel = heartbeat(
            &mut state,
            &store,
            builder_id,
            generation,
            Some(stalled_id),
            now + 1,
        )
        .unwrap();
        assert!(cancel);
        assert_eq!(state.builders[&builder_id].current_job, None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stall_timeout_uses_last_log_output_or_started_time() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let stall_timeout = 100;

        let mut logged_job = make_job("logged", JobState::Running, &[], &["logged-1.0"]);
        let logged_id = logged_job.id;
        logged_job.started_at = Some(10);
        logged_job.last_log_at = Some(50);
        logged_job.updated_at = 500;
        state.jobs.insert(logged_id, logged_job);

        let mut no_log_job = make_job("silent", JobState::Running, &[], &["silent-1.0"]);
        let no_log_id = no_log_job.id;
        no_log_job.started_at = Some(20);
        no_log_job.updated_at = 500;
        state.jobs.insert(no_log_id, no_log_job);

        assert!(expire_stalled_jobs(&mut state, &store, 140, stall_timeout).unwrap());
        assert_eq!(state.jobs[&logged_id].state, JobState::Running);
        assert_eq!(state.jobs[&no_log_id].state, JobState::Stalled);

        assert!(expire_stalled_jobs(&mut state, &store, 151, stall_timeout).unwrap());
        assert_eq!(state.jobs[&logged_id].state, JobState::Stalled);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn append_log_updates_last_log_timestamp_only_for_output() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.started_at = Some(10);
        state.jobs.insert(job_id, job);

        append_log(&mut state, &store, job_id, 0, vec!["line".to_string()], 100).unwrap();
        assert_eq!(state.jobs[&job_id].last_log_at, Some(100));
        assert_eq!(state.jobs[&job_id].log_lines, 1);

        append_log(&mut state, &store, job_id, 1, Vec::new(), 200).unwrap();
        assert_eq!(state.jobs[&job_id].last_log_at, Some(100));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn job_owned_by_already_lost_builder_is_requeued() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 1;
        state.jobs.insert(job_id, job);

        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Lost;
        builder.current_job = Some(job_id);

        // Not stale by timeout, but the owner is already marked lost.
        let changed = expire_leases(&mut state, &store, 0, 1000, 3).unwrap();
        assert!(changed);
        assert_eq!(state.jobs[&job_id].state, JobState::Ready);
        assert_eq!(state.jobs[&job_id].assigned_to, None);
        assert_eq!(state.builders[&builder_id].current_job, None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn re_registration_releases_previous_job() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);
        let old_generation = builder_generation(&state, builder_id);

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 1;
        state.jobs.insert(job_id, job);

        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let info = register_builder(
            &mut state,
            &store,
            BuilderRegistration {
                name: "test-builder".to_string(),
                hostname: "test-host".to_string(),
                architecture: "x86_64".to_string(),
                target_architecture: "x86_64".to_string(),
                secondary_architectures: Vec::new(),
                capacity: 1,
                labels: Vec::new(),
                token: None,
            },
            5,
        )
        .unwrap();

        assert_eq!(info.id, builder_id);
        assert_eq!(info.generation, old_generation + 1);
        assert_eq!(info.current_job, None);
        assert_eq!(state.builders[&builder_id].state, BuilderState::Online);
        assert_eq!(state.jobs[&job_id].state, JobState::Ready);
        assert_eq!(state.jobs[&job_id].assigned_to, None);
        assert_eq!(state.jobs[&job_id].started_at, None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_generation_and_attempt_are_fenced() {
        use ikubuilder_protocol::{ArtifactMeta, JobCompletion};

        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);
        let old_generation = builder_generation(&state, builder_id);
        let artifact = test_artifact("foo", "1.2", 3, "x86_64");

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.2-3"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 2;
        job.spec.artifacts = vec![artifact.clone()];
        state.jobs.insert(job_id, job);
        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let info = register_builder(
            &mut state,
            &store,
            BuilderRegistration {
                name: "test-builder".to_string(),
                hostname: "test-host".to_string(),
                architecture: "x86_64".to_string(),
                target_architecture: "x86_64".to_string(),
                secondary_architectures: Vec::new(),
                capacity: 1,
                labels: Vec::new(),
                token: None,
            },
            5,
        )
        .unwrap();
        assert_eq!(info.generation, old_generation + 1);
        assert_eq!(state.jobs[&job_id].state, JobState::Ready);

        // A stale process is told to stop and cannot claim or heartbeat.
        let cancel = heartbeat(
            &mut state,
            &store,
            builder_id,
            old_generation,
            Some(job_id),
            6,
        )
        .unwrap();
        assert!(cancel);
        assert!(claim(&mut state, &store, builder_id, old_generation, 6, 3).is_err());
        assert_eq!(state.jobs[&job_id].state, JobState::Ready);

        let claimed = claim(&mut state, &store, builder_id, info.generation, 6, 3)
            .unwrap()
            .expect("new generation claims the released job");
        assert_eq!(claimed.id, job_id);
        assert_eq!(claimed.attempts, 3);
        assert_eq!(state.jobs[&job_id].assigned_to, Some(builder_id));

        let fixture = dir.join("fixture.hpkg");
        write_test_hpkg(&fixture, "foo", "1.2", 3, "x86_64");
        let bytes = std::fs::read(&fixture).unwrap();
        let sha256 = util::sha256_file(&fixture).unwrap();
        let size = bytes.len() as u64;
        store
            .store_staged_artifact(job_id, 3, &artifact.hpkg_name, &bytes)
            .unwrap();
        // An upload from the old attempt has its own staging path.
        store
            .store_staged_artifact(job_id, 2, &artifact.hpkg_name, b"stale")
            .unwrap();
        assert_ne!(
            store
                .staged_artifact_path(job_id, 2, &artifact.hpkg_name)
                .unwrap(),
            store
                .staged_artifact_path(job_id, 3, &artifact.hpkg_name)
                .unwrap()
        );

        let completion = |builder_generation: u64, attempt: u32| JobCompletion {
            builder_id,
            success: true,
            error: None,
            artifacts: vec![ArtifactMeta {
                hpkg_name: artifact.hpkg_name.clone(),
                sha256: sha256.clone(),
                size,
            }],
            duration_secs: 1,
            builder_generation,
            attempt,
        };

        // Old process cannot complete with the stale generation.
        assert!(complete(
            &mut state,
            &store,
            builder_id,
            job_id,
            completion(old_generation, 3),
            10,
        )
        .is_err());
        // Current generation cannot complete a stale attempt.
        assert!(complete(
            &mut state,
            &store,
            builder_id,
            job_id,
            completion(info.generation, 2),
            10,
        )
        .is_err());
        assert_eq!(state.jobs[&job_id].state, JobState::Assigned);

        complete(
            &mut state,
            &store,
            builder_id,
            job_id,
            completion(info.generation, 3),
            10,
        )
        .unwrap();
        assert_eq!(state.jobs[&job_id].state, JobState::Succeeded);
        assert!(store.artifact_path(&artifact.hpkg_name).unwrap().is_file());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_heartbeat_does_not_rewedge_builder_on_terminal_job() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut job = make_job("foo", JobState::Succeeded, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        state.jobs.insert(job_id, job);

        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let generation = builder_generation(&state, builder_id);
        let cancel =
            heartbeat(&mut state, &store, builder_id, generation, Some(job_id), 10).unwrap();
        assert!(!cancel);
        assert_eq!(state.builders[&builder_id].current_job, None);
        assert_eq!(state.builders[&builder_id].state, BuilderState::Online);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn heartbeat_without_job_clears_stale_terminal_job() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut job = make_job("foo", JobState::Failed, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        state.jobs.insert(job_id, job);

        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let generation = builder_generation(&state, builder_id);
        let cancel = heartbeat(&mut state, &store, builder_id, generation, None, 10).unwrap();
        assert!(!cancel);
        assert_eq!(state.builders[&builder_id].current_job, None);
        assert_eq!(state.builders[&builder_id].state, BuilderState::Online);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn claim_recovers_from_stale_current_job() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut old_job = make_job("foo", JobState::Succeeded, &[], &["foo-1.0"]);
        old_job.assigned_to = Some(builder_id);
        let old_job_id = old_job.id;
        state.jobs.insert(old_job_id, old_job);

        let new_job = make_job("bar", JobState::Ready, &[], &["bar-1.0"]);
        let new_job_id = new_job.id;
        state.jobs.insert(new_job_id, new_job);

        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(old_job_id);

        let generation = builder_generation(&state, builder_id);
        let claimed = claim(&mut state, &store, builder_id, generation, 10, 3).unwrap();
        assert_eq!(claimed.unwrap().id, new_job_id);
        assert_eq!(state.builders[&builder_id].current_job, Some(new_job_id));
        assert_eq!(state.jobs[&new_job_id].state, JobState::Assigned);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn claim_requeues_abandoned_active_job_instead_of_wedging_builder() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 1;
        job.started_at = Some(0);
        state.jobs.insert(job_id, job);

        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let generation = builder_generation(&state, builder_id);
        let claimed = claim(&mut state, &store, builder_id, generation, 10, 3).unwrap();
        assert_eq!(claimed.unwrap().id, job_id);
        assert_eq!(state.jobs[&job_id].state, JobState::Assigned);
        assert_eq!(state.jobs[&job_id].attempts, 2);
        assert_eq!(state.builders[&builder_id].current_job, Some(job_id));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn claim_fails_abandoned_job_after_max_attempts_and_loses_dependents() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 3;
        state.jobs.insert(job_id, job);
        let dependent = make_job("bar", JobState::Blocked, &["foo-1.0"], &["bar-1.0"]);
        let dependent_id = dependent.id;
        state.jobs.insert(dependent_id, dependent);

        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let generation = builder_generation(&state, builder_id);
        let claimed = claim(&mut state, &store, builder_id, generation, 10, 3).unwrap();
        assert!(claimed.is_none());
        assert_eq!(state.jobs[&job_id].state, JobState::Failed);
        assert_eq!(state.jobs[&dependent_id].state, JobState::Lost);
        assert_eq!(state.builders[&builder_id].current_job, None);
        assert_eq!(state.builders[&builder_id].state, BuilderState::Online);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn completion_validates_and_publishes_staged_artifact() {
        use ikubuilder_protocol::{ArtifactMeta, JobCompletion};

        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);
        let artifact = test_artifact("foo", "1.2", 3, "x86_64");

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.2-3"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 1;
        job.spec.artifacts = vec![artifact.clone()];
        state.jobs.insert(job_id, job);
        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let fixture = dir.join("fixture.hpkg");
        write_test_hpkg(&fixture, "foo", "1.2", 3, "x86_64");
        let bytes = std::fs::read(&fixture).unwrap();
        let sha256 = util::sha256_file(&fixture).unwrap();
        let size = bytes.len() as u64;
        let generation = builder_generation(&state, builder_id);
        store
            .store_staged_artifact(job_id, 1, &artifact.hpkg_name, &bytes)
            .unwrap();

        complete(
            &mut state,
            &store,
            builder_id,
            job_id,
            JobCompletion {
                builder_id,
                success: true,
                error: None,
                artifacts: vec![ArtifactMeta {
                    hpkg_name: artifact.hpkg_name.clone(),
                    sha256,
                    size,
                }],
                duration_secs: 1,
                builder_generation: generation,
                attempt: 1,
            },
            10,
        )
        .unwrap();

        assert_eq!(state.jobs[&job_id].state, JobState::Succeeded);
        assert!(store.artifact_path(&artifact.hpkg_name).unwrap().is_file());
        assert!(!store.staging_dir.join(job_id.to_string()).exists());
        assert!(state.is_available("x86_64", "foo-1.2-3"));
        assert!(!state.is_available("riscv64", "foo-1.2-3"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn completion_rejects_missing_artifact_metadata() {
        use ikubuilder_protocol::JobCompletion;

        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);
        let artifact = test_artifact("foo", "1.2", 3, "x86_64");

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.2-3"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 1;
        job.spec.artifacts = vec![artifact.clone()];
        state.jobs.insert(job_id, job);
        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        let fixture = dir.join("fixture.hpkg");
        write_test_hpkg(&fixture, "foo", "1.2", 3, "x86_64");
        let bytes = std::fs::read(&fixture).unwrap();
        let generation = builder_generation(&state, builder_id);
        store
            .store_staged_artifact(job_id, 1, &artifact.hpkg_name, &bytes)
            .unwrap();

        complete(
            &mut state,
            &store,
            builder_id,
            job_id,
            JobCompletion {
                builder_id,
                success: true,
                error: None,
                artifacts: Vec::new(),
                duration_secs: 1,
                builder_generation: generation,
                attempt: 1,
            },
            10,
        )
        .unwrap();

        assert_eq!(state.jobs[&job_id].state, JobState::Failed);
        assert!(state.jobs[&job_id]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("missing artifact metadata"));
        assert!(!store.artifact_path(&artifact.hpkg_name).unwrap().exists());
        assert!(!store.staging_dir.join(job_id.to_string()).exists());
        assert!(!state.is_available("x86_64", "foo-1.2-3"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn completion_rejects_invalid_hpkg_and_checksum_mismatch() {
        use ikubuilder_protocol::{ArtifactMeta, JobCompletion};

        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);
        let artifact = test_artifact("foo", "1.2", 3, "x86_64");

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.2-3"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 1;
        job.spec.artifacts = vec![artifact.clone()];
        state.jobs.insert(job_id, job);
        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job_id);

        // A well-formed upload with mismatched metadata is rejected before it
        // can enter the canonical package store.
        let fixture = dir.join("fixture.hpkg");
        write_test_hpkg(&fixture, "foo", "1.2", 3, "x86_64");
        let bytes = std::fs::read(&fixture).unwrap();
        let size = bytes.len() as u64;
        let generation = builder_generation(&state, builder_id);
        store
            .store_staged_artifact(job_id, 1, &artifact.hpkg_name, &bytes)
            .unwrap();

        complete(
            &mut state,
            &store,
            builder_id,
            job_id,
            JobCompletion {
                builder_id,
                success: true,
                error: None,
                artifacts: vec![ArtifactMeta {
                    hpkg_name: artifact.hpkg_name.clone(),
                    sha256: "0".repeat(64),
                    size,
                }],
                duration_secs: 1,
                builder_generation: generation,
                attempt: 1,
            },
            10,
        )
        .unwrap();

        assert_eq!(state.jobs[&job_id].state, JobState::Failed);
        assert!(state.jobs[&job_id]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("checksum mismatch"));
        assert!(!store.artifact_path(&artifact.hpkg_name).unwrap().exists());

        // Invalid package bytes fail hpkg parsing even if the hash matches.
        let job2 = make_job("bar", JobState::Running, &[], &["bar-1.2-3"]);
        let job2_id = job2.id;
        let artifact2 = test_artifact("bar", "1.2", 3, "x86_64");
        let mut job2 = job2;
        job2.assigned_to = Some(builder_id);
        job2.attempts = 1;
        job2.spec.artifacts = vec![artifact2.clone()];
        state.jobs.insert(job2_id, job2);
        let builder = state.builders.get_mut(&builder_id).unwrap();
        builder.state = BuilderState::Busy;
        builder.current_job = Some(job2_id);

        let garbage = b"not a haiku package";
        let garbage_path = dir.join("garbage.hpkg");
        std::fs::write(&garbage_path, garbage).unwrap();
        let garbage_sha = util::sha256_file(&garbage_path).unwrap();
        let generation = builder_generation(&state, builder_id);
        store
            .store_staged_artifact(job2_id, 1, &artifact2.hpkg_name, garbage)
            .unwrap();

        complete(
            &mut state,
            &store,
            builder_id,
            job2_id,
            JobCompletion {
                builder_id,
                success: true,
                error: None,
                artifacts: vec![ArtifactMeta {
                    hpkg_name: artifact2.hpkg_name.clone(),
                    sha256: garbage_sha,
                    size: garbage.len() as u64,
                }],
                duration_secs: 1,
                builder_generation: generation,
                attempt: 1,
            },
            11,
        )
        .unwrap();

        assert_eq!(state.jobs[&job2_id].state, JobState::Failed);
        assert!(state.jobs[&job2_id]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("invalid hpkg"));
        assert!(!store.artifact_path(&artifact2.hpkg_name).unwrap().exists());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lost_builder_exceeding_attempts_fails_job_and_dependents() {
        let (store, dir) = test_store();
        let mut state = State::default();
        let builder_id = register_test_builder(&mut state, &store, 0);

        let mut job = make_job("foo", JobState::Running, &[], &["foo-1.0"]);
        let job_id = job.id;
        job.assigned_to = Some(builder_id);
        job.attempts = 3;
        state.jobs.insert(job_id, job);

        let dependent = make_job("bar", JobState::Blocked, &["foo-1.0"], &["bar-1.0"]);
        let dependent_id = dependent.id;
        state.jobs.insert(dependent_id, dependent);

        let changed = expire_leases(&mut state, &store, 100, 10, 3).unwrap();
        assert!(changed);
        assert_eq!(state.jobs[&job_id].state, JobState::Failed);
        assert_eq!(state.jobs[&dependent_id].state, JobState::Lost);

        let _ = std::fs::remove_dir_all(dir);
    }
}
