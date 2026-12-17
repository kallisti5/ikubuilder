//! HTTP API for the buildmaster.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use ikubuilder_core::repository::Repository;
use ikubuilder_core::util;
use ikubuilder_protocol::{
    ApiError, ArtifactMeta, BuilderInfo, BuilderRegistration, ClaimRequest, ClaimResponse,
    EnqueueRequest, EnqueueResponse, Heartbeat, HeartbeatResponse, JobCompletion, LogChunk,
    ServerStatus, SystemPackagesResponse,
};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::scheduler;
use crate::state::{State as ServerState, Store};

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Store>,
    pub state: Arc<RwLock<ServerState>>,
    pub repository: Arc<Repository>,
    pub system_packages_root: Option<PathBuf>,
    pub token: Option<String>,
    pub version: String,
    pub max_attempts: u32,
}

/// The axum application.
pub fn router(app: AppState) -> Router {
    Router::new()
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
        .route("/api/v1/enqueue", post(enqueue))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024))
        .with_state(app)
}

/// A handler error.
struct ApiFailure {
    status: StatusCode,
    message: String,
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

fn authorize(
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
    let state = app.state.read().await;
    Json(state.status(
        &app.version,
        app.repository.platform.architecture.as_str(),
        app.repository.platform.target_architecture.as_str(),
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
    let mut state = app.state.write().await;
    let info = scheduler::register_builder(&mut state, &app.store, registration, util::now_secs())?;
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

fn system_packages_directory(
    app: &AppState,
    architecture: Option<&str>,
) -> Result<Option<PathBuf>, ApiFailure> {
    let Some(root) = &app.system_packages_root else {
        return Ok(None);
    };
    let architecture =
        architecture.unwrap_or_else(|| app.repository.platform.target_architecture.as_str());
    validate_architecture(architecture)?;
    Ok(Some(root.join(architecture)))
}

async fn list_system_packages(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SystemPackagesQuery>,
) -> Result<Json<SystemPackagesResponse>, ApiFailure> {
    authorize(&app, &headers, None)?;
    let Some(directory) = system_packages_directory(&app, query.architecture.as_deref())? else {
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
    let artifact = app.store.artifact_path(&name)?;
    let path = if artifact.is_file() {
        artifact
    } else if let Some(directory) =
        system_packages_directory(&app, query.architecture.as_deref())?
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
            ApiFailure::new(
                StatusCode::NOT_FOUND,
                format!("job {} not found", id),
            )
        })?;
        if !job.state.is_active() {
            return Err(ApiFailure::bad_request(format!(
                "job {} is not active",
                id
            )));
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
                ApiFailure::bad_request(format!(
                    "artifact {} is not expected for job {}",
                    name, id
                ))
            })?;
        (artifact, job.attempts)
    };

    let path = app
        .store
        .store_staged_artifact(id, attempt, &name, &body)?;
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

    if request.mode == ikubuilder_protocol::EnqueueMode::Repository {
        let mut state = app.state.write().await;
        state.build_status = "repository update requested".to_string();
        app.store.save(&state)?;
        return Ok(Json(EnqueueResponse {
            run_id: Uuid::new_v4(),
            jobs: 0,
            skipped: Vec::new(),
        }));
    }

    let processed = app.state.read().await.processed_revision.clone();
    let repository = app.repository.clone();
    let request_for_targets = request.clone();
    let targets = tokio::task::spawn_blocking(move || {
        scheduler::compute_targets(&repository, &request_for_targets, processed.as_deref())
    })
    .await??;

    if targets.is_empty() {
        if request.mode == ikubuilder_protocol::EnqueueMode::Changed {
            // Non-port file changes (docs, metadata, ...) still advance the
            // processed baseline; otherwise every later enqueue would redo the
            // same diff.
            let mut state = app.state.write().await;
            let mut response = scheduler::apply_plan(
                &mut state,
                &app.store,
                Vec::new(),
                &request,
                &app.repository,
                util::now_secs(),
            )?;
            response.skipped.push(ikubuilder_protocol::SkippedPort {
                port: "<none>".to_string(),
                reason: "no matching ports to build".to_string(),
            });
            return Ok(Json(response));
        }
        return Ok(Json(EnqueueResponse {
            run_id: Uuid::new_v4(),
            jobs: 0,
            skipped: vec![ikubuilder_protocol::SkippedPort {
                port: "<none>".to_string(),
                reason: "no matching ports to build".to_string(),
            }],
        }));
    }

    let repository = app.repository.clone();
    let plan = tokio::task::spawn_blocking(move || {
        repository.build_plan_with_progress(&targets, |message| tracing::info!("{}", message))
    })
    .await??;

    let mut state = app.state.write().await;
    let response = scheduler::apply_plan(
        &mut state,
        &app.store,
        plan,
        &request,
        &app.repository,
        util::now_secs(),
    )?;
    Ok(Json(response))
}

/// Spawn the lease-expiry background task.
pub fn spawn_lease_ticker(
    app: AppState,
    heartbeat_timeout: u64,
    max_attempts: u32,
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
        }
    })
}
