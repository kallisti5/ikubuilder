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
    pub repository: Arc<RwLock<Arc<Repository>>>,
    pub system_packages_root: Option<PathBuf>,
    pub token: Option<String>,
    pub version: String,
    pub max_attempts: u32,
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
    let repository = app.repository.read().await.clone();
    let state = app.state.read().await;
    Json(state.status(
        &app.version,
        repository.platform.architecture.as_str(),
        repository.platform.target_architecture.as_str(),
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

async fn system_packages_directory(
    app: &AppState,
    architecture: Option<&str>,
) -> Result<Option<PathBuf>, ApiFailure> {
    let Some(root) = &app.system_packages_root else {
        return Ok(None);
    };
    let default_architecture = app
        .repository
        .read()
        .await
        .platform
        .target_architecture
        .to_string();
    let architecture = architecture.unwrap_or(&default_architecture);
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
    let artifact = app.store.artifact_path(&name)?;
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
    Ok(Json(enqueue_request(&app, request).await?))
}

pub(crate) async fn enqueue_request(
    app: &AppState,
    request: EnqueueRequest,
) -> Result<EnqueueResponse, ApiFailure> {
    if request.mode == ikubuilder_protocol::EnqueueMode::Repository {
        let mut state = app.state.write().await;
        state.build_status = "repository update requested".to_string();
        app.store.save(&state)?;
        return Ok(EnqueueResponse {
            run_id: Uuid::new_v4(),
            jobs: 0,
            skipped: Vec::new(),
        });
    }

    let processed = app.state.read().await.processed_revision.clone();
    let repository = app.repository.read().await.clone();
    let targets_repository = repository.clone();
    let request_for_targets = request.clone();
    let targets = tokio::task::spawn_blocking(move || {
        scheduler::compute_targets(
            &targets_repository,
            &request_for_targets,
            processed.as_deref(),
        )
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
                &repository,
                util::now_secs(),
            )?;
            response.skipped.push(ikubuilder_protocol::SkippedPort {
                port: "<none>".to_string(),
                reason: "no matching ports to build".to_string(),
            });
            return Ok(response);
        }
        return Ok(EnqueueResponse {
            run_id: Uuid::new_v4(),
            jobs: 0,
            skipped: vec![ikubuilder_protocol::SkippedPort {
                port: "<none>".to_string(),
                reason: "no matching ports to build".to_string(),
            }],
        });
    }

    let plan_repository = repository.clone();
    let plan = tokio::task::spawn_blocking(move || {
        plan_repository
            .build_plan_with_progress(&targets, |message| tracing::info!("{}", message))
    })
    .await??;

    let mut state = app.state.write().await;
    let response = scheduler::apply_plan(
        &mut state,
        &app.store,
        plan,
        &request,
        &repository,
        util::now_secs(),
    )?;
    Ok(response)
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

/// Spawn the periodic ports-tree sync task: pull the configured git
/// checkout, rescan the repository, then enqueue changed ports.
pub fn spawn_tree_sync_ticker(
    app: AppState,
    interval_secs: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if interval_secs == 0 {
            tracing::info!("automatic ports-tree sync disabled");
            return;
        }
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(interval_secs));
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
    let repository = app.repository.read().await.clone();
    let tree = repository.config.tree_path.clone();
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
    let config = repository.config.clone();
    let platform = repository.platform.clone();
    let options = repository.options.clone();
    let refreshed = tokio::task::spawn_blocking(move || {
        Repository::scan(config, platform, options)
    })
    .await??;

    let info_tree = tree.clone();
    let (origin, head) =
        tokio::task::spawn_blocking(move || scheduler::git_tree_info(&info_tree)).await?;
    {
        let mut state = app.state.write().await;
        state.ports_tree_origin = origin;
        state.ports_tree_head = head.clone();
        app.store.save(&state)?;
    }
    *app.repository.write().await = Arc::new(refreshed);

    if head.is_empty() || head.starts_with('<') {
        tracing::warn!(
            "ports tree {} has no usable git HEAD; skipping changed build",
            tree.display()
        );
        return Ok(None);
    }

    let processed = app.state.read().await.processed_revision.clone();
    let Some(processed) = processed else {
        // On a fresh state database, establish the baseline at the current
        // HEAD instead of treating every port as changed. Use
        // --everything-on-start when a full initial build is desired.
        let mut state = app.state.write().await;
        if state.processed_revision.is_none() {
            state.processed_revision = Some(head.clone());
            app.store.save(&state)?;
            tracing::info!("initialized changed-build baseline at {}", head);
        }
        return Ok(None);
    };

    if processed == head {
        return Ok(None);
    }

    let response = enqueue_request(
        app,
        EnqueueRequest {
            mode: ikubuilder_protocol::EnqueueMode::Changed,
            ports: Vec::new(),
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
    use ikubuilder_core::port::PortOptions;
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
        fs::create_dir_all(port_dir).expect("create port dir");
        fs::write(
            port_dir.join("foo-1.0.recipe"),
            format!(
                r#"
SUMMARY="Small example library package"
DESCRIPTION="Small example library package description"
HOMEPAGE="https://example.com/foo"
COPYRIGHT="2026 Test"
LICENSE="MIT"
REVISION="{revision}"
ARCHITECTURES="x86_64"
PROVIDES="foo = 1.0"
SOURCE_URI="https://example.com/foo-1.0.tar.gz"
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
        config.packages_path = store.packages_dir.clone();
        config.repository_path = store.repository_dir.clone();
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        let repository = Repository::scan(
            config.clone(),
            platform.clone(),
            PortOptions {
                jobs: 1,
                quiet: true,
            },
        )
        .expect("scan repository");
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
            repository: Arc::new(RwLock::new(Arc::new(repository))),
            system_packages_root: None,
            token: None,
            version: "test".to_string(),
            max_attempts: 3,
        };

        // First sync initializes the baseline without enqueueing everything.
        assert!(sync_ports_tree(&app).await.expect("initial sync").is_none());
        assert_eq!(
            app.state.read().await.processed_revision.as_deref(),
            Some(head.as_str())
        );

        // Populate the old repository's in-memory recipe cache with revision 1.
        {
            let old_repository = app.repository.read().await.clone();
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
            assert_eq!(state.processed_revision.as_deref(), Some(head.as_str()));
            let job = state
                .jobs
                .values()
                .find(|job| job.spec.port_id == "foo-1.0")
                .expect("queued foo job");
            assert_eq!(job.spec.revision, 2);
            assert_eq!(job.spec.tree_revision.as_deref(), Some(new_head.as_str()));
        }
        drop(app);
        let _ = fs::remove_dir_all(dir);
    }
}
