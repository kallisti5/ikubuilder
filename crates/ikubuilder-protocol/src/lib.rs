//! Wire protocol shared by `ikubuilder-buildmaster` and `ikubuilder-builder`.
//!
//! The buildmaster is a long-running server. Builders are *pull-based*: they
//! register, claim jobs, stream logs, upload artifacts and report completion.
//! This replaces the original model where the master SSHed into builders and
//! where a shell loop restarted the whole process for every buildrun.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Version of the HTTP API.
pub const API_VERSION: u32 = 1;

/// Builder registration payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuilderRegistration {
    pub name: String,
    #[serde(default)]
    pub hostname: String,
    pub architecture: String,
    pub target_architecture: String,
    #[serde(default)]
    pub secondary_architectures: Vec<String>,
    #[serde(default = "default_capacity")]
    pub capacity: u32,
    #[serde(default)]
    pub labels: Vec<String>,
    /// Optional shared secret. The server may also authenticate via a header.
    #[serde(default)]
    pub token: Option<String>,
}

fn default_capacity() -> u32 {
    1
}

/// The server-side view of a builder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuilderInfo {
    pub id: Uuid,
    pub name: String,
    pub hostname: String,
    pub architecture: String,
    pub target_architecture: String,
    pub secondary_architectures: Vec<String>,
    pub capacity: u32,
    pub labels: Vec<String>,
    pub registered_at: u64,
    pub last_seen: u64,
    pub state: BuilderState,
    pub current_job: Option<Uuid>,
    pub completed_jobs: u64,
    pub failed_jobs: u64,
    /// Incremented on every registration. Requests from an older generation
    /// are fenced off so a stale agent process cannot interfere with the
    /// current one.
    #[serde(default)]
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuilderState {
    Online,
    Busy,
    Offline,
    Lost,
}

impl BuilderState {
    pub fn is_available(self) -> bool {
        matches!(self, BuilderState::Online)
    }
}

/// A package produced by a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactSpec {
    pub name: String,
    pub version: String,
    pub versioned_name: String,
    pub hpkg_name: String,
    pub architecture: String,
    pub extension: String,
}

/// A reference to a package that a builder may need to download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageRef {
    pub versioned_name: String,
    pub hpkg_name: String,
    #[serde(default)]
    pub present: bool,
}

/// Base system packages exposed by the buildmaster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPackagesResponse {
    /// Package and dependency-info filenames present in the buildmaster's
    /// configured system package directory.
    pub packages: Vec<String>,
}

/// The build specification sent to a builder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSpec {
    pub port_id: String,
    pub port_name: String,
    pub version: String,
    pub revision: u32,
    pub category: String,
    /// Path relative to the ports tree root.
    pub recipe_path: String,
    pub target_architecture: String,
    pub secondary_architecture: Option<String>,
    /// Git revision of the ports tree this job was planned against.
    #[serde(default)]
    pub tree_revision: Option<String>,
    pub artifacts: Vec<ArtifactSpec>,
    /// Packages that must be downloaded before building.
    #[serde(default)]
    pub dependencies: Vec<PackageRef>,
    /// Versioned package names produced by this job.
    pub produces: Vec<String>,
    /// Versioned package names this job needs from other jobs.
    pub missing: Vec<String>,
    /// Versioned package names already available.
    pub present: Vec<String>,
}

/// Lifecycle state of a build job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    /// Waiting for dependencies.
    Blocked,
    /// All dependencies are available; can be claimed.
    Ready,
    /// Claimed by a builder.
    Assigned,
    /// Builder reported that it started.
    Running,
    Succeeded,
    Failed,
    /// A dependency failed, so this job can never run.
    Lost,
    Skipped,
    /// The build stopped producing log output and was terminated.
    Stalled,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Succeeded
                | JobState::Failed
                | JobState::Lost
                | JobState::Skipped
                | JobState::Stalled
        )
    }

    pub fn is_active(self) -> bool {
        matches!(self, JobState::Assigned | JobState::Running)
    }
}

/// A build job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildJob {
    pub id: Uuid,
    pub spec: JobSpec,
    pub state: JobState,
    pub created_at: u64,
    pub updated_at: u64,
    pub started_at: Option<u64>,
    pub finished_at: Option<u64>,
    pub assigned_to: Option<Uuid>,
    pub attempts: u32,
    pub error: Option<String>,
    pub log_lines: u64,
    /// Last time the builder sent log output for this job.
    #[serde(default)]
    pub last_log_at: Option<u64>,
}

impl BuildJob {
    pub fn new(spec: JobSpec, state: JobState, now: u64) -> Self {
        BuildJob {
            id: Uuid::new_v4(),
            spec,
            state,
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: None,
            assigned_to: None,
            attempts: 0,
            error: None,
            log_lines: 0,
            last_log_at: None,
        }
    }
}

/// Claim request sent by a builder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimRequest {
    pub builder_id: Uuid,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub builder_generation: u64,
}

/// Claim response. `job` is `None` if there is no work available.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimResponse {
    pub job: Option<BuildJob>,
}

/// Heartbeat request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Heartbeat {
    pub builder_id: Uuid,
    pub current_job: Option<Uuid>,
    #[serde(default)]
    pub builder_generation: u64,
}

/// Heartbeat response, allowing the server to ask a builder to cancel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    pub cancel: bool,
}

/// A chunk of build log output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogChunk {
    pub sequence: u64,
    pub lines: Vec<String>,
}

/// Metadata for an uploaded package.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactMeta {
    pub hpkg_name: String,
    pub sha256: String,
    pub size: u64,
}

/// Report that a job has completed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobCompletion {
    pub builder_id: Uuid,
    pub success: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactMeta>,
    pub duration_secs: u64,
    #[serde(default)]
    pub builder_generation: u64,
    /// Job attempt the completion applies to. Prevents a stale builder
    /// attempt from completing a newer assignment of the same job.
    #[serde(default)]
    pub attempt: u32,
}

/// A request to enqueue work.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueRequest {
    pub mode: EnqueueMode,
    #[serde(default)]
    pub ports: Vec<String>,
    /// Target architectures to plan for. Empty means all known architectures.
    #[serde(default)]
    pub architectures: Vec<String>,
    /// Git revision the request was made for, if any.
    #[serde(default)]
    pub revision: Option<String>,
    /// Rebuild even if packages already exist.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnqueueMode {
    /// Build the explicitly listed ports and their dependencies.
    Ports,
    /// Build every active port.
    Everything,
    /// Build ports changed since the last processed revision.
    Changed,
    /// Only regenerate the package repository from existing packages.
    Repository,
}

/// Response to an enqueue request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueResponse {
    pub run_id: Uuid,
    pub jobs: usize,
    pub skipped: Vec<SkippedPort>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedPort {
    pub port: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    pub reason: String,
}

/// Aggregate counters for the dashboard.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobCounts {
    pub blocked: usize,
    pub ready: usize,
    pub assigned: usize,
    pub running: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub lost: usize,
    pub skipped: usize,
    #[serde(default)]
    pub stalled: usize,
    pub total: usize,
}

/// Public server status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerStatus {
    pub api_version: u32,
    pub version: String,
    pub started_at: u64,
    pub now: u64,
    pub architecture: String,
    pub target_architecture: String,
    /// All target architectures known to this server, sorted.
    #[serde(default)]
    pub architectures: Vec<String>,
    pub ports_tree_head: String,
    pub ports_tree_origin: String,
    pub build_status: String,
    pub counts: JobCounts,
    #[serde(default)]
    pub counts_by_architecture: BTreeMap<String, JobCounts>,
    pub builders: Vec<BuilderInfo>,
    pub jobs: Vec<BuildJob>,
}

/// A generic API error body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

impl ApiError {
    pub fn new(error: impl Into<String>) -> Self {
        ApiError {
            error: error.into(),
        }
    }
}

/// A build run groups the jobs created by one enqueue request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildRun {
    pub id: Uuid,
    pub mode: EnqueueMode,
    pub created_at: u64,
    /// Monotonic enqueue order within this buildmaster instance. Used to pick
    /// the newest successful `changed` run without relying on UUID ordering.
    #[serde(default)]
    pub sequence: u64,
    pub finished_at: Option<u64>,
    pub revision: Option<String>,
    /// Target architectures planned by this run.
    #[serde(default)]
    pub architectures: Vec<String>,
    pub job_ids: Vec<Uuid>,
}
