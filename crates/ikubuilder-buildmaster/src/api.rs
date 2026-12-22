//! HTTP API for the buildmaster.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use ikubuilder_core::architecture::Arch;
use ikubuilder_core::config::Config;
use ikubuilder_core::platform::Platform;
use ikubuilder_core::port::PortOptions;
use ikubuilder_core::repository::Repository;
use ikubuilder_core::util;
use ikubuilder_protocol::{
    ApiError, ArtifactMeta, BuilderInfo, BuilderRegistration, ClaimRequest, ClaimResponse,
    EnqueueMode, EnqueueRequest, EnqueueResponse, Heartbeat, HeartbeatResponse, JobCompletion,
    LogChunk, ServerStatus, SkippedPort, SystemPackagesResponse,
};
use serde::Deserialize;
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::scheduler;
use crate::state::{State as ServerState, Store};

pub type SharedRepository = Arc<RwLock<Arc<Repository>>>;

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub state: Arc<RwLock<ServerState>>,
    pub repositories: Arc<RwLock<BTreeMap<String, SharedRepository>>>,
    pub base_config: Config,
    pub base_platform: Platform,
    pub configured_architectures: Vec<String>,
    pub default_architecture: String,
    pub system_packages_root: Option<PathBuf>,
    pub token: Option<String>,
    pub version: String,
    pub max_attempts: u32,
}

fn build_repository(
    base_config: &Config,
    base_platform: &Platform,
    system_packages_root: Option<&FsPath>,
    architecture: &str,
    default_architecture: &str,
) -> ikubuilder_core::Result<Repository> {
    let architecture = architecture.to_ascii_lowercase();
    let mut config = base_config.clone();
    config.target_architecture = Some(Arch::new(&architecture));
    if architecture != default_architecture {
        config.secondary_target_architectures.clear();
    }
    let mut platform = base_platform.clone();
    platform.target_architecture = Arch::new(&architecture);
    if architecture != default_architecture {
        platform.secondary_target_architectures.clear();
    }
    platform.system_packages_directory = system_packages_root.map(|root| root.join(&architecture));
    Repository::scan(
        config,
        platform,
        PortOptions {
            jobs: 1,
            quiet: true,
        },
    )
}

impl AppState {
    pub(crate) async fn ensure_repository(
        &self,
        architecture: &str,
    ) -> Result<SharedRepository, ApiFailure> {
        let architecture = architecture.trim().to_ascii_lowercase();
        validate_architecture(&architecture)?;
        if let Some(shared) = self.repositories.read().await.get(&architecture).cloned() {
            return Ok(shared);
        }
        self.store.ensure_architecture_repository(&architecture)?;

        let base_config = self.base_config.clone();
        let base_platform = self.base_platform.clone();
        let system_packages_root = self.system_packages_root.clone();
        let default_architecture = self.default_architecture.clone();
        let arch_for_task = architecture.clone();
        let repository = tokio::task::spawn_blocking(move || {
            build_repository(
                &base_config,
                &base_platform,
                system_packages_root.as_deref(),
                &arch_for_task,
                &default_architecture,
            )
        })
        .await
        .map_err(|error| {
            ApiFailure::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("scanning repository for {architecture}: {error}"),
            )
        })??;

        let shared = Arc::new(RwLock::new(Arc::new(repository)));
        let mut repositories = self.repositories.write().await;
        if let Some(existing) = repositories.get(&architecture).cloned() {
            return Ok(existing);
        }
        repositories.insert(architecture, shared.clone());
        Ok(shared)
    }

    pub(crate) async fn repository_for(
        &self,
        architecture: &str,
    ) -> Result<Arc<Repository>, ApiFailure> {
        let shared = self.ensure_repository(architecture).await?;
        let repository = shared.read().await.clone();
        Ok(repository)
    }

    pub(crate) async fn known_architectures(&self) -> Vec<String> {
        let mut architectures: BTreeSet<String> = self
            .configured_architectures
            .iter()
            .map(|architecture| architecture.to_ascii_lowercase())
            .collect();
        if !self.default_architecture.is_empty() {
            architectures.insert(self.default_architecture.to_ascii_lowercase());
        }
        {
            let state = self.state.read().await;
            for builder in state.builders.values() {
                if !builder.target_architecture.is_empty() {
                    architectures.insert(builder.target_architecture.to_ascii_lowercase());
                }
            }
        }
        {
            let repositories = self.repositories.read().await;
            for architecture in repositories.keys() {
                architectures.insert(architecture.clone());
            }
        }
        architectures.into_iter().collect()
    }
}

/// The axum application.
pub fn router(app: AppState, mcp_enabled: bool) -> Router {
    let mut router = Router::new()
        .route("/", get(index))
        .route("/healthz", get(healthz))
        .route("/api/v1/status", get(status))
        .route("/api/v1/builders", get(list_builders))
        .route("/api/v1/builders/register", post(register))
        .route("/api/v1/builders/{id}/heartbeat", post(heartbeat))
        .route("/api/v1/jobs", get(list_jobs))
        .route("/api/v1/jobs/claim", post(claim))
        .route("/api/v1/jobs/{id}/log", get(get_log).post(append_log))
        .route("/api/v1/jobs/{id}/artifacts/{name}", put(upload_artifact))
        .route("/api/v1/packages/{name}", get(get_package))
        .route("/api/v1/jobs/{id}/complete", post(complete))
        .route("/api/v1/system-packages", get(list_system_packages))
        .route("/api/v1/enqueue", post(enqueue));
    if mcp_enabled {
        router = router.route("/mcp", post(crate::mcp::handle_mcp));
    }
    router
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024))
        .with_state(app)
}

/// A handler error.
#[derive(Debug)]
pub(crate) struct ApiFailure {
    pub(crate) status: StatusCode,
    pub(crate) message: String,
}

impl ApiFailure {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        ApiFailure {
            status,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        ApiFailure::new(StatusCode::BAD_REQUEST, message)
    }

    fn unauthorized() -> Self {
        ApiFailure::new(StatusCode::UNAUTHORIZED, "invalid or missing token")
    }
}

impl IntoResponse for ApiFailure {
    fn into_response(self) -> Response {
        (self.status, Json(ApiError::new(self.message))).into_response()
    }
}

impl From<ikubuilder_core::Error> for ApiFailure {
    fn from(value: ikubuilder_core::Error) -> Self {
        ApiFailure::new(StatusCode::INTERNAL_SERVER_ERROR, value.to_string())
    }
}

impl From<serde_json::Error> for ApiFailure {
    fn from(value: serde_json::Error) -> Self {
        ApiFailure::new(StatusCode::INTERNAL_SERVER_ERROR, value.to_string())
    }
}

impl From<tokio::task::JoinError> for ApiFailure {
    fn from(value: tokio::task::JoinError) -> Self {
        ApiFailure::new(StatusCode::INTERNAL_SERVER_ERROR, value.to_string())
    }
}

pub(crate) fn authorize(
    app: &AppState,
    headers: &HeaderMap,
    body_token: Option<&str>,
) -> Result<(), ApiFailure> {
    let Some(expected) = &app.token else {
        return Ok(());
    };
    if let Some(header) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        if let Some(token) = header.strip_prefix("Bearer ") {
            if token == expected {
                return Ok(());
            }
        }
    }
    if let Some(token) = headers
        .get("x-ikubuilder-token")
        .and_then(|value| value.to_str().ok())
    {
        if token == expected {
            return Ok(());
        }
    }
    if let Some(token) = body_token {
        if token == expected {
            return Ok(());
        }
    }
    Err(ApiFailure::unauthorized())
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../assets/index.html"))
}

async fn healthz() -> &'static str {
    "ok"
}

async fn status(State(app): State<AppState>) -> Json<ServerStatus> {
    let architectures = app.known_architectures().await;
    let state = app.state.read().await;
    Json(state.status(
        &app.version,
        app.base_platform.architecture.as_str(),
        &app.default_architecture,
        &architectures,
        util::now_secs(),
    ))
}

async fn list_builders(State(app): State<AppState>) -> Json<Vec<BuilderInfo>> {
    let state = app.state.read().await;
    Json(state.builders.values().cloned().collect())
}

async fn list_jobs(State(app): State<AppState>) -> Json<Vec<ikubuilder_protocol::BuildJob>> {
    let state = app.state.read().await;
    Json(state.jobs.values().cloned().collect())
}

async fn register(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(registration): Json<BuilderRegistration>,
) -> Result<Json<BuilderInfo>, ApiFailure> {
    authorize(&app, &headers, registration.token.as_deref())?;
    let info = {
        let mut state = app.state.write().await;
        scheduler::register_builder(&mut state, &app.store, registration, util::now_secs())?
    };
    if !info.target_architecture.is_empty() {
        app.store
            .ensure_architecture_repository(&info.target_architecture)?;
    }
    Ok(Json(info))
}

async fn heartbeat(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(heartbeat): Json<Heartbeat>,
) -> Result<Json<HeartbeatResponse>, ApiFailure> {
    authorize(&app, &headers, None)?;
    if heartbeat.builder_id != id {
        return Err(ApiFailure::bad_request("builder id mismatch"));
    }
    let mut state = app.state.write().await;
    let cancel = scheduler::heartbeat(
        &mut state,
        &app.store,
        id,
        heartbeat.builder_generation,
        heartbeat.current_job,
        util::now_secs(),
    )?;
    Ok(Json(HeartbeatResponse { cancel }))
}

async fn claim(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ClaimRequest>,
) -> Result<Json<ClaimResponse>, ApiFailure> {
    authorize(&app, &headers, None)?;
    let mut state = app.state.write().await;
    let job = scheduler::claim(
        &mut state,
        &app.store,
        request.builder_id,
        request.builder_generation,
        util::now_secs(),
        app.max_attempts,
    )?;
    Ok(Json(ClaimResponse { job }))
}

async fn append_log(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(chunk): Json<LogChunk>,
) -> Result<StatusCode, ApiFailure> {
    authorize(&app, &headers, None)?;
    let mut state = app.state.write().await;
    scheduler::append_log(
        &mut state,
        &app.store,
        id,
        chunk.sequence,
        chunk.lines,
        util::now_secs(),
    )?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_log(State(app): State<AppState>, Path(id): Path<Uuid>) -> String {
    app.store.read_log(id)
}

#[derive(Debug, Deserialize)]
struct SystemPackagesQuery {
    architecture: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PackageQuery {
    architecture: Option<String>,
}

fn validate_architecture(architecture: &str) -> Result<(), ApiFailure> {
    if architecture.is_empty()
        || architecture.contains('/')
        || architecture.contains('\\')
        || architecture == "."
        || architecture == ".."
    {
        return Err(ApiFailure::bad_request(format!(
            "invalid architecture '{}'",
            architecture
        )));
    }
    Ok(())
}

async fn system_packages_directory(
    app: &AppState,
    architecture: Option<&str>,
) -> Result<Option<PathBuf>, ApiFailure> {
    let Some(root) = &app.system_packages_root else {
        return Ok(None);
    };
    let architecture = architecture.unwrap_or(&app.default_architecture);
    validate_architecture(architecture)?;
    Ok(Some(root.join(architecture)))
}

async fn list_system_packages(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SystemPackagesQuery>,
) -> Result<Json<SystemPackagesResponse>, ApiFailure> {
    authorize(&app, &headers, None)?;
    let Some(directory) = system_packages_directory(&app, query.architecture.as_deref()).await?
    else {
        return Ok(Json(SystemPackagesResponse {
            packages: Vec::new(),
        }));
    };
    let mut entries = tokio::fs::read_dir(&directory).await.map_err(|error| {
        ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "reading system packages directory {}: {}",
                directory.display(),
                error
            ),
        )
    })?;
    let mut packages = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(|error| {
        ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "reading system packages directory {}: {}",
                directory.display(),
                error
            ),
        )
    })? {
        let name = entry.file_name().to_string_lossy().to_string();
        if !(name.ends_with(".hpkg") || name.ends_with(".DependencyInfo")) {
            continue;
        }
        let metadata = entry.metadata().await.map_err(|error| {
            ApiFailure::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "reading system package {}: {}",
                    entry.path().display(),
                    error
                ),
            )
        })?;
        if metadata.is_file() {
            packages.push(name);
        }
    }
    packages.sort();
    Ok(Json(SystemPackagesResponse { packages }))
}

async fn get_package(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(query): Query<PackageQuery>,
) -> Result<Response, ApiFailure> {
    authorize(&app, &headers, None)?;
    let requested_architecture = query
        .architecture
        .as_deref()
        .unwrap_or(&app.default_architecture);
    let artifact = app.store.artifact_path_for(&name, requested_architecture)?;
    let path = if artifact.is_file() {
        artifact
    } else if let Some(directory) =
        system_packages_directory(&app, query.architecture.as_deref()).await?
    {
        let system_path = directory.join(&name);
        if system_path.is_file() {
            system_path
        } else {
            return Err(ApiFailure::new(
                StatusCode::NOT_FOUND,
                format!("package {} not found", name),
            ));
        }
    } else {
        return Err(ApiFailure::new(
            StatusCode::NOT_FOUND,
            format!("package {} not found", name),
        ));
    };
    let bytes = tokio::fs::read(&path).await.map_err(|error| {
        ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("reading package {}: {}", name, error),
        )
    })?;
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
        bytes,
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct JobActorQuery {
    builder_id: Uuid,
    builder_generation: u64,
    attempt: u32,
}

async fn upload_artifact(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path((id, name)): Path<(Uuid, String)>,
    Query(actor): Query<JobActorQuery>,
    body: Bytes,
) -> Result<Json<ArtifactMeta>, ApiFailure> {
    authorize(&app, &headers, None)?;

    let (artifact, attempt) = {
        let state = app.state.read().await;
        let builder = state.builders.get(&actor.builder_id).ok_or_else(|| {
            ApiFailure::new(
                StatusCode::CONFLICT,
                format!("unknown builder {}", actor.builder_id),
            )
        })?;
        if builder.generation != actor.builder_generation {
            return Err(ApiFailure::new(
                StatusCode::CONFLICT,
                "stale builder generation",
            ));
        }
        let job = state.jobs.get(&id).ok_or_else(|| {
            ApiFailure::new(StatusCode::NOT_FOUND, format!("job {} not found", id))
        })?;
        if !job.state.is_active() {
            return Err(ApiFailure::bad_request(format!("job {} is not active", id)));
        }
        if job.assigned_to != Some(actor.builder_id) {
            return Err(ApiFailure::new(
                StatusCode::CONFLICT,
                "job is not assigned to this builder",
            ));
        }
        if job.attempts != actor.attempt {
            return Err(ApiFailure::new(StatusCode::CONFLICT, "stale job attempt"));
        }
        let artifact = job
            .spec
            .artifacts
            .iter()
            .find(|artifact| artifact.hpkg_name == name)
            .cloned()
            .ok_or_else(|| {
                ApiFailure::bad_request(format!("artifact {} is not expected for job {}", name, id))
            })?;
        (artifact, job.attempts)
    };

    let path = app.store.store_staged_artifact(id, attempt, &name, &body)?;
    let validation_path = path.clone();
    let checked = tokio::task::spawn_blocking(move || -> Result<(String, u64), String> {
        crate::artifact::validate_hpkg(&validation_path, &artifact)
            .map_err(|error| error.to_string())?;
        let sha256 = util::sha256_file(&validation_path).map_err(|error| error.to_string())?;
        let size = std::fs::metadata(&validation_path)
            .map_err(|error| error.to_string())?
            .len();
        Ok((sha256, size))
    })
    .await?;

    match checked {
        Ok((sha256, size)) => Ok(Json(ArtifactMeta {
            hpkg_name: name,
            sha256,
            size,
        })),
        Err(error) => {
            app.store.discard_staged_artifact(id, attempt, &name)?;
            Err(ApiFailure::bad_request(error))
        }
    }
}

async fn complete(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(completion): Json<JobCompletion>,
) -> Result<StatusCode, ApiFailure> {
    authorize(&app, &headers, None)?;
    let mut state = app.state.write().await;
    scheduler::complete(
        &mut state,
        &app.store,
        completion.builder_id,
        id,
        completion,
        util::now_secs(),
    )?;
    Ok(StatusCode::NO_CONTENT)
}

async fn enqueue(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<EnqueueRequest>,
) -> Result<Json<EnqueueResponse>, ApiFailure> {
    authorize(&app, &headers, None)?;
    Ok(Json(enqueue_request(&app, request).await?))
}

async fn resolve_selected_architectures(
    app: &AppState,
    requested: &[String],
) -> Result<Vec<String>, ApiFailure> {
    let known = app.known_architectures().await;
    if requested.is_empty() {
        return Ok(known);
    }
    let known_set: BTreeSet<String> = known.iter().cloned().collect();
    let mut selected = Vec::new();
    for requested_architecture in requested {
        let architecture = requested_architecture.trim().to_ascii_lowercase();
        validate_architecture(&architecture)?;
        if !known_set.contains(&architecture) {
            return Err(ApiFailure::bad_request(format!(
                "unknown architecture '{}'; known architectures: {}",
                requested_architecture,
                known.join(", ")
            )));
        }
        if !selected.contains(&architecture) {
            selected.push(architecture);
        }
    }
    Ok(selected)
}

fn no_matching_ports_response(architecture: Option<String>) -> EnqueueResponse {
    EnqueueResponse {
        run_id: Uuid::new_v4(),
        jobs: 0,
        skipped: vec![SkippedPort {
            port: "<none>".to_string(),
            architecture,
            reason: "no matching ports to build".to_string(),
        }],
    }
}

pub(crate) async fn enqueue_request(
    app: &AppState,
    request: EnqueueRequest,
) -> Result<EnqueueResponse, ApiFailure> {
    if request.mode == EnqueueMode::Repository {
        let mut state = app.state.write().await;
        state.build_status = "repository update requested".to_string();
        app.store.save(&state)?;
        return Ok(EnqueueResponse {
            run_id: Uuid::new_v4(),
            jobs: 0,
            skipped: Vec::new(),
        });
    }

    let architectures = resolve_selected_architectures(app, &request.architectures).await?;
    let processed_revisions = app.state.read().await.processed_revisions.clone();
    let mut planned = Vec::new();
    let mut skipped = Vec::new();
    for architecture in &architectures {
        let repository = app.repository_for(architecture).await?;
        let targets_repository = repository.clone();
        let request_for_targets = request.clone();
        let processed_for_targets = processed_revisions.get(architecture).cloned();
        let (targets, unsupported) = tokio::task::spawn_blocking(move || {
            let targets = scheduler::compute_targets(
                &targets_repository,
                &request_for_targets,
                processed_for_targets.as_deref(),
            )?;
            if request_for_targets.mode != EnqueueMode::Ports {
                return Ok::<_, ikubuilder_core::Error>((targets, Vec::new()));
            }
            let mut supported = Vec::new();
            let mut unsupported = Vec::new();
            for target in targets {
                if targets_repository.is_active_port_target(&target) {
                    supported.push(target);
                } else {
                    unsupported.push(target);
                }
            }
            Ok((supported, unsupported))
        })
        .await??;
        for port in unsupported {
            skipped.push(SkippedPort {
                port,
                architecture: Some(architecture.clone()),
                reason: "port is not buildable on this architecture".to_string(),
            });
        }
        if targets.is_empty() {
            if request.mode == EnqueueMode::Changed {
                // Keep this architecture in the run so a no-op changed run can
                // still advance its baseline without affecting other targets.
                planned.push((repository, Vec::new()));
            }
            continue;
        }

        let plan_repository = repository.clone();
        let log_architecture = architecture.clone();
        let plan = tokio::task::spawn_blocking(move || {
            plan_repository.build_plan_with_progress(&targets, |message| {
                tracing::info!("[{}] {}", log_architecture, message)
            })
        })
        .await??;
        planned.push((repository, plan));
    }

    if planned.is_empty() {
        if request.mode == EnqueueMode::Changed {
            let mut state = app.state.write().await;
            let mutated = scheduler::apply_plans(
                &mut state,
                &app.store,
                Vec::new(),
                &request,
                util::now_secs(),
            )?;
            let mut response = no_matching_ports_response(architectures.first().cloned());
            response.skipped.extend(skipped);
            response.skipped.extend(mutated.skipped);
            return Ok(response);
        }
        if !skipped.is_empty() {
            return Ok(EnqueueResponse {
                run_id: Uuid::new_v4(),
                jobs: 0,
                skipped,
            });
        }
        return Ok(no_matching_ports_response(architectures.first().cloned()));
    }

    let plans: Vec<scheduler::PlannedArchitecture<'_>> = planned
        .iter()
        .map(|(repository, plan)| scheduler::PlannedArchitecture {
            repository: repository.as_ref(),
            plan: plan.clone(),
        })
        .collect();
    let mut state = app.state.write().await;
    let mut response =
        scheduler::apply_plans(&mut state, &app.store, plans, &request, util::now_secs())?;
    response.skipped.extend(skipped);
    Ok(response)
}

/// Spawn the lease-expiry background task.
pub fn spawn_lease_ticker(
    app: AppState,
    heartbeat_timeout: u64,
    max_attempts: u32,
    stall_timeout: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
        loop {
            interval.tick().await;
            let now = util::now_secs();
            let mut state = app.state.write().await;
            let requeued = scheduler::expire_leases(
                &mut state,
                &app.store,
                now,
                heartbeat_timeout,
                max_attempts,
            );
            match requeued {
                Ok(true) => tracing::warn!("requeued jobs from lost builders"),
                Ok(false) => {}
                Err(error) => tracing::error!("lease expiry failed: {}", error),
            }
            match scheduler::expire_stalled_jobs(&mut state, &app.store, now, stall_timeout) {
                Ok(true) => tracing::warn!("marked stalled jobs and stopped their build runs"),
                Ok(false) => {}
                Err(error) => tracing::error!("stall detection failed: {}", error),
            }
        }
    })
}

/// Spawn the periodic ports-tree sync task: pull the configured git
/// checkout, rescan the repository, then enqueue changed ports.
pub fn spawn_tree_sync_ticker(app: AppState, interval_secs: u64) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if interval_secs == 0 {
            tracing::info!("automatic ports-tree sync disabled");
            return;
        }
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            match sync_ports_tree(&app).await {
                Ok(Some(response)) => tracing::info!(
                    "automatic changed build enqueued {} job(s), skipped {} port(s)",
                    response.jobs,
                    response.skipped.len()
                ),
                Ok(None) => {}
                Err(error) => {
                    tracing::error!("automatic ports-tree sync failed: {}", error.message)
                }
            }
        }
    })
}

async fn sync_ports_tree(app: &AppState) -> Result<Option<EnqueueResponse>, ApiFailure> {
    let tree = app.base_config.tree_path.clone();
    if !tree.join(".git").exists() {
        tracing::debug!(
            "ports tree {} is not a git checkout; skipping automatic sync",
            tree.display()
        );
        return Ok(None);
    }

    let pull_tree = tree.clone();
    match tokio::task::spawn_blocking(move || scheduler::pull_tree(&pull_tree)).await? {
        Ok(()) => tracing::debug!("ports tree {} pulled", tree.display()),
        Err(error) => tracing::warn!(
            "automatic ports-tree pull failed for {}: {}",
            tree.display(),
            error
        ),
    }

    // Rescan even if the pull failed: this refreshes recipe/version caches
    // from the working tree and also retries previously deferred changes.
    let existing: Vec<(String, SharedRepository)> = app
        .repositories
        .read()
        .await
        .iter()
        .map(|(architecture, repository)| (architecture.clone(), repository.clone()))
        .collect();
    for (architecture, shared) in existing {
        let base_config = app.base_config.clone();
        let base_platform = app.base_platform.clone();
        let system_packages_root = app.system_packages_root.clone();
        let default_architecture = app.default_architecture.clone();
        let arch_for_task = architecture.clone();
        let refreshed = tokio::task::spawn_blocking(move || {
            build_repository(
                &base_config,
                &base_platform,
                system_packages_root.as_deref(),
                &arch_for_task,
                &default_architecture,
            )
        })
        .await??;
        *shared.write().await = Arc::new(refreshed);
    }

    let info_tree = tree.clone();
    let (origin, head) =
        tokio::task::spawn_blocking(move || scheduler::git_tree_info(&info_tree)).await?;
    {
        let mut state = app.state.write().await;
        state.ports_tree_origin = origin;
        state.ports_tree_head = head.clone();
        app.store.save(&state)?;
    }

    if head.is_empty() || head.starts_with('<') {
        tracing::warn!(
            "ports tree {} has no usable git HEAD; skipping changed build",
            tree.display()
        );
        return Ok(None);
    }

    let known_architectures = app.known_architectures().await;
    let mut initialized = Vec::new();
    let mut any_outdated = false;
    {
        let mut state = app.state.write().await;
        for architecture in &known_architectures {
            match state.processed_revision_for(architecture) {
                None => {
                    state.set_processed_revision(architecture, head.clone());
                    initialized.push(architecture.clone());
                }
                Some(revision) if revision != &head => any_outdated = true,
                Some(_) => {}
            }
        }
        if !initialized.is_empty() {
            app.store.save(&state)?;
            tracing::info!(
                "initialized changed-build baseline for {} at {}",
                initialized.join(", "),
                head
            );
        }
    }

    if !any_outdated {
        return Ok(None);
    }

    let response = enqueue_request(
        app,
        EnqueueRequest {
            mode: ikubuilder_protocol::EnqueueMode::Changed,
            ports: Vec::new(),
            architectures: Vec::new(),
            revision: None,
            force: false,
        },
    )
    .await?;
    Ok(Some(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ikubuilder_core::architecture::Arch;
    use ikubuilder_core::config::Config;
    use ikubuilder_core::platform::{Platform, PlatformKind};
    use ikubuilder_protocol::{BuilderRegistration, BuilderState, EnqueueMode, JobState};
    use std::fs;
    use std::process::Command;

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write_recipe(port_dir: &std::path::Path, revision: u32) {
        write_recipe_for_architectures(port_dir, "foo", revision, "x86_64");
    }

    fn write_recipe_for_architectures(
        port_dir: &std::path::Path,
        name: &str,
        revision: u32,
        architectures: &str,
    ) {
        fs::create_dir_all(port_dir).expect("create port dir");
        fs::write(
            port_dir.join(format!("{name}-1.0.recipe")),
            format!(
                r#"
SUMMARY="Small example library package"
DESCRIPTION="Small example library package description"
HOMEPAGE="https://example.com/{name}"
COPYRIGHT="2026 Test"
LICENSE="MIT"
REVISION="{revision}"
ARCHITECTURES="{architectures}"
PROVIDES="{name} = 1.0"
SOURCE_URI="https://example.com/{name}-1.0.tar.gz"
CHECKSUM_SHA256="0000000000000000000000000000000000000000000000000000000000000000"
"#
            ),
        )
        .expect("write recipe");
    }

    #[tokio::test]
    async fn automatic_sync_refreshes_repository_and_enqueues_changed_revision() {
        if !util::command_available("git") {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "ikubuilder-buildmaster-auto-sync-{}",
            Uuid::new_v4()
        ));
        let data_dir = dir.join("data");
        let tree = dir.join("tree");
        let port_dir = tree.join("dev-libs/foo");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&tree).expect("create tree dir");
        write_recipe(&port_dir, 1);
        git(&tree, &["init"]);
        git(&tree, &["add", "-A"]);
        git(&tree, &["commit", "-q", "-m", "initial port"]);

        let store = Arc::new(Store::open(&data_dir).expect("open store"));
        let mut config = Config::for_builder(
            tree.clone(),
            dir.join("work"),
            "Test <test@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        config.output_directory = data_dir.clone();
        config.packages_path = store.repositories_dir.clone();
        config.repository_path = store.repository_dir.clone();
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        let (origin, head) = scheduler::git_tree_info(&tree);
        let state = ServerState {
            ports_tree_origin: origin,
            ports_tree_head: head.clone(),
            ..ServerState::default()
        };
        store.save(&state).expect("save initial state");
        let app = AppState {
            store: store.clone(),
            state: Arc::new(RwLock::new(state)),
            repositories: Arc::new(RwLock::new(BTreeMap::new())),
            base_config: config,
            base_platform: platform,
            configured_architectures: vec!["x86_64".to_string(), "riscv64".to_string()],
            default_architecture: "x86_64".to_string(),
            system_packages_root: None,
            token: None,
            version: "test".to_string(),
            max_attempts: 3,
        };
        app.ensure_repository("x86_64")
            .await
            .expect("scan repository");

        // First sync initializes every known architecture baseline without
        // enqueueing everything.
        assert!(sync_ports_tree(&app).await.expect("initial sync").is_none());
        assert_eq!(
            app.state
                .read()
                .await
                .processed_revision_for("x86_64")
                .map(String::as_str),
            Some(head.as_str())
        );
        assert_eq!(
            app.state
                .read()
                .await
                .processed_revision_for("riscv64")
                .map(String::as_str),
            Some(head.as_str())
        );

        // Populate the old repository's in-memory recipe cache with revision 1.
        {
            let old_repository = app
                .repository_for("x86_64")
                .await
                .expect("load old repository");
            let mut port = old_repository
                .load_port("foo", "1.0", None)
                .expect("load current port");
            port.parse().expect("parse current recipe");
            assert_eq!(port.recipe().expect("recipe").revision, 1);
        }

        write_recipe(&port_dir, 2);
        git(&tree, &["add", "-A"]);
        git(&tree, &["commit", "-q", "-m", "bump revision"]);
        let new_head = git(&tree, &["rev-parse", "HEAD"]);

        let response = sync_ports_tree(&app)
            .await
            .expect("changed sync")
            .expect("changed run");
        assert_eq!(response.jobs, 1);
        {
            let state = app.state.read().await;
            assert_eq!(state.ports_tree_head, new_head);
            assert_eq!(
                state.processed_revision_for("x86_64").map(String::as_str),
                Some(head.as_str())
            );
            let run = state
                .runs
                .values()
                .find(|run| {
                    run.job_ids.contains(
                        &state
                            .jobs
                            .values()
                            .find(|job| job.spec.port_id == "foo-1.0")
                            .expect("queued foo job")
                            .id,
                    )
                })
                .expect("changed run");
            assert!(run.architectures.contains(&"x86_64".to_string()));
            assert!(run.architectures.contains(&"riscv64".to_string()));
            let job = state
                .jobs
                .values()
                .find(|job| job.spec.port_id == "foo-1.0")
                .expect("queued foo job");
            assert_eq!(job.spec.revision, 2);
            assert_eq!(job.spec.target_architecture, "x86_64");
            assert_eq!(job.spec.tree_revision.as_deref(), Some(new_head.as_str()));
        }
        drop(app);
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn selective_changed_enqueue_uses_selected_architecture_baseline() {
        if !util::command_available("git") {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "ikubuilder-buildmaster-selective-changed-{}",
            Uuid::new_v4()
        ));
        let data_dir = dir.join("data");
        let tree = dir.join("tree");
        let port_dir = tree.join("dev-libs/foo");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&tree).expect("create tree dir");
        write_recipe_for_architectures(&port_dir, "foo", 1, "x86_64 riscv64");
        git(&tree, &["init"]);
        git(&tree, &["add", "-A"]);
        git(&tree, &["commit", "-q", "-m", "initial port"]);
        let head = git(&tree, &["rev-parse", "HEAD"]);

        let store = Arc::new(Store::open(&data_dir).expect("open store"));
        let mut config = Config::for_builder(
            tree.clone(),
            dir.join("work"),
            "Test <test@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        config.output_directory = data_dir.clone();
        config.packages_path = store.repositories_dir.clone();
        config.repository_path = store.repository_dir.clone();
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        let state = ServerState {
            ports_tree_head: head.clone(),
            processed_revisions: BTreeMap::from([
                ("riscv64".to_string(), head.clone()),
                ("x86_64".to_string(), head.clone()),
            ]),
            ..ServerState::default()
        };
        store.save(&state).expect("save initial state");
        let app = AppState {
            store: store.clone(),
            state: Arc::new(RwLock::new(state)),
            repositories: Arc::new(RwLock::new(BTreeMap::new())),
            base_config: config,
            base_platform: platform,
            configured_architectures: vec!["x86_64".to_string(), "riscv64".to_string()],
            default_architecture: "x86_64".to_string(),
            system_packages_root: None,
            token: None,
            version: "test".to_string(),
            max_attempts: 3,
        };
        app.ensure_repository("x86_64")
            .await
            .expect("scan x86_64 repository");
        app.ensure_repository("riscv64")
            .await
            .expect("scan riscv64 repository");

        write_recipe_for_architectures(&port_dir, "foo", 2, "x86_64 riscv64");
        git(&tree, &["add", "-A"]);
        git(&tree, &["commit", "-q", "-m", "bump revision"]);
        let new_head = git(&tree, &["rev-parse", "HEAD"]);
        app.state.write().await.ports_tree_head = new_head.clone();

        let response = enqueue_request(
            &app,
            EnqueueRequest {
                mode: EnqueueMode::Changed,
                ports: Vec::new(),
                architectures: vec!["x86_64".to_string()],
                revision: None,
                force: false,
            },
        )
        .await
        .expect("enqueue selective changed run");
        assert_eq!(response.jobs, 1);
        let state = app.state.read().await;
        let run = &state.runs[&response.run_id];
        assert_eq!(run.architectures, vec!["x86_64".to_string()]);
        assert_eq!(run.revision.as_deref(), Some(new_head.as_str()));
        let job = state.jobs.values().next().expect("changed job");
        assert_eq!(job.spec.target_architecture, "x86_64");
        assert_eq!(job.spec.revision, 2);
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some(head.as_str())
        );
        assert_eq!(
            state.processed_revision_for("riscv64").map(String::as_str),
            Some(head.as_str())
        );

        drop(state);
        drop(app);
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn multi_architecture_enqueue_queues_for_lost_builders_and_claims_by_architecture() {
        let dir = std::env::temp_dir().join(format!(
            "ikubuilder-buildmaster-multi-arch-{}",
            Uuid::new_v4()
        ));
        let data_dir = dir.join("data");
        let tree = dir.join("tree");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&tree).expect("create tree dir");
        write_recipe_for_architectures(&tree.join("dev-libs/foo"), "foo", 1, "x86_64 riscv64");
        write_recipe_for_architectures(&tree.join("dev-libs/bar"), "bar", 1, "x86_64 riscv64");
        write_recipe_for_architectures(&tree.join("dev-libs/x86_only"), "x86_only", 1, "x86_64");
        write_recipe_for_architectures(
            &tree.join("dev-libs/riscv_only"),
            "riscv_only",
            1,
            "riscv64",
        );

        let store = Arc::new(Store::open(&data_dir).expect("open store"));
        let mut config = Config::for_builder(
            tree,
            dir.join("work"),
            "Test <test@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        config.output_directory = data_dir;
        config.packages_path = store.repositories_dir.clone();
        config.repository_path = store.repository_dir.clone();
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        let app = AppState {
            store: store.clone(),
            state: Arc::new(RwLock::new(ServerState::default())),
            repositories: Arc::new(RwLock::new(BTreeMap::new())),
            base_config: config,
            base_platform: platform,
            configured_architectures: vec!["x86_64".to_string()],
            default_architecture: "x86_64".to_string(),
            system_packages_root: None,
            token: None,
            version: "test".to_string(),
            max_attempts: 3,
        };
        app.ensure_repository("x86_64")
            .await
            .expect("scan x86_64 repository");

        let riscv_builder = {
            let mut state = app.state.write().await;
            let info = scheduler::register_builder(
                &mut state,
                &app.store,
                BuilderRegistration {
                    name: "riscv-builder".to_string(),
                    hostname: "riscv-host".to_string(),
                    architecture: "riscv64".to_string(),
                    target_architecture: "riscv64".to_string(),
                    secondary_architectures: Vec::new(),
                    capacity: 1,
                    labels: Vec::new(),
                    token: None,
                },
                100,
            )
            .expect("register riscv builder");
            state.builders.get_mut(&info.id).unwrap().state = BuilderState::Lost;
            app.store.save(&state).expect("save lost builder");
            info
        };
        let x86_builder = {
            let mut state = app.state.write().await;
            scheduler::register_builder(
                &mut state,
                &app.store,
                BuilderRegistration {
                    name: "x86-builder".to_string(),
                    hostname: "x86-host".to_string(),
                    architecture: "x86_64".to_string(),
                    target_architecture: "x86_64".to_string(),
                    secondary_architectures: Vec::new(),
                    capacity: 1,
                    labels: Vec::new(),
                    token: None,
                },
                101,
            )
            .expect("register x86 builder")
        };

        assert_eq!(
            app.known_architectures().await,
            vec!["riscv64".to_string(), "x86_64".to_string()]
        );

        let response = enqueue_request(
            &app,
            EnqueueRequest {
                mode: EnqueueMode::Ports,
                ports: vec!["foo".to_string()],
                architectures: Vec::new(),
                revision: None,
                force: false,
            },
        )
        .await
        .expect("enqueue all architectures");
        assert_eq!(response.jobs, 2);
        assert!(response.skipped.is_empty());
        {
            let state = app.state.read().await;
            let jobs: Vec<_> = state.jobs.values().collect();
            assert_eq!(jobs.len(), 2);
            assert!(jobs.iter().all(|job| job.state == JobState::Ready));
            assert!(jobs
                .iter()
                .any(|job| job.spec.target_architecture == "x86_64"));
            assert!(jobs
                .iter()
                .any(|job| job.spec.target_architecture == "riscv64"));
        }

        {
            let mut state = app.state.write().await;
            let error = scheduler::claim(
                &mut state,
                &app.store,
                riscv_builder.id,
                riscv_builder.generation,
                102,
                3,
            )
            .expect_err("lost builder cannot claim");
            assert!(error.to_string().contains("lost"));
        }
        {
            let mut state = app.state.write().await;
            let job = scheduler::claim(
                &mut state,
                &app.store,
                x86_builder.id,
                x86_builder.generation,
                103,
                3,
            )
            .expect("claim x86 job")
            .expect("an x86 job is ready");
            assert_eq!(job.spec.target_architecture, "x86_64");
            assert_eq!(state.jobs[&job.id].state, JobState::Assigned);
            let riscv_job = state
                .jobs
                .values()
                .find(|job| job.spec.target_architecture == "riscv64")
                .expect("queued riscv job");
            assert_eq!(riscv_job.state, JobState::Ready);
        }
        {
            let mut state = app.state.write().await;
            state.builders.get_mut(&riscv_builder.id).unwrap().state = BuilderState::Online;
            let job = scheduler::claim(
                &mut state,
                &app.store,
                riscv_builder.id,
                riscv_builder.generation,
                104,
                3,
            )
            .expect("claim riscv job")
            .expect("a riscv64 job is ready");
            assert_eq!(job.spec.target_architecture, "riscv64");
        }

        let response = enqueue_request(
            &app,
            EnqueueRequest {
                mode: EnqueueMode::Ports,
                ports: vec!["bar".to_string()],
                architectures: vec!["riscv64".to_string()],
                revision: None,
                force: false,
            },
        )
        .await
        .expect("enqueue selected architecture");
        assert_eq!(response.jobs, 1);
        {
            let state = app.state.read().await;
            let jobs: Vec<_> = state
                .jobs
                .values()
                .filter(|job| job.spec.port_id == "bar-1.0")
                .collect();
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].spec.target_architecture, "riscv64");
        }

        let response = enqueue_request(
            &app,
            EnqueueRequest {
                mode: EnqueueMode::Ports,
                ports: vec!["x86_only".to_string(), "riscv_only".to_string()],
                architectures: Vec::new(),
                revision: None,
                force: false,
            },
        )
        .await
        .expect("enqueue architecture-specific ports");
        assert_eq!(response.jobs, 2);
        assert!(response.skipped.iter().any(|skipped| {
            skipped.port == "riscv_only"
                && skipped.architecture.as_deref() == Some("x86_64")
                && skipped.reason.contains("not buildable")
        }));
        assert!(response.skipped.iter().any(|skipped| {
            skipped.port == "x86_only"
                && skipped.architecture.as_deref() == Some("riscv64")
                && skipped.reason.contains("not buildable")
        }));
        {
            let state = app.state.read().await;
            let x86_only: Vec<_> = state
                .jobs
                .values()
                .filter(|job| job.spec.port_id == "x86_only-1.0")
                .collect();
            let riscv_only: Vec<_> = state
                .jobs
                .values()
                .filter(|job| job.spec.port_id == "riscv_only-1.0")
                .collect();
            assert_eq!(x86_only.len(), 1);
            assert_eq!(x86_only[0].spec.target_architecture, "x86_64");
            assert_eq!(riscv_only.len(), 1);
            assert_eq!(riscv_only[0].spec.target_architecture, "riscv64");
        }

        let error = enqueue_request(
            &app,
            EnqueueRequest {
                mode: EnqueueMode::Ports,
                ports: vec!["bar".to_string()],
                architectures: vec!["mips64".to_string()],
                revision: None,
                force: false,
            },
        )
        .await
        .expect_err("unknown architecture rejected");
        assert!(error.message.contains("unknown architecture"));

        drop(app);
        let _ = fs::remove_dir_all(dir);
    }
}
