//! Persistent state and artifact/log storage for the buildmaster.
//!
//! Scheduler state lives in a local SQLite database (`<data-dir>/state.db`).
//! Each mutation is written as a small transaction containing only the rows
//! that changed, instead of rewriting a whole JSON document. Logs and package
//! artifacts remain plain files under `<data-dir>` so they are easy to stream
//! and back up independently.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use ikubuilder_core::architecture::Arch;
use ikubuilder_core::dependency::{architecture_from_hpkg, revisioned_name_from_hpkg};
use ikubuilder_core::package::DependencyInfo;
use ikubuilder_core::util;
use ikubuilder_protocol::{
    ArtifactSpec, BuildJob, BuildRun, BuilderInfo, JobCounts, JobSpec, JobState, PackageRef,
    ServerStatus,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const SCHEMA_VERSION: i64 = 4;
const DATABASE_FILE: &str = "state.db";

fn architecture_key(architecture: &str) -> String {
    architecture.to_ascii_lowercase()
}

/// The full persisted server state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub started_at: u64,
    pub build_status: String,
    pub ports_tree_head: String,
    pub ports_tree_origin: String,
    /// Last processed ports-tree revision for changed builds, per architecture.
    pub processed_revisions: BTreeMap<String, String>,
    pub builders: BTreeMap<Uuid, BuilderInfo>,
    pub jobs: BTreeMap<Uuid, BuildJob>,
    pub runs: BTreeMap<Uuid, BuildRun>,
    /// Revisioned package names available to satisfy dependencies, grouped by
    /// package architecture. Architecture-independent packages live under
    /// `any`.
    pub available: BTreeMap<String, BTreeSet<String>>,
}

impl std::default::Default for State {
    fn default() -> Self {
        State {
            started_at: util::now_secs(),
            build_status: "idle".to_string(),
            ports_tree_head: String::new(),
            ports_tree_origin: String::new(),
            processed_revisions: BTreeMap::new(),
            builders: BTreeMap::new(),
            jobs: BTreeMap::new(),
            runs: BTreeMap::new(),
            available: BTreeMap::new(),
        }
    }
}

impl State {
    pub fn processed_revision_for(&self, architecture: &str) -> Option<&String> {
        self.processed_revisions
            .get(&architecture_key(architecture))
    }

    pub fn set_processed_revision(&mut self, architecture: &str, revision: impl Into<String>) {
        if architecture.is_empty() {
            return;
        }
        self.processed_revisions
            .insert(architecture_key(architecture), revision.into());
    }

    pub fn is_available(&self, architecture: &str, package: &str) -> bool {
        let architecture = architecture_key(architecture);
        self.available
            .get(&architecture)
            .is_some_and(|names| names.contains(package))
            || self
                .available
                .get(Arch::ANY)
                .is_some_and(|names| names.contains(package))
    }

    pub fn mark_available(&mut self, architecture: &str, package: impl Into<String>) {
        if architecture.is_empty() {
            return;
        }
        self.available
            .entry(architecture_key(architecture))
            .or_default()
            .insert(package.into());
    }

    pub fn counts(&self) -> JobCounts {
        let mut counts = JobCounts::default();
        for job in self.jobs.values() {
            add_job_count(&mut counts, job.state);
        }
        counts
    }

    pub fn counts_by_architecture(&self, architectures: &[String]) -> BTreeMap<String, JobCounts> {
        let mut counts_by_architecture: BTreeMap<String, JobCounts> = architectures
            .iter()
            .map(|architecture| (architecture_key(architecture), JobCounts::default()))
            .collect();
        for job in self.jobs.values() {
            let counts = counts_by_architecture
                .entry(architecture_key(&job.spec.target_architecture))
                .or_default();
            add_job_count(counts, job.state);
        }
        counts_by_architecture
    }

    pub fn status(
        &self,
        version: &str,
        architecture: &str,
        target: &str,
        architectures: &[String],
        now: u64,
    ) -> ServerStatus {
        let mut jobs: Vec<BuildJob> = self
            .jobs
            .values()
            .filter(|job| !job.state.is_terminal())
            .cloned()
            .collect();
        jobs.sort_by_key(|job| job.created_at);

        let mut recent: Vec<BuildJob> = self
            .jobs
            .values()
            .filter(|job| job.state.is_terminal())
            .cloned()
            .collect();
        recent.sort_by_key(|job| std::cmp::Reverse(job.finished_at.unwrap_or(job.updated_at)));
        recent.truncate(50);
        jobs.extend(recent);

        let mut builders: Vec<BuilderInfo> = self.builders.values().cloned().collect();
        builders.sort_by(|a, b| a.name.cmp(&b.name));

        ServerStatus {
            api_version: ikubuilder_protocol::API_VERSION,
            version: version.to_string(),
            started_at: self.started_at,
            now,
            architecture: architecture.to_string(),
            target_architecture: target.to_string(),
            architectures: architectures
                .iter()
                .map(|architecture| architecture_key(architecture))
                .collect(),
            ports_tree_head: self.ports_tree_head.clone(),
            ports_tree_origin: self.ports_tree_origin.clone(),
            build_status: self.build_status.clone(),
            counts: self.counts(),
            counts_by_architecture: self.counts_by_architecture(architectures),
            builders,
            jobs,
        }
    }
}

fn add_job_count(counts: &mut JobCounts, state: JobState) {
    counts.total += 1;
    match state {
        JobState::Blocked => counts.blocked += 1,
        JobState::Ready => counts.ready += 1,
        JobState::Assigned => counts.assigned += 1,
        JobState::Running => counts.running += 1,
        JobState::Succeeded => counts.succeeded += 1,
        JobState::Failed => counts.failed += 1,
        JobState::Lost => counts.lost += 1,
        JobState::Skipped => counts.skipped += 1,
        JobState::Stalled => counts.stalled += 1,
    }
}

struct StoreInner {
    conn: Connection,
    /// Last state successfully committed to SQLite. Used to compute small
    /// per-entity deltas instead of rewriting every row on every mutation.
    last_saved: Option<State>,
}

/// Filesystem layout of a buildmaster instance.
pub struct Store {
    pub repositories_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub repository_dir: PathBuf,
    pub staging_dir: PathBuf,
    db_path: PathBuf,
    inner: Mutex<StoreInner>,
}

trait DbResultExt<T> {
    fn db(self) -> ikubuilder_core::Result<T>;
}

impl<T> DbResultExt<T> for rusqlite::Result<T> {
    fn db(self) -> ikubuilder_core::Result<T> {
        self.map_err(|error| ikubuilder_core::Error::msg(format!("state database error: {error}")))
    }
}

fn lock_error() -> ikubuilder_core::Error {
    ikubuilder_core::Error::msg("state database lock poisoned")
}

impl Store {
    #[cfg(test)]
    pub fn open(data_dir: impl AsRef<Path>) -> ikubuilder_core::Result<Self> {
        Self::open_with_architecture(data_dir, None)
    }

    pub fn open_with_architecture(
        data_dir: impl AsRef<Path>,
        legacy_architecture: Option<&str>,
    ) -> ikubuilder_core::Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let repositories_dir = data_dir.join("repositories");
        let logs_dir = data_dir.join("logs");
        let repository_dir = data_dir.join("repository");
        let staging_dir = data_dir.join("staging");
        for directory in [
            &data_dir,
            &repositories_dir,
            &logs_dir,
            &repository_dir,
            &staging_dir,
        ] {
            fs::create_dir_all(directory).map_err(ikubuilder_core::Error::Io)?;
        }
        migrate_legacy_packages(&data_dir, &repositories_dir, legacy_architecture)?;

        let db_path = data_dir.join(DATABASE_FILE);
        let conn = Connection::open(&db_path).db()?;
        conn.busy_timeout(Duration::from_secs(5)).db()?;
        // WAL lets readers proceed without blocking the writer and keeps the
        // database consistent across crashes. FULL synchronous preserves the
        // durability guarantee the old atomic file replacement provided.
        let _journal_mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .db()?;
        conn.pragma_update(None, "synchronous", "FULL").db()?;
        conn.pragma_update(None, "foreign_keys", "ON").db()?;
        initialize_schema(&conn, legacy_architecture)?;

        Ok(Store {
            db_path,
            repositories_dir,
            logs_dir,
            repository_dir,
            staging_dir,
            inner: Mutex::new(StoreInner {
                conn,
                last_saved: None,
            }),
        })
    }

    pub fn database_path(&self) -> &Path {
        &self.db_path
    }

    pub fn load(&self) -> ikubuilder_core::Result<State> {
        let mut inner = self.inner.lock().map_err(|_| lock_error())?;

        let persisted = load_state_from_conn(&inner.conn)?;
        let mut state = persisted.clone();
        // Merge packages that appeared on disk while the server was down.
        for (architecture, names) in self.scan_available() {
            state
                .available
                .entry(architecture)
                .or_default()
                .extend(names);
        }
        inner.last_saved = Some(persisted);
        Ok(state)
    }

    pub fn save(&self, state: &State) -> ikubuilder_core::Result<()> {
        let mut inner = self.inner.lock().map_err(|_| lock_error())?;
        let mut baseline = match inner.last_saved.take() {
            Some(baseline) => baseline,
            None => load_state_from_conn(&inner.conn)?,
        };
        let delta = compute_delta(&baseline, state);
        match write_delta(&mut inner.conn, &delta, state) {
            Ok(()) => {
                apply_delta(&mut baseline, delta, state);
                inner.last_saved = Some(baseline);
                Ok(())
            }
            Err(error) => {
                inner.last_saved = Some(baseline);
                Err(error)
            }
        }
    }

    pub fn packages_dir_for(&self, architecture: &str) -> PathBuf {
        self.repositories_dir
            .join(architecture_key(architecture))
            .join("packages")
    }

    /// Ensure an architecture repository packages directory exists and copy any
    /// architecture-independent packages into it from sibling repositories.
    pub fn ensure_architecture_repository(
        &self,
        architecture: &str,
    ) -> ikubuilder_core::Result<PathBuf> {
        let architecture = architecture_key(architecture);
        if architecture == Arch::ANY {
            return Err(ikubuilder_core::Error::msg(
                "'any' is not an architecture repository",
            ));
        }
        validate_architecture_component(&architecture)?;
        let packages_dir = self.packages_dir_for(&architecture);
        fs::create_dir_all(&packages_dir).map_err(ikubuilder_core::Error::Io)?;
        for sibling in list_architecture_repositories(&self.repositories_dir)? {
            if sibling == architecture {
                continue;
            }
            copy_any_packages(&self.packages_dir_for(&sibling), &packages_dir)?;
        }
        let mut architectures = BTreeSet::new();
        architectures.insert(architecture);
        distribute_any_staging(&self.repositories_dir, &architectures)?;
        Ok(packages_dir)
    }

    pub fn architecture_repositories(&self) -> ikubuilder_core::Result<Vec<String>> {
        list_architecture_repositories(&self.repositories_dir)
    }

    /// Scan the architecture package directories for revisioned package names
    /// grouped by package architecture.
    pub fn scan_available(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut available: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let Ok(architectures) = fs::read_dir(&self.repositories_dir) else {
            return available;
        };
        for architecture_entry in architectures.flatten() {
            let repository_dir = architecture_entry.path();
            if !repository_dir.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(repository_dir.join("packages")) else {
                continue;
            };
            for entry in entries.flatten() {
                if !entry.path().is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if name.ends_with(".hpkg") {
                    let Some(architecture) = architecture_from_hpkg(&name) else {
                        continue;
                    };
                    if validate_architecture_component(&architecture).is_err() {
                        continue;
                    }
                    if let Some(revisioned) = revisioned_name_from_hpkg(&name) {
                        available
                            .entry(architecture)
                            .or_default()
                            .insert(revisioned);
                    }
                } else if name.ends_with(".DependencyInfo") {
                    if let Ok(info) = DependencyInfo::read(&entry.path()) {
                        let architecture = architecture_key(&info.architecture);
                        if validate_architecture_component(&architecture).is_ok() {
                            available
                                .entry(architecture)
                                .or_default()
                                .insert(info.revisioned_name());
                        }
                    }
                }
            }
        }
        available
    }

    pub fn artifact_path(&self, name: &str) -> ikubuilder_core::Result<PathBuf> {
        let architecture = artifact_package_architecture(name)?;
        if architecture == Arch::ANY {
            return Err(ikubuilder_core::Error::msg(format!(
                "architecture-independent artifact '{}' must be resolved for a target architecture",
                name
            )));
        }
        Ok(self.packages_dir_for(&architecture).join(name))
    }

    pub fn artifact_path_for(
        &self,
        name: &str,
        target_architecture: &str,
    ) -> ikubuilder_core::Result<PathBuf> {
        let architecture = artifact_package_architecture(name)?;
        if architecture == Arch::ANY {
            let target_architecture = architecture_key(target_architecture);
            if target_architecture == Arch::ANY {
                return Err(ikubuilder_core::Error::msg(
                    "cannot resolve an architecture-independent artifact for 'any'",
                ));
            }
            validate_architecture_component(&target_architecture)?;
            Ok(self.packages_dir_for(&target_architecture).join(name))
        } else {
            Ok(self.packages_dir_for(&architecture).join(name))
        }
    }

    pub fn staged_artifact_path(
        &self,
        job_id: Uuid,
        attempt: u32,
        name: &str,
    ) -> ikubuilder_core::Result<PathBuf> {
        validate_artifact_name(name)?;
        Ok(self
            .staging_dir
            .join(job_id.to_string())
            .join(attempt.to_string())
            .join(name))
    }

    /// Store an upload in the job attempt's staging area. Staged artifacts are
    /// not served or considered available until the job completes successfully.
    pub fn store_staged_artifact(
        &self,
        job_id: Uuid,
        attempt: u32,
        name: &str,
        bytes: &[u8],
    ) -> ikubuilder_core::Result<PathBuf> {
        let path = self.staged_artifact_path(job_id, attempt, name)?;
        util::write_atomic(&path, bytes)?;
        Ok(path)
    }

    pub fn discard_staged_artifact(
        &self,
        job_id: Uuid,
        attempt: u32,
        name: &str,
    ) -> ikubuilder_core::Result<()> {
        let path = self.staged_artifact_path(job_id, attempt, name)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ikubuilder_core::Error::Io(error)),
        }
    }

    pub fn discard_staged_artifacts(&self, job_id: Uuid, attempt: u32) {
        let job_dir = self.staging_dir.join(job_id.to_string());
        let _ = fs::remove_dir_all(job_dir.join(attempt.to_string()));
        // Remove the per-job directory once no attempt directories remain.
        let _ = fs::remove_dir(&job_dir);
    }

    /// Discard every staged attempt for a job (used when a builder is
    /// re-registered and any old attempt has been invalidated).
    pub fn discard_staged_job_artifacts(&self, job_id: Uuid) {
        let path = self.staging_dir.join(job_id.to_string());
        let _ = fs::remove_dir_all(path);
    }

    /// Move a validated staged artifact into the canonical package store.
    /// Architecture-independent `any` artifacts are replicated into every
    /// known architecture repository.
    pub fn promote_staged_artifact(
        &self,
        job_id: Uuid,
        attempt: u32,
        name: &str,
        target_architecture: &str,
    ) -> ikubuilder_core::Result<PathBuf> {
        let source = self.staged_artifact_path(job_id, attempt, name)?;
        if !source.is_file() {
            return Err(ikubuilder_core::Error::msg(format!(
                "staged artifact {} does not exist",
                source.display()
            )));
        }
        let architecture = artifact_package_architecture(name)?;
        if architecture == Arch::ANY {
            let target_architecture = architecture_key(target_architecture);
            if target_architecture == Arch::ANY {
                return Err(ikubuilder_core::Error::msg(
                    "cannot promote an 'any' artifact into an 'any' repository",
                ));
            }
            validate_architecture_component(&target_architecture)?;
            self.ensure_architecture_repository(&target_architecture)?;
            let mut architectures = self.architecture_repositories()?;
            if !architectures.contains(&target_architecture) {
                architectures.push(target_architecture.clone());
                architectures.sort();
            }
            for architecture in &architectures {
                let packages_dir = self.packages_dir_for(architecture);
                fs::create_dir_all(&packages_dir).map_err(ikubuilder_core::Error::Io)?;
                let target = packages_dir.join(name);
                if target.exists() {
                    fs::remove_file(&target).map_err(ikubuilder_core::Error::Io)?;
                }
                fs::copy(&source, &target).map_err(ikubuilder_core::Error::Io)?;
            }
            fs::remove_file(&source).map_err(ikubuilder_core::Error::Io)?;
            return Ok(self.packages_dir_for(&target_architecture).join(name));
        }

        let target = self.artifact_path(name)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(ikubuilder_core::Error::Io)?;
        }
        if target.exists() {
            fs::remove_file(&target).map_err(ikubuilder_core::Error::Io)?;
        }
        fs::rename(&source, &target).or_else(|_| {
            fs::copy(&source, &target).map_err(ikubuilder_core::Error::Io)?;
            fs::remove_file(&source).map_err(ikubuilder_core::Error::Io)?;
            Ok::<(), ikubuilder_core::Error>(())
        })?;
        Ok(target)
    }

    pub fn log_path(&self, job_id: Uuid) -> PathBuf {
        self.logs_dir.join(format!("{}.log", job_id))
    }

    pub fn append_log(
        &self,
        job_id: Uuid,
        _sequence: u64,
        lines: &[String],
    ) -> ikubuilder_core::Result<u64> {
        let path = self.log_path(job_id);
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(ikubuilder_core::Error::Io)?;
        for line in lines {
            writeln!(file, "{}", line).map_err(ikubuilder_core::Error::Io)?;
        }
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(size)
    }

    pub fn read_log(&self, job_id: Uuid) -> String {
        fs::read_to_string(self.log_path(job_id)).unwrap_or_default()
    }
}

fn initialize_schema(
    conn: &Connection,
    legacy_architecture: Option<&str>,
) -> ikubuilder_core::Result<()> {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .db()?;
    if version > SCHEMA_VERSION {
        return Err(ikubuilder_core::Error::msg(format!(
            "state database schema version {} is newer than supported version {}",
            version, SCHEMA_VERSION
        )));
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS server_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            started_at INTEGER NOT NULL,
            build_status TEXT NOT NULL,
            ports_tree_head TEXT NOT NULL,
            ports_tree_origin TEXT NOT NULL,
            processed_revision TEXT
        );

        CREATE TABLE IF NOT EXISTS builders (
            id TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL UNIQUE,
            hostname TEXT NOT NULL,
            architecture TEXT NOT NULL,
            target_architecture TEXT NOT NULL,
            secondary_architectures TEXT NOT NULL,
            capacity INTEGER NOT NULL,
            labels TEXT NOT NULL,
            registered_at INTEGER NOT NULL,
            last_seen INTEGER NOT NULL,
            state TEXT NOT NULL,
            current_job TEXT,
            completed_jobs INTEGER NOT NULL,
            failed_jobs INTEGER NOT NULL,
            generation INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS jobs (
            id TEXT PRIMARY KEY NOT NULL,
            port_id TEXT NOT NULL,
            port_name TEXT NOT NULL,
            version TEXT NOT NULL,
            revision INTEGER NOT NULL,
            category TEXT NOT NULL,
            recipe_path TEXT NOT NULL,
            target_architecture TEXT NOT NULL,
            secondary_architecture TEXT,
            tree_revision TEXT,
            state TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            started_at INTEGER,
            finished_at INTEGER,
            assigned_to TEXT,
            attempts INTEGER NOT NULL,
            error TEXT,
            log_lines INTEGER NOT NULL,
            last_log_at INTEGER
        );

        CREATE INDEX IF NOT EXISTS idx_jobs_state ON jobs(state);
        CREATE INDEX IF NOT EXISTS idx_jobs_port_id ON jobs(port_id);
        CREATE INDEX IF NOT EXISTS idx_jobs_assigned_to ON jobs(assigned_to);
        CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at);

        CREATE TABLE IF NOT EXISTS job_artifacts (
            job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            position INTEGER NOT NULL,
            name TEXT NOT NULL,
            version TEXT NOT NULL,
            versioned_name TEXT NOT NULL,
            hpkg_name TEXT NOT NULL,
            architecture TEXT NOT NULL,
            extension TEXT NOT NULL,
            PRIMARY KEY (job_id, position)
        );

        CREATE TABLE IF NOT EXISTS job_dependencies (
            job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            position INTEGER NOT NULL,
            versioned_name TEXT NOT NULL,
            hpkg_name TEXT NOT NULL,
            present INTEGER NOT NULL,
            PRIMARY KEY (job_id, position)
        );

        CREATE TABLE IF NOT EXISTS job_produces (
            job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            position INTEGER NOT NULL,
            versioned_name TEXT NOT NULL,
            PRIMARY KEY (job_id, position)
        );

        CREATE TABLE IF NOT EXISTS job_missing (
            job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            position INTEGER NOT NULL,
            versioned_name TEXT NOT NULL,
            PRIMARY KEY (job_id, position)
        );

        CREATE TABLE IF NOT EXISTS job_present (
            job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            position INTEGER NOT NULL,
            versioned_name TEXT NOT NULL,
            PRIMARY KEY (job_id, position)
        );

        CREATE TABLE IF NOT EXISTS runs (
            id TEXT PRIMARY KEY NOT NULL,
            mode TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            sequence INTEGER NOT NULL,
            finished_at INTEGER,
            revision TEXT,
            architectures TEXT NOT NULL DEFAULT '[]'
        );

        CREATE TABLE IF NOT EXISTS run_jobs (
            run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
            job_id TEXT NOT NULL,
            position INTEGER NOT NULL,
            PRIMARY KEY (run_id, position)
        );

        CREATE INDEX IF NOT EXISTS idx_run_jobs_job_id ON run_jobs(job_id);

        CREATE TABLE IF NOT EXISTS available (
            architecture TEXT NOT NULL,
            name TEXT NOT NULL,
            PRIMARY KEY (architecture, name)
        ) WITHOUT ROWID;

        CREATE TABLE IF NOT EXISTS processed_revisions (
            architecture TEXT PRIMARY KEY NOT NULL,
            revision TEXT NOT NULL
        ) WITHOUT ROWID;
        ",
    )
    .db()?;

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| ikubuilder_core::Error::msg(format!("state database error: {e}")))?;
    if version == 1 {
        let legacy = architecture_key(legacy_architecture.unwrap_or(""));
        let names: Vec<String> = {
            let mut stmt = tx.prepare("SELECT name FROM available").db()?;
            let rows = stmt.query_map([], |row| row.get(0)).db()?;
            rows.collect::<rusqlite::Result<Vec<String>>>().db()?
        };
        tx.execute_batch(
            "
            CREATE TABLE available_v2 (
                architecture TEXT NOT NULL,
                name TEXT NOT NULL,
                PRIMARY KEY (architecture, name)
            ) WITHOUT ROWID;
            ",
        )
        .db()?;
        for name in names {
            tx.execute(
                "INSERT OR IGNORE INTO available_v2 (architecture, name) VALUES (?1, ?2)",
                params![legacy, name],
            )
            .db()?;
        }
        tx.execute_batch(
            "
            DROP TABLE available;
            ALTER TABLE available_v2 RENAME TO available;
            ",
        )
        .db()?;
    }
    if !table_has_column(&tx, "runs", "architectures")? {
        tx.execute(
            "ALTER TABLE runs ADD COLUMN architectures TEXT NOT NULL DEFAULT '[]'",
            [],
        )
        .db()?;
    }
    if !table_has_column(&tx, "jobs", "last_log_at")? {
        tx.execute("ALTER TABLE jobs ADD COLUMN last_log_at INTEGER", [])
            .db()?;
    }
    if version == 1 || version == 2 {
        if let Some(revision) = tx
            .query_row(
                "SELECT processed_revision FROM server_state WHERE id = 1",
                [],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .db()?
            .flatten()
        {
            let legacy = architecture_key(legacy_architecture.unwrap_or(""));
            tx.execute(
                "INSERT OR IGNORE INTO processed_revisions (architecture, revision) \
                 VALUES (?1, ?2)",
                params![legacy, revision],
            )
            .db()?;
        }
        tx.execute("UPDATE server_state SET processed_revision = NULL", [])
            .db()?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)
        .db()?;
    tx.commit().db()?;
    Ok(())
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> ikubuilder_core::Result<bool> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql).db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let name: String = row.get(1).db()?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn load_state_from_conn(conn: &Connection) -> ikubuilder_core::Result<State> {
    let meta: Option<(i64, String, String, String)> = conn
        .query_row(
            "SELECT started_at, build_status, ports_tree_head, ports_tree_origin \
             FROM server_state WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .db()?;

    let mut state = match meta {
        Some((started_at, build_status, head, origin)) => State {
            started_at: started_at as u64,
            build_status,
            ports_tree_head: head,
            ports_tree_origin: origin,
            ..State::default()
        },
        None => State::default(),
    };

    state.processed_revisions = load_processed_revisions(conn)?;
    state.builders = load_builders(conn)?;
    state.jobs = load_jobs(conn)?;
    state.runs = load_runs(conn)?;
    state.available = load_available(conn)?;
    Ok(state)
}

fn parse_uuid(value: &str, context: &str) -> ikubuilder_core::Result<Uuid> {
    Uuid::parse_str(value).map_err(|error| {
        ikubuilder_core::Error::msg(format!(
            "invalid UUID '{}' for {} in state database: {}",
            value, context, error
        ))
    })
}

fn enum_from_db<T: DeserializeOwned>(value: &str, context: &str) -> ikubuilder_core::Result<T> {
    serde_json::from_value(serde_json::Value::String(value.to_string())).map_err(|error| {
        ikubuilder_core::Error::msg(format!(
            "invalid {} '{}' in state database: {}",
            context, value, error
        ))
    })
}

fn enum_to_db<T: Serialize>(value: &T) -> ikubuilder_core::Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(value) => Ok(value),
        other => Err(ikubuilder_core::Error::msg(format!(
            "expected enum serialized as string, got {}",
            other
        ))),
    }
}

fn load_builders(conn: &Connection) -> ikubuilder_core::Result<BTreeMap<Uuid, BuilderInfo>> {
    let mut builders = BTreeMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT id, name, hostname, architecture, target_architecture, \
             secondary_architectures, capacity, labels, registered_at, last_seen, \
             state, current_job, completed_jobs, failed_jobs, generation \
             FROM builders",
        )
        .db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let id: String = row.get(0).db()?;
        let id = parse_uuid(&id, "builder id")?;
        let secondary: String = row.get(5).db()?;
        let labels: String = row.get(7).db()?;
        let state: String = row.get(10).db()?;
        let current_job: Option<String> = row.get(11).db()?;
        let builder = BuilderInfo {
            id,
            name: row.get(1).db()?,
            hostname: row.get(2).db()?,
            architecture: row.get(3).db()?,
            target_architecture: row.get(4).db()?,
            secondary_architectures: serde_json::from_str(&secondary)?,
            capacity: row.get::<_, i64>(6).db()? as u32,
            labels: serde_json::from_str(&labels)?,
            registered_at: row.get::<_, i64>(8).db()? as u64,
            last_seen: row.get::<_, i64>(9).db()? as u64,
            state: enum_from_db(&state, "builder state")?,
            current_job: current_job
                .as_deref()
                .map(|value| parse_uuid(value, "builder current job"))
                .transpose()?,
            completed_jobs: row.get::<_, i64>(12).db()? as u64,
            failed_jobs: row.get::<_, i64>(13).db()? as u64,
            generation: row.get::<_, i64>(14).db()? as u64,
        };
        builders.insert(id, builder);
    }
    Ok(builders)
}

fn load_jobs(conn: &Connection) -> ikubuilder_core::Result<BTreeMap<Uuid, BuildJob>> {
    let artifacts = load_job_artifacts(conn)?;
    let dependencies = load_job_dependencies(conn)?;
    let produces = load_string_lists(conn, "job_produces")?;
    let missing = load_string_lists(conn, "job_missing")?;
    let present = load_string_lists(conn, "job_present")?;

    let mut jobs = BTreeMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT id, port_id, port_name, version, revision, category, recipe_path, \
             target_architecture, secondary_architecture, tree_revision, state, \
             created_at, updated_at, started_at, finished_at, assigned_to, attempts, \
             error, log_lines, last_log_at FROM jobs",
        )
        .db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let id_text: String = row.get(0).db()?;
        let id = parse_uuid(&id_text, "job id")?;
        let state_text: String = row.get(10).db()?;
        let assigned_to: Option<String> = row.get(15).db()?;
        let spec = JobSpec {
            port_id: row.get(1).db()?,
            port_name: row.get(2).db()?,
            version: row.get(3).db()?,
            revision: row.get::<_, i64>(4).db()? as u32,
            category: row.get(5).db()?,
            recipe_path: row.get(6).db()?,
            target_architecture: row.get(7).db()?,
            secondary_architecture: row.get(8).db()?,
            tree_revision: row.get(9).db()?,
            artifacts: artifacts.get(&id).cloned().unwrap_or_default(),
            dependencies: dependencies.get(&id).cloned().unwrap_or_default(),
            produces: produces.get(&id).cloned().unwrap_or_default(),
            missing: missing.get(&id).cloned().unwrap_or_default(),
            present: present.get(&id).cloned().unwrap_or_default(),
        };
        let job = BuildJob {
            id,
            spec,
            state: enum_from_db(&state_text, "job state")?,
            created_at: row.get::<_, i64>(11).db()? as u64,
            updated_at: row.get::<_, i64>(12).db()? as u64,
            started_at: row.get::<_, Option<i64>>(13).db()?.map(|v| v as u64),
            finished_at: row.get::<_, Option<i64>>(14).db()?.map(|v| v as u64),
            assigned_to: assigned_to
                .as_deref()
                .map(|value| parse_uuid(value, "job assigned builder"))
                .transpose()?,
            attempts: row.get::<_, i64>(16).db()? as u32,
            error: row.get(17).db()?,
            log_lines: row.get::<_, i64>(18).db()? as u64,
            last_log_at: row.get::<_, Option<i64>>(19).db()?.map(|v| v as u64),
        };
        jobs.insert(id, job);
    }
    Ok(jobs)
}

fn load_job_artifacts(
    conn: &Connection,
) -> ikubuilder_core::Result<HashMap<Uuid, Vec<ArtifactSpec>>> {
    let mut result: HashMap<Uuid, Vec<ArtifactSpec>> = HashMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT job_id, name, version, versioned_name, hpkg_name, architecture, \
             extension FROM job_artifacts ORDER BY job_id, position",
        )
        .db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let job_id: String = row.get(0).db()?;
        let job_id = parse_uuid(&job_id, "artifact job id")?;
        result.entry(job_id).or_default().push(ArtifactSpec {
            name: row.get(1).db()?,
            version: row.get(2).db()?,
            versioned_name: row.get(3).db()?,
            hpkg_name: row.get(4).db()?,
            architecture: row.get(5).db()?,
            extension: row.get(6).db()?,
        });
    }
    Ok(result)
}

fn load_job_dependencies(
    conn: &Connection,
) -> ikubuilder_core::Result<HashMap<Uuid, Vec<PackageRef>>> {
    let mut result: HashMap<Uuid, Vec<PackageRef>> = HashMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT job_id, versioned_name, hpkg_name, present \
             FROM job_dependencies ORDER BY job_id, position",
        )
        .db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let job_id: String = row.get(0).db()?;
        let job_id = parse_uuid(&job_id, "dependency job id")?;
        result.entry(job_id).or_default().push(PackageRef {
            versioned_name: row.get(1).db()?,
            hpkg_name: row.get(2).db()?,
            present: row.get::<_, i64>(3).db()? != 0,
        });
    }
    Ok(result)
}

fn load_string_lists(
    conn: &Connection,
    table: &str,
) -> ikubuilder_core::Result<HashMap<Uuid, Vec<String>>> {
    let mut result: HashMap<Uuid, Vec<String>> = HashMap::new();
    let sql = format!(
        "SELECT job_id, versioned_name FROM {} ORDER BY job_id, position",
        table
    );
    let mut stmt = conn.prepare(&sql).db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let job_id: String = row.get(0).db()?;
        let job_id = parse_uuid(&job_id, "package list job id")?;
        result.entry(job_id).or_default().push(row.get(1).db()?);
    }
    Ok(result)
}

fn load_runs(conn: &Connection) -> ikubuilder_core::Result<BTreeMap<Uuid, BuildRun>> {
    let mut run_jobs: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT run_id, job_id FROM run_jobs ORDER BY run_id, position")
            .db()?;
        let mut rows = stmt.query([]).db()?;
        while let Some(row) = rows.next().db()? {
            let run_id: String = row.get(0).db()?;
            let job_id: String = row.get(1).db()?;
            let run_id = parse_uuid(&run_id, "run id")?;
            let job_id = parse_uuid(&job_id, "run job id")?;
            run_jobs.entry(run_id).or_default().push(job_id);
        }
    }

    let mut runs = BTreeMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT id, mode, created_at, sequence, finished_at, revision, architectures \
             FROM runs",
        )
        .db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let id_text: String = row.get(0).db()?;
        let id = parse_uuid(&id_text, "run id")?;
        let mode_text: String = row.get(1).db()?;
        let architectures: String = row.get(6).db()?;
        let run = BuildRun {
            id,
            mode: enum_from_db(&mode_text, "run mode")?,
            created_at: row.get::<_, i64>(2).db()? as u64,
            sequence: row.get::<_, i64>(3).db()? as u64,
            finished_at: row.get::<_, Option<i64>>(4).db()?.map(|v| v as u64),
            revision: row.get(5).db()?,
            architectures: serde_json::from_str(&architectures)?,
            job_ids: run_jobs.remove(&id).unwrap_or_default(),
        };
        runs.insert(id, run);
    }
    Ok(runs)
}

fn load_processed_revisions(
    conn: &Connection,
) -> ikubuilder_core::Result<BTreeMap<String, String>> {
    let mut revisions = BTreeMap::new();
    let mut stmt = conn
        .prepare("SELECT architecture, revision FROM processed_revisions")
        .db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        revisions.insert(row.get(0).db()?, row.get(1).db()?);
    }
    Ok(revisions)
}

fn load_available(
    conn: &Connection,
) -> ikubuilder_core::Result<BTreeMap<String, BTreeSet<String>>> {
    let mut available: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut stmt = conn
        .prepare("SELECT architecture, name FROM available")
        .db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let architecture: String = row.get(0).db()?;
        let name: String = row.get(1).db()?;
        available.entry(architecture).or_default().insert(name);
    }
    Ok(available)
}

#[derive(Default)]
struct Delta {
    builders_upsert: Vec<BuilderInfo>,
    builders_remove: Vec<Uuid>,
    jobs_upsert: Vec<BuildJob>,
    jobs_remove: Vec<Uuid>,
    runs_upsert: Vec<BuildRun>,
    runs_remove: Vec<Uuid>,
    available_added: Vec<(String, String)>,
    available_removed: Vec<(String, String)>,
    processed_revisions_upsert: Vec<(String, String)>,
    processed_revisions_remove: Vec<String>,
}

fn compute_delta(old: &State, new: &State) -> Delta {
    let mut delta = Delta::default();
    for (id, builder) in &new.builders {
        if old.builders.get(id) != Some(builder) {
            delta.builders_upsert.push(builder.clone());
        }
    }
    for id in old.builders.keys() {
        if !new.builders.contains_key(id) {
            delta.builders_remove.push(*id);
        }
    }
    for (id, job) in &new.jobs {
        if old.jobs.get(id) != Some(job) {
            delta.jobs_upsert.push(job.clone());
        }
    }
    for id in old.jobs.keys() {
        if !new.jobs.contains_key(id) {
            delta.jobs_remove.push(*id);
        }
    }
    for (id, run) in &new.runs {
        if old.runs.get(id) != Some(run) {
            delta.runs_upsert.push(run.clone());
        }
    }
    for id in old.runs.keys() {
        if !new.runs.contains_key(id) {
            delta.runs_remove.push(*id);
        }
    }
    for (architecture, names) in &new.available {
        let old_names = old.available.get(architecture);
        for name in names {
            if old_names.is_none_or(|old_names| !old_names.contains(name)) {
                delta
                    .available_added
                    .push((architecture.clone(), name.clone()));
            }
        }
    }
    for (architecture, names) in &old.available {
        let new_names = new.available.get(architecture);
        for name in names {
            if new_names.is_none_or(|new_names| !new_names.contains(name)) {
                delta
                    .available_removed
                    .push((architecture.clone(), name.clone()));
            }
        }
    }
    for (architecture, revision) in &new.processed_revisions {
        if old.processed_revisions.get(architecture) != Some(revision) {
            delta
                .processed_revisions_upsert
                .push((architecture.clone(), revision.clone()));
        }
    }
    for architecture in old.processed_revisions.keys() {
        if !new.processed_revisions.contains_key(architecture) {
            delta.processed_revisions_remove.push(architecture.clone());
        }
    }
    delta
}

fn apply_delta(old: &mut State, delta: Delta, new: &State) {
    old.started_at = new.started_at;
    old.build_status = new.build_status.clone();
    old.ports_tree_head = new.ports_tree_head.clone();
    old.ports_tree_origin = new.ports_tree_origin.clone();

    for builder in delta.builders_upsert {
        old.builders.insert(builder.id, builder);
    }
    for id in delta.builders_remove {
        old.builders.remove(&id);
    }
    for job in delta.jobs_upsert {
        old.jobs.insert(job.id, job);
    }
    for id in delta.jobs_remove {
        old.jobs.remove(&id);
    }
    for run in delta.runs_upsert {
        old.runs.insert(run.id, run);
    }
    for id in delta.runs_remove {
        old.runs.remove(&id);
    }
    for (architecture, name) in delta.available_added {
        old.available.entry(architecture).or_default().insert(name);
    }
    for (architecture, name) in delta.available_removed {
        if let Some(names) = old.available.get_mut(&architecture) {
            names.remove(&name);
        }
        if old
            .available
            .get(&architecture)
            .is_some_and(|names| names.is_empty())
        {
            old.available.remove(&architecture);
        }
    }
    for (architecture, revision) in delta.processed_revisions_upsert {
        old.processed_revisions.insert(architecture, revision);
    }
    for architecture in delta.processed_revisions_remove {
        old.processed_revisions.remove(&architecture);
    }
}

fn write_delta(conn: &mut Connection, delta: &Delta, state: &State) -> ikubuilder_core::Result<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .db()?;

    tx.execute(
        "INSERT INTO server_state (id, started_at, build_status, ports_tree_head, \
         ports_tree_origin) VALUES (1, ?1, ?2, ?3, ?4) \
         ON CONFLICT(id) DO UPDATE SET started_at = excluded.started_at, \
         build_status = excluded.build_status, ports_tree_head = excluded.ports_tree_head, \
         ports_tree_origin = excluded.ports_tree_origin",
        params![
            state.started_at as i64,
            state.build_status,
            state.ports_tree_head,
            state.ports_tree_origin,
        ],
    )
    .db()?;

    for id in &delta.builders_remove {
        tx.execute(
            "DELETE FROM builders WHERE id = ?1",
            params![id.to_string()],
        )
        .db()?;
    }
    for builder in &delta.builders_upsert {
        upsert_builder(&tx, builder)?;
    }

    for id in &delta.jobs_remove {
        tx.execute("DELETE FROM jobs WHERE id = ?1", params![id.to_string()])
            .db()?;
    }
    for job in &delta.jobs_upsert {
        upsert_job(&tx, job)?;
    }

    for id in &delta.runs_remove {
        tx.execute("DELETE FROM runs WHERE id = ?1", params![id.to_string()])
            .db()?;
    }
    for run in &delta.runs_upsert {
        upsert_run(&tx, run)?;
    }

    {
        let mut insert = tx
            .prepare_cached("INSERT OR IGNORE INTO available (architecture, name) VALUES (?1, ?2)")
            .db()?;
        for (architecture, name) in &delta.available_added {
            insert.execute(params![architecture, name]).db()?;
        }
    }
    {
        let mut delete = tx
            .prepare_cached("DELETE FROM available WHERE architecture = ?1 AND name = ?2")
            .db()?;
        for (architecture, name) in &delta.available_removed {
            delete.execute(params![architecture, name]).db()?;
        }
    }
    {
        let mut upsert = tx
            .prepare_cached(
                "INSERT INTO processed_revisions (architecture, revision) VALUES (?1, ?2) \
                 ON CONFLICT(architecture) DO UPDATE SET revision = excluded.revision",
            )
            .db()?;
        for (architecture, revision) in &delta.processed_revisions_upsert {
            upsert.execute(params![architecture, revision]).db()?;
        }
    }
    {
        let mut delete = tx
            .prepare_cached("DELETE FROM processed_revisions WHERE architecture = ?1")
            .db()?;
        for architecture in &delta.processed_revisions_remove {
            delete.execute(params![architecture]).db()?;
        }
    }

    tx.commit().db()?;
    Ok(())
}

fn upsert_builder(conn: &Connection, builder: &BuilderInfo) -> ikubuilder_core::Result<()> {
    let secondary = serde_json::to_string(&builder.secondary_architectures)?;
    let labels = serde_json::to_string(&builder.labels)?;
    let state = enum_to_db(&builder.state)?;
    conn.prepare_cached(
        "INSERT INTO builders (id, name, hostname, architecture, target_architecture, \
         secondary_architectures, capacity, labels, registered_at, last_seen, state, \
         current_job, completed_jobs, failed_jobs, generation) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, \
         hostname = excluded.hostname, architecture = excluded.architecture, \
         target_architecture = excluded.target_architecture, \
         secondary_architectures = excluded.secondary_architectures, \
         capacity = excluded.capacity, labels = excluded.labels, \
         registered_at = excluded.registered_at, last_seen = excluded.last_seen, \
         state = excluded.state, current_job = excluded.current_job, \
         completed_jobs = excluded.completed_jobs, failed_jobs = excluded.failed_jobs, \
         generation = excluded.generation",
    )
    .db()?
    .execute(params![
        builder.id.to_string(),
        builder.name,
        builder.hostname,
        builder.architecture,
        builder.target_architecture,
        secondary,
        builder.capacity as i64,
        labels,
        builder.registered_at as i64,
        builder.last_seen as i64,
        state,
        builder.current_job.map(|id| id.to_string()),
        builder.completed_jobs as i64,
        builder.failed_jobs as i64,
        builder.generation as i64,
    ])
    .db()?;
    Ok(())
}

fn upsert_job(conn: &Connection, job: &BuildJob) -> ikubuilder_core::Result<()> {
    let job_id = job.id.to_string();
    conn.prepare_cached("DELETE FROM job_artifacts WHERE job_id = ?1")
        .db()?
        .execute(params![job_id])
        .db()?;
    conn.prepare_cached("DELETE FROM job_dependencies WHERE job_id = ?1")
        .db()?
        .execute(params![job_id])
        .db()?;
    conn.prepare_cached("DELETE FROM job_produces WHERE job_id = ?1")
        .db()?
        .execute(params![job_id])
        .db()?;
    conn.prepare_cached("DELETE FROM job_missing WHERE job_id = ?1")
        .db()?
        .execute(params![job_id])
        .db()?;
    conn.prepare_cached("DELETE FROM job_present WHERE job_id = ?1")
        .db()?
        .execute(params![job_id])
        .db()?;

    let state = enum_to_db(&job.state)?;
    conn.prepare_cached(
        "INSERT INTO jobs (id, port_id, port_name, version, revision, category, \
         recipe_path, target_architecture, secondary_architecture, tree_revision, \
         state, created_at, updated_at, started_at, finished_at, assigned_to, \
         attempts, error, log_lines, last_log_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
         ?15, ?16, ?17, ?18, ?19, ?20) \
         ON CONFLICT(id) DO UPDATE SET port_id = excluded.port_id, \
         port_name = excluded.port_name, version = excluded.version, \
         revision = excluded.revision, category = excluded.category, \
         recipe_path = excluded.recipe_path, \
         target_architecture = excluded.target_architecture, \
         secondary_architecture = excluded.secondary_architecture, \
         tree_revision = excluded.tree_revision, state = excluded.state, \
         created_at = excluded.created_at, updated_at = excluded.updated_at, \
         started_at = excluded.started_at, finished_at = excluded.finished_at, \
         assigned_to = excluded.assigned_to, attempts = excluded.attempts, \
         error = excluded.error, log_lines = excluded.log_lines, \
         last_log_at = excluded.last_log_at",
    )
    .db()?
    .execute(params![
        job_id,
        job.spec.port_id,
        job.spec.port_name,
        job.spec.version,
        job.spec.revision as i64,
        job.spec.category,
        job.spec.recipe_path,
        job.spec.target_architecture,
        job.spec.secondary_architecture,
        job.spec.tree_revision,
        state,
        job.created_at as i64,
        job.updated_at as i64,
        job.started_at.map(|v| v as i64),
        job.finished_at.map(|v| v as i64),
        job.assigned_to.map(|id| id.to_string()),
        job.attempts as i64,
        job.error,
        job.log_lines as i64,
        job.last_log_at.map(|v| v as i64),
    ])
    .db()?;

    {
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO job_artifacts (job_id, position, name, version, \
                 versioned_name, hpkg_name, architecture, extension) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .db()?;
        for (position, artifact) in job.spec.artifacts.iter().enumerate() {
            stmt.execute(params![
                job_id,
                position as i64,
                artifact.name,
                artifact.version,
                artifact.versioned_name,
                artifact.hpkg_name,
                artifact.architecture,
                artifact.extension,
            ])
            .db()?;
        }
    }
    {
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO job_dependencies (job_id, position, versioned_name, \
                 hpkg_name, present) VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .db()?;
        for (position, dependency) in job.spec.dependencies.iter().enumerate() {
            stmt.execute(params![
                job_id,
                position as i64,
                dependency.versioned_name,
                dependency.hpkg_name,
                if dependency.present { 1_i64 } else { 0_i64 },
            ])
            .db()?;
        }
    }
    insert_string_list(conn, "job_produces", &job_id, &job.spec.produces)?;
    insert_string_list(conn, "job_missing", &job_id, &job.spec.missing)?;
    insert_string_list(conn, "job_present", &job_id, &job.spec.present)?;
    Ok(())
}

fn insert_string_list(
    conn: &Connection,
    table: &str,
    job_id: &str,
    values: &[String],
) -> ikubuilder_core::Result<()> {
    let sql = format!(
        "INSERT INTO {} (job_id, position, versioned_name) VALUES (?1, ?2, ?3)",
        table
    );
    let mut stmt = conn.prepare_cached(&sql).db()?;
    for (position, value) in values.iter().enumerate() {
        stmt.execute(params![job_id, position as i64, value]).db()?;
    }
    Ok(())
}

fn upsert_run(conn: &Connection, run: &BuildRun) -> ikubuilder_core::Result<()> {
    let run_id = run.id.to_string();
    conn.prepare_cached("DELETE FROM run_jobs WHERE run_id = ?1")
        .db()?
        .execute(params![run_id])
        .db()?;
    let mode = enum_to_db(&run.mode)?;
    let architectures = serde_json::to_string(&run.architectures)?;
    conn.prepare_cached(
        "INSERT INTO runs (id, mode, created_at, sequence, finished_at, revision, architectures) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT(id) DO UPDATE SET mode = excluded.mode, \
         created_at = excluded.created_at, sequence = excluded.sequence, \
         finished_at = excluded.finished_at, revision = excluded.revision, \
         architectures = excluded.architectures",
    )
    .db()?
    .execute(params![
        run_id,
        mode,
        run.created_at as i64,
        run.sequence as i64,
        run.finished_at.map(|v| v as i64),
        run.revision,
        architectures,
    ])
    .db()?;

    let mut stmt = conn
        .prepare_cached("INSERT INTO run_jobs (run_id, job_id, position) VALUES (?1, ?2, ?3)")
        .db()?;
    for (position, job_id) in run.job_ids.iter().enumerate() {
        stmt.execute(params![run_id, job_id.to_string(), position as i64])
            .db()?;
    }
    Ok(())
}

fn validate_architecture_component(architecture: &str) -> ikubuilder_core::Result<()> {
    if architecture.is_empty()
        || !architecture
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(ikubuilder_core::Error::msg(format!(
            "invalid package architecture '{}'",
            architecture
        )));
    }
    Ok(())
}

fn artifact_package_architecture(name: &str) -> ikubuilder_core::Result<String> {
    validate_artifact_name(name)?;
    let architecture = architecture_from_hpkg(name).ok_or_else(|| {
        ikubuilder_core::Error::msg(format!(
            "artifact '{}' has no package architecture suffix",
            name
        ))
    })?;
    validate_architecture_component(&architecture)?;
    Ok(architecture)
}

fn package_file_is_any(path: &Path, name: &str) -> bool {
    if name.ends_with(".hpkg") {
        return architecture_from_hpkg(name).as_deref() == Some(Arch::ANY);
    }
    if name.ends_with(".DependencyInfo") {
        return DependencyInfo::read(path)
            .map(|info| architecture_key(&info.architecture) == Arch::ANY)
            .unwrap_or(false);
    }
    false
}

fn list_architecture_repositories(repositories_dir: &Path) -> ikubuilder_core::Result<Vec<String>> {
    let Ok(entries) = fs::read_dir(repositories_dir) else {
        return Ok(Vec::new());
    };
    let mut architectures = BTreeSet::new();
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let architecture = architecture_key(&entry.file_name().to_string_lossy());
        if architecture == Arch::ANY || validate_architecture_component(&architecture).is_err() {
            continue;
        }
        architectures.insert(architecture);
    }
    Ok(architectures.into_iter().collect())
}

fn copy_file_if_missing(source: &Path, target: &Path) -> ikubuilder_core::Result<bool> {
    if target.exists() {
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(ikubuilder_core::Error::Io)?;
    }
    fs::copy(source, target).map_err(ikubuilder_core::Error::Io)?;
    Ok(true)
}

fn copy_any_packages(
    source_packages: &Path,
    target_packages: &Path,
) -> ikubuilder_core::Result<()> {
    let Ok(entries) = fs::read_dir(source_packages) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if package_file_is_any(&path, &name) {
            copy_file_if_missing(&path, &target_packages.join(&name))?;
        }
    }
    Ok(())
}

fn distribute_any_staging(
    repositories_dir: &Path,
    architectures: &BTreeSet<String>,
) -> ikubuilder_core::Result<()> {
    if architectures.is_empty() {
        return Ok(());
    }
    let staging = repositories_dir.join(Arch::ANY).join("packages");
    if !staging.is_dir() {
        return Ok(());
    }
    let entries = fs::read_dir(&staging).map_err(ikubuilder_core::Error::Io)?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !package_file_is_any(&path, &name) {
            continue;
        }
        for architecture in architectures {
            let packages_dir = repositories_dir.join(architecture).join("packages");
            fs::create_dir_all(&packages_dir).map_err(ikubuilder_core::Error::Io)?;
            copy_file_if_missing(&path, &packages_dir.join(&name))?;
        }
        fs::remove_file(&path).map_err(ikubuilder_core::Error::Io)?;
    }
    let _ = fs::remove_dir(&staging);
    if let Some(any_dir) = staging.parent() {
        let _ = fs::remove_dir(any_dir);
    }
    Ok(())
}

fn detect_legacy_package_architecture(
    path: &Path,
    name: &str,
) -> ikubuilder_core::Result<Option<String>> {
    let architecture = if name.ends_with(".hpkg") {
        match architecture_from_hpkg(name) {
            Some(architecture) => architecture,
            None => {
                tracing::warn!(
                    "leaving package with unparseable architecture at {}",
                    path.display()
                );
                return Ok(None);
            }
        }
    } else if name.ends_with(".DependencyInfo") {
        match DependencyInfo::read(path) {
            Ok(info) => architecture_key(&info.architecture),
            Err(error) => {
                tracing::warn!(
                    "leaving dependency info {} unmigrated: {}",
                    path.display(),
                    error
                );
                return Ok(None);
            }
        }
    } else {
        return Ok(None);
    };
    validate_architecture_component(&architecture)?;
    Ok(Some(architecture))
}

fn move_file_if_missing(source: &Path, target: &Path) -> ikubuilder_core::Result<bool> {
    if target.exists() {
        tracing::warn!(
            "leaving legacy package {} unmigrated because {} already exists",
            source.display(),
            target.display()
        );
        return Ok(false);
    }
    fs::rename(source, target).or_else(|_| {
        fs::copy(source, target).map_err(ikubuilder_core::Error::Io)?;
        fs::remove_file(source).map_err(ikubuilder_core::Error::Io)?;
        Ok::<(), ikubuilder_core::Error>(())
    })?;
    Ok(true)
}

fn stage_any_file(path: &Path, repositories_dir: &Path) -> ikubuilder_core::Result<()> {
    let Some(name) = path.file_name() else {
        return Ok(());
    };
    let staging = repositories_dir.join(Arch::ANY).join("packages");
    fs::create_dir_all(&staging).map_err(ikubuilder_core::Error::Io)?;
    let target = staging.join(name);
    if target.exists() {
        fs::remove_file(path).map_err(ikubuilder_core::Error::Io)?;
        return Ok(());
    }
    fs::rename(path, &target).or_else(|_| {
        fs::copy(path, &target).map_err(ikubuilder_core::Error::Io)?;
        fs::remove_file(path).map_err(ikubuilder_core::Error::Io)?;
        Ok::<(), ikubuilder_core::Error>(())
    })
}

fn migrate_legacy_packages(
    data_dir: &Path,
    repositories_dir: &Path,
    default_architecture: Option<&str>,
) -> ikubuilder_core::Result<()> {
    let legacy_packages = data_dir.join("packages");
    let staging_any = repositories_dir.join(Arch::ANY).join("packages");
    let has_staging = staging_any.is_dir();
    let mut legacy_files = Vec::new();
    if legacy_packages.is_dir() {
        for entry in fs::read_dir(&legacy_packages)
            .map_err(ikubuilder_core::Error::Io)?
            .flatten()
        {
            let path = entry.path();
            if path.is_file() {
                legacy_files.push(path);
            } else if path.is_dir() {
                if let Ok(files) = fs::read_dir(&path) {
                    for file in files.flatten() {
                        let file_path = file.path();
                        if file_path.is_file() {
                            legacy_files.push(file_path);
                        }
                    }
                }
            }
        }
    }

    let mut normal_files: Vec<(PathBuf, String, String)> = Vec::new();
    let mut any_files: Vec<(PathBuf, String)> = Vec::new();
    for path in legacy_files {
        let Some(name) = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(ToString::to_string)
        else {
            continue;
        };
        let Some(architecture) = detect_legacy_package_architecture(&path, &name)? else {
            continue;
        };
        if architecture == Arch::ANY {
            any_files.push((path, name));
        } else {
            normal_files.push((path, name, architecture));
        }
    }

    let mut architectures: BTreeSet<String> = list_architecture_repositories(repositories_dir)?
        .into_iter()
        .collect();
    for (_, _, architecture) in &normal_files {
        architectures.insert(architecture.clone());
    }
    if legacy_packages.exists() || has_staging {
        if let Some(default) = default_architecture.map(architecture_key) {
            if !default.is_empty()
                && default != Arch::ANY
                && validate_architecture_component(&default).is_ok()
            {
                architectures.insert(default);
            }
        }
    }
    for architecture in &architectures {
        fs::create_dir_all(repositories_dir.join(architecture).join("packages"))
            .map_err(ikubuilder_core::Error::Io)?;
    }

    for (path, name, architecture) in normal_files {
        let target = repositories_dir
            .join(&architecture)
            .join("packages")
            .join(&name);
        if move_file_if_missing(&path, &target)? {
            tracing::info!(
                "migrated legacy package {} to repositories/{}/packages/",
                name,
                architecture
            );
        }
    }

    for (path, name) in any_files {
        if architectures.is_empty() {
            stage_any_file(&path, repositories_dir)?;
            continue;
        }
        for architecture in &architectures {
            let target = repositories_dir
                .join(architecture)
                .join("packages")
                .join(&name);
            copy_file_if_missing(&path, &target)?;
        }
        fs::remove_file(&path).map_err(ikubuilder_core::Error::Io)?;
        tracing::info!(
            "migrated legacy any package {} to {} architecture repositories",
            name,
            architectures.len()
        );
    }

    distribute_any_staging(repositories_dir, &architectures)?;

    if legacy_packages.is_dir() {
        if let Ok(entries) = fs::read_dir(&legacy_packages) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let _ = fs::remove_dir(&path);
                }
            }
        }
        let _ = fs::remove_dir(&legacy_packages);
    }
    Ok(())
}

fn validate_artifact_name(name: &str) -> ikubuilder_core::Result<()> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(ikubuilder_core::Error::msg(format!(
            "invalid artifact name '{}'",
            name
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ikubuilder_protocol::{BuilderState, EnqueueMode, JobSpec, PackageRef};

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "ikubuilder-buildmaster-state-test-{}",
            Uuid::new_v4()
        ))
    }

    #[test]
    fn scan_available_tracks_package_revision_and_architecture() {
        let dir = temp_dir();
        let store = Store::open(&dir).expect("open test store");
        fs::create_dir_all(store.packages_dir_for("x86_64")).unwrap();
        fs::create_dir_all(store.packages_dir_for("riscv64")).unwrap();
        fs::write(
            store
                .packages_dir_for("x86_64")
                .join("foo-1.2-3-x86_64.hpkg"),
            b"hpkg",
        )
        .unwrap();
        fs::write(
            store
                .packages_dir_for("x86_64")
                .join("foo-1.2-4-x86_64.hpkg"),
            b"hpkg",
        )
        .unwrap();
        fs::write(
            store
                .packages_dir_for("riscv64")
                .join("foo-1.2-4-riscv64.hpkg"),
            b"hpkg",
        )
        .unwrap();
        fs::write(
            store.packages_dir_for("x86_64").join("bar-1.0-1-any.hpkg"),
            b"hpkg",
        )
        .unwrap();
        fs::write(
            store.packages_dir_for("riscv64").join("bar-1.0-1-any.hpkg"),
            b"hpkg",
        )
        .unwrap();

        let available = store.scan_available();
        assert!(available["x86_64"].contains("foo-1.2-3"));
        assert!(available["x86_64"].contains("foo-1.2-4"));
        assert!(!available["x86_64"].contains("foo-1.2"));
        assert!(!available["x86_64"].contains("bar-1.0-1"));
        assert!(available["riscv64"].contains("foo-1.2-4"));
        assert!(!available["riscv64"].contains("foo-1.2-3"));
        assert!(available["any"].contains("bar-1.0-1"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn promote_staged_artifact_uses_architecture_directory() {
        let dir = temp_dir();
        let store = Store::open(&dir).expect("open test store");
        let job_id = Uuid::new_v4();
        let name = "foo-1.2-3-riscv64.hpkg";
        store
            .store_staged_artifact(job_id, 1, name, b"hpkg")
            .expect("stage artifact");
        let target = store
            .promote_staged_artifact(job_id, 1, name, "riscv64")
            .expect("promote artifact");
        assert_eq!(target, store.packages_dir_for("riscv64").join(name));
        assert!(target.is_file());
        assert!(!store
            .staged_artifact_path(job_id, 1, name)
            .expect("staged path")
            .exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn promotes_any_artifact_into_each_architecture_repository() {
        let dir = temp_dir();
        let store = Store::open(&dir).expect("open test store");
        store
            .ensure_architecture_repository("x86_64")
            .expect("ensure x86_64 repository");
        store
            .ensure_architecture_repository("riscv64")
            .expect("ensure riscv64 repository");
        let job_id = Uuid::new_v4();
        let name = "bar-1.0-1-any.hpkg";
        store
            .store_staged_artifact(job_id, 1, name, b"hpkg")
            .expect("stage any artifact");
        let promoted = store
            .promote_staged_artifact(job_id, 1, name, "x86_64")
            .expect("promote any artifact");
        assert_eq!(promoted, store.packages_dir_for("x86_64").join(name));
        assert!(store.packages_dir_for("x86_64").join(name).is_file());
        assert!(store.packages_dir_for("riscv64").join(name).is_file());
        assert!(!store.repositories_dir.join("any").exists());
        assert!(!store
            .staged_artifact_path(job_id, 1, name)
            .expect("staged path")
            .exists());

        store
            .ensure_architecture_repository("arm64")
            .expect("ensure arm64 repository");
        assert!(store.packages_dir_for("arm64").join(name).is_file());

        let available = store.scan_available();
        assert!(available["any"].contains("bar-1.0-1"));
        assert!(available
            .get("x86_64")
            .is_none_or(|names| !names.contains("bar-1.0-1")));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_legacy_flat_packages_into_repository_directories() {
        let dir = temp_dir();
        let packages_dir = dir.join("packages");
        fs::create_dir_all(&packages_dir).expect("create packages dir");
        fs::write(packages_dir.join("foo-1.2-3-x86_64.hpkg"), b"hpkg").unwrap();
        fs::write(packages_dir.join("bar-1.0-1-riscv64.hpkg"), b"hpkg").unwrap();
        fs::write(packages_dir.join("portable-1.0-1-any.hpkg"), b"hpkg").unwrap();
        let info = DependencyInfo {
            name: "baz".to_string(),
            version: "2.0".to_string(),
            revision: 1,
            architecture: "riscv64".to_string(),
            provides: vec!["baz = 2.0".to_string()],
            requires: Vec::new(),
            build_requires: Vec::new(),
            build_prerequires: Vec::new(),
            test_requires: Vec::new(),
        };
        fs::write(
            packages_dir.join("baz-2.0-1.DependencyInfo"),
            serde_json::to_vec(&info).expect("serialize dependency info"),
        )
        .unwrap();

        let store = Store::open(&dir).expect("open and migrate store");
        assert!(!packages_dir.join("foo-1.2-3-x86_64.hpkg").exists());
        assert!(!packages_dir.join("bar-1.0-1-riscv64.hpkg").exists());
        assert!(!packages_dir.join("baz-2.0-1.DependencyInfo").exists());
        assert!(!packages_dir.exists());
        assert_eq!(
            store.packages_dir_for("x86_64"),
            dir.join("repositories/x86_64/packages")
        );
        assert!(store
            .packages_dir_for("x86_64")
            .join("foo-1.2-3-x86_64.hpkg")
            .is_file());
        assert!(store
            .packages_dir_for("riscv64")
            .join("bar-1.0-1-riscv64.hpkg")
            .is_file());
        assert!(store
            .packages_dir_for("riscv64")
            .join("baz-2.0-1.DependencyInfo")
            .is_file());
        assert!(store
            .packages_dir_for("x86_64")
            .join("portable-1.0-1-any.hpkg")
            .is_file());
        assert!(store
            .packages_dir_for("riscv64")
            .join("portable-1.0-1-any.hpkg")
            .is_file());
        assert!(!dir.join("repositories/any").exists());
        assert_eq!(
            store
                .artifact_path("foo-1.2-3-x86_64.hpkg")
                .expect("artifact path"),
            store
                .packages_dir_for("x86_64")
                .join("foo-1.2-3-x86_64.hpkg")
        );
        let available = store.scan_available();
        assert!(available["x86_64"].contains("foo-1.2-3"));
        assert!(available["riscv64"].contains("bar-1.0-1"));
        assert!(available["riscv64"].contains("baz-2.0-1"));
        assert!(available["any"].contains("portable-1.0-1"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_intermediate_packages_layout_into_repositories() {
        let dir = temp_dir();
        let arch_dir = dir.join("packages/riscv64");
        let any_dir = dir.join("packages/any");
        fs::create_dir_all(&arch_dir).expect("create legacy arch dir");
        fs::create_dir_all(&any_dir).expect("create legacy any dir");
        fs::write(arch_dir.join("foo-1.0-1-riscv64.hpkg"), b"hpkg").unwrap();
        fs::write(any_dir.join("bar-1.0-1-any.hpkg"), b"hpkg").unwrap();

        let store = Store::open(&dir).expect("open and migrate store");
        assert!(!dir.join("packages").exists());
        assert!(dir
            .join("repositories/riscv64/packages/foo-1.0-1-riscv64.hpkg")
            .is_file());
        assert!(dir
            .join("repositories/riscv64/packages/bar-1.0-1-any.hpkg")
            .is_file());
        assert!(!dir.join("repositories/any").exists());
        let available = store.scan_available();
        assert!(available["riscv64"].contains("foo-1.0-1"));
        assert!(available["any"].contains("bar-1.0-1"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_old_any_repository_into_architecture_repositories() {
        let dir = temp_dir();
        {
            let store = Store::open(&dir).expect("open test store");
            store
                .ensure_architecture_repository("x86_64")
                .expect("ensure x86_64 repository");
            store
                .ensure_architecture_repository("riscv64")
                .expect("ensure riscv64 repository");
        }
        let staging = dir.join("repositories/any/packages");
        fs::create_dir_all(&staging).expect("create legacy any staging");
        fs::write(staging.join("portable-1.0-1-any.hpkg"), b"hpkg").unwrap();

        let store = Store::open(&dir).expect("reopen and migrate store");
        assert!(!dir.join("repositories/any").exists());
        assert!(store
            .packages_dir_for("x86_64")
            .join("portable-1.0-1-any.hpkg")
            .is_file());
        assert!(store
            .packages_dir_for("riscv64")
            .join("portable-1.0-1-any.hpkg")
            .is_file());
        let available = store.scan_available();
        assert!(available["any"].contains("portable-1.0-1"));

        let _ = fs::remove_dir_all(dir);
    }

    fn sample_state() -> State {
        let builder_id = Uuid::new_v4();
        let job_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let job = BuildJob {
            id: job_id,
            spec: JobSpec {
                port_id: "foo-1.2-3".to_string(),
                port_name: "foo".to_string(),
                version: "1.2".to_string(),
                revision: 3,
                category: "dev-libs".to_string(),
                recipe_path: "dev-libs/foo/foo-1.2.recipe".to_string(),
                target_architecture: "x86_64".to_string(),
                secondary_architecture: Some("x86".to_string()),
                tree_revision: Some("deadbeef".to_string()),
                artifacts: vec![ArtifactSpec {
                    name: "foo".to_string(),
                    version: "1.2".to_string(),
                    versioned_name: "foo-1.2-3".to_string(),
                    hpkg_name: "foo-1.2-3-x86_64.hpkg".to_string(),
                    architecture: "x86_64".to_string(),
                    extension: String::new(),
                }],
                dependencies: vec![PackageRef {
                    versioned_name: "bar-1.0-1".to_string(),
                    hpkg_name: "bar-1.0-1-x86_64.hpkg".to_string(),
                    present: true,
                }],
                produces: vec!["foo-1.2-3".to_string()],
                missing: vec!["bar-1.0-1".to_string()],
                present: vec!["baz-2.0-1".to_string()],
            },
            state: JobState::Running,
            created_at: 10,
            updated_at: 20,
            started_at: Some(15),
            finished_at: None,
            assigned_to: Some(builder_id),
            attempts: 2,
            error: Some("warnings".to_string()),
            log_lines: 42,
            last_log_at: Some(18),
        };
        let builder = BuilderInfo {
            id: builder_id,
            name: "builder-1".to_string(),
            hostname: "host".to_string(),
            architecture: "x86_64".to_string(),
            target_architecture: "x86_64".to_string(),
            secondary_architectures: vec!["x86".to_string()],
            capacity: 4,
            labels: vec!["ssd".to_string()],
            registered_at: 5,
            last_seen: 25,
            state: BuilderState::Busy,
            current_job: Some(job_id),
            completed_jobs: 7,
            failed_jobs: 1,
            generation: 3,
        };
        let run = BuildRun {
            id: run_id,
            mode: EnqueueMode::Ports,
            created_at: 10,
            sequence: 2,
            finished_at: Some(30),
            revision: Some("cafebabe".to_string()),
            architectures: vec!["x86_64".to_string(), "riscv64".to_string()],
            job_ids: vec![job_id],
        };
        let mut state = State {
            started_at: 1,
            build_status: "building".to_string(),
            ports_tree_head: "head".to_string(),
            ports_tree_origin: "origin".to_string(),
            processed_revisions: BTreeMap::from([("x86_64".to_string(), "rev".to_string())]),
            builders: BTreeMap::new(),
            jobs: BTreeMap::new(),
            runs: BTreeMap::new(),
            available: BTreeMap::from([(
                "x86_64".to_string(),
                BTreeSet::from(["baz-2.0-1".to_string(), "qux-1.0-1".to_string()]),
            )]),
        };
        state.builders.insert(builder_id, builder);
        state.jobs.insert(job_id, job);
        state.runs.insert(run_id, run);
        state
    }

    #[test]
    fn state_roundtrips_through_sqlite() {
        let dir = temp_dir();
        let state = sample_state();
        {
            let store = Store::open(&dir).expect("open test store");
            assert_eq!(store.database_path(), dir.join("state.db"));
            store.save(&state).expect("save state");
        }
        {
            let store = Store::open(&dir).expect("reopen test store");
            let loaded = store.load().expect("load state");
            assert_eq!(loaded, state);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_v1_available_packages_to_default_architecture() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).expect("create state dir");
        {
            let conn = Connection::open(dir.join(DATABASE_FILE)).expect("open v1 db");
            conn.execute_batch(
                "
                PRAGMA user_version = 1;
                CREATE TABLE available (name TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID;
                INSERT INTO available (name) VALUES ('foo-1.0-1');
                ",
            )
            .expect("create v1 schema");
        }
        let store = Store::open_with_architecture(&dir, Some("riscv64")).expect("migrate store");
        let state = store.load().expect("load migrated state");
        assert!(state.is_available("riscv64", "foo-1.0-1"));
        assert!(!state.is_available("x86_64", "foo-1.0-1"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_v2_processed_revision_to_default_architecture() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).expect("create state dir");
        {
            let conn = Connection::open(dir.join(DATABASE_FILE)).expect("open v2 db");
            conn.execute_batch(
                "
                PRAGMA user_version = 2;
                CREATE TABLE server_state (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    started_at INTEGER NOT NULL,
                    build_status TEXT NOT NULL,
                    ports_tree_head TEXT NOT NULL,
                    ports_tree_origin TEXT NOT NULL,
                    processed_revision TEXT
                );
                INSERT INTO server_state
                    (id, started_at, build_status, ports_tree_head, ports_tree_origin, processed_revision)
                    VALUES (1, 1, 'idle', 'head', 'origin', 'rev');
                CREATE TABLE available (
                    architecture TEXT NOT NULL,
                    name TEXT NOT NULL,
                    PRIMARY KEY (architecture, name)
                ) WITHOUT ROWID;
                INSERT INTO available (architecture, name) VALUES ('x86_64', 'foo-1.0-1');
                CREATE TABLE runs (
                    id TEXT PRIMARY KEY NOT NULL,
                    mode TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    sequence INTEGER NOT NULL,
                    finished_at INTEGER,
                    revision TEXT
                );
                ",
            )
            .expect("create v2 schema");
        }
        let store = Store::open_with_architecture(&dir, Some("x86_64")).expect("migrate store");
        let state = store.load().expect("load migrated state");
        assert_eq!(
            state.processed_revision_for("x86_64").map(String::as_str),
            Some("rev")
        );
        assert_eq!(state.processed_revision_for("riscv64"), None);
        assert!(state.is_available("x86_64", "foo-1.0-1"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_jobs_table_without_last_log_at() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).expect("create state dir");
        {
            let conn = Connection::open(dir.join(DATABASE_FILE)).expect("open v3 db");
            conn.execute_batch(
                "
                PRAGMA user_version = 3;
                CREATE TABLE jobs (
                    id TEXT PRIMARY KEY NOT NULL,
                    port_id TEXT NOT NULL,
                    port_name TEXT NOT NULL,
                    version TEXT NOT NULL,
                    revision INTEGER NOT NULL,
                    category TEXT NOT NULL,
                    recipe_path TEXT NOT NULL,
                    target_architecture TEXT NOT NULL,
                    secondary_architecture TEXT,
                    tree_revision TEXT,
                    state TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    started_at INTEGER,
                    finished_at INTEGER,
                    assigned_to TEXT,
                    attempts INTEGER NOT NULL,
                    error TEXT,
                    log_lines INTEGER NOT NULL
                );
                INSERT INTO jobs (
                    id, port_id, port_name, version, revision, category,
                    recipe_path, target_architecture, state, created_at,
                    updated_at, attempts, log_lines
                ) VALUES (
                    '00000000-0000-0000-0000-000000000001', 'foo-1.0', 'foo',
                    '1.0', 1, 'test', 'test/foo.recipe', 'x86_64', 'ready',
                    1, 1, 0, 0
                );
                ",
            )
            .expect("create v3 schema");
        }
        let store = Store::open(&dir).expect("migrate store");
        let state = store.load().expect("load migrated state");
        let job = state.jobs.values().next().expect("loaded job");
        assert_eq!(job.state, JobState::Ready);
        assert_eq!(job.last_log_at, None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn incremental_updates_and_deletes_are_persisted() {
        let dir = temp_dir();
        let mut state = sample_state();
        {
            let store = Store::open(&dir).expect("open test store");
            store.save(&state).expect("save state");

            let job_id = *state.jobs.keys().next().unwrap();
            let builder_id = *state.builders.keys().next().unwrap();
            state.jobs.get_mut(&job_id).unwrap().state = JobState::Succeeded;
            state.jobs.get_mut(&job_id).unwrap().spec.missing.clear();
            state
                .available
                .entry("x86_64".to_string())
                .or_default()
                .insert("foo-1.2-3".to_string());
            state.builders.get_mut(&builder_id).unwrap().state = BuilderState::Online;
            state.builders.get_mut(&builder_id).unwrap().current_job = None;
            state.processed_revisions.remove("x86_64");
            store.save(&state).expect("save updated state");
        }
        {
            let store = Store::open(&dir).expect("reopen test store");
            let mut loaded = store.load().expect("load updated state");
            assert_eq!(loaded, state);
            loaded.jobs.clear();
            loaded.builders.clear();
            loaded.runs.clear();
            loaded.available.clear();
            loaded.processed_revisions.clear();
            store.save(&loaded).expect("save deletions");
        }
        {
            let store = Store::open(&dir).expect("reopen test store");
            let loaded = store.load().expect("load after deletions");
            assert!(loaded.jobs.is_empty());
            assert!(loaded.builders.is_empty());
            assert!(loaded.runs.is_empty());
            assert!(loaded.available.is_empty());
            assert!(loaded.processed_revisions.is_empty());
        }
        let _ = fs::remove_dir_all(dir);
    }
}
