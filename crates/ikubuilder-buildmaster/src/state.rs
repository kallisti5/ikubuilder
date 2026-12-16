//! Persistent state and artifact/log storage for the buildmaster.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ikubuilder_core::dependency::revisioned_name_from_hpkg;
use ikubuilder_core::util;
use ikubuilder_protocol::{
    BuildJob, BuildRun, BuilderInfo, JobCounts, JobState, ServerStatus,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The full persisted server state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub started_at: u64,
    pub build_status: String,
    pub ports_tree_head: String,
    pub ports_tree_origin: String,
    pub processed_revision: Option<String>,
    pub builders: BTreeMap<Uuid, BuilderInfo>,
    pub jobs: BTreeMap<Uuid, BuildJob>,
    pub runs: BTreeMap<Uuid, BuildRun>,
    /// Versioned package names that are available to satisfy dependencies.
    pub available: BTreeSet<String>,
}

impl std::default::Default for State {
    fn default() -> Self {
        State {
            started_at: util::now_secs(),
            build_status: "idle".to_string(),
            ports_tree_head: String::new(),
            ports_tree_origin: String::new(),
            processed_revision: None,
            builders: BTreeMap::new(),
            jobs: BTreeMap::new(),
            runs: BTreeMap::new(),
            available: BTreeSet::new(),
        }
    }
}

impl State {
    pub fn counts(&self) -> JobCounts {
        let mut counts = JobCounts::default();
        for job in self.jobs.values() {
            counts.total += 1;
            match job.state {
                JobState::Blocked => counts.blocked += 1,
                JobState::Ready => counts.ready += 1,
                JobState::Assigned => counts.assigned += 1,
                JobState::Running => counts.running += 1,
                JobState::Succeeded => counts.succeeded += 1,
                JobState::Failed => counts.failed += 1,
                JobState::Lost => counts.lost += 1,
                JobState::Skipped => counts.skipped += 1,
            }
        }
        counts
    }

    pub fn status(
        &self,
        version: &str,
        architecture: &str,
        target: &str,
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
            ports_tree_head: self.ports_tree_head.clone(),
            ports_tree_origin: self.ports_tree_origin.clone(),
            build_status: self.build_status.clone(),
            counts: self.counts(),
            builders,
            jobs,
        }
    }
}

/// Filesystem layout of a buildmaster instance.
pub struct Store {
    pub packages_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub repository_dir: PathBuf,
    pub staging_dir: PathBuf,
    state_file: PathBuf,
}

impl Store {
    pub fn open(data_dir: impl AsRef<Path>) -> ikubuilder_core::Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let packages_dir = data_dir.join("packages");
        let logs_dir = data_dir.join("logs");
        let repository_dir = data_dir.join("repository");
        let staging_dir = data_dir.join("staging");
        for directory in [
            &data_dir,
            &packages_dir,
            &logs_dir,
            &repository_dir,
            &staging_dir,
        ] {
            fs::create_dir_all(directory).map_err(ikubuilder_core::Error::Io)?;
        }
        Ok(Store {
            state_file: data_dir.join("state.json"),
            packages_dir,
            logs_dir,
            repository_dir,
            staging_dir,
        })
    }

    pub fn load(&self) -> ikubuilder_core::Result<State> {
        if !self.state_file.is_file() {
            return Ok(State {
                available: self.scan_available(),
                ..State::default()
            });
        }
        let contents = util::read_to_string(&self.state_file)?;
        let mut state: State = serde_json::from_str(&contents)?;
        // Merge packages that appeared on disk while the server was down.
        state.available.extend(self.scan_available());
        Ok(state)
    }

    pub fn save(&self, state: &State) -> ikubuilder_core::Result<()> {
        let contents = serde_json::to_vec_pretty(state)?;
        util::write_atomic(&self.state_file, contents)
    }

    /// Scan the packages directory for versioned package names.
    pub fn scan_available(&self) -> BTreeSet<String> {
        let mut available = BTreeSet::new();
        let Ok(entries) = fs::read_dir(&self.packages_dir) else {
            return available;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".hpkg") {
                if let Some(revisioned) = revisioned_name_from_hpkg(&name) {
                    available.insert(revisioned);
                }
            } else if let Some(revisioned) = name.strip_suffix(".DependencyInfo") {
                available.insert(revisioned.to_string());
            }
        }
        available
    }

    pub fn artifact_path(&self, name: &str) -> ikubuilder_core::Result<PathBuf> {
        validate_artifact_name(name)?;
        Ok(self.packages_dir.join(name))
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
    pub fn promote_staged_artifact(
        &self,
        job_id: Uuid,
        attempt: u32,
        name: &str,
    ) -> ikubuilder_core::Result<PathBuf> {
        let source = self.staged_artifact_path(job_id, attempt, name)?;
        let target = self.artifact_path(name)?;
        if !source.is_file() {
            return Err(ikubuilder_core::Error::msg(format!(
                "staged artifact {} does not exist",
                source.display()
            )));
        }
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

fn validate_artifact_name(name: &str) -> ikubuilder_core::Result<()> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name == "."
        || name == ".."
    {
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

    #[test]
    fn scan_available_tracks_package_revision() {
        let dir = std::env::temp_dir().join(format!(
            "ikubuilder-buildmaster-state-test-{}",
            Uuid::new_v4()
        ));
        let store = Store::open(&dir).expect("open test store");
        fs::write(store.packages_dir.join("foo-1.2-3-x86_64.hpkg"), b"hpkg").unwrap();
        fs::write(
            store
                .packages_dir
                .join("foo-1.2-4-x86_64.hpkg"),
            b"hpkg",
        )
        .unwrap();

        let available = store.scan_available();
        assert!(available.contains("foo-1.2-3"));
        assert!(available.contains("foo-1.2-4"));
        assert!(!available.contains("foo-1.2"));

        let _ = fs::remove_dir_all(dir);
    }
}
