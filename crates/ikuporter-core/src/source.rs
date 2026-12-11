//! Fetching, unpacking and patching sources.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Context, Error, Result};
use crate::port::Port;
use crate::recipe::SourceSpec;
use crate::util;

/// The concrete on-disk layout for one source of a port.
#[derive(Debug, Clone)]
pub struct SourceLayout {
    pub index: String,
    pub fetch_target: PathBuf,
    pub source_base_dir: PathBuf,
    pub source_dir: PathBuf,
    pub source_sub_dir: Option<String>,
    pub source_export_subdir: Option<String>,
    pub patches: Vec<PathBuf>,
}

impl SourceLayout {
    pub fn for_port(port: &Port, spec: &SourceSpec) -> Self {
        let source_base_dir = if spec.index == "1" {
            port.source_base_dir.clone()
        } else {
            PathBuf::from(format!("{}-{}", port.source_base_dir.display(), spec.index))
        };

        let (source_sub_dir, source_export_subdir) = match &spec.source_dir {
            Some(dir) => match dir.split_once('/') {
                Some((sub, export)) => (Some(sub.to_string()), Some(export.to_string())),
                None => (Some(dir.clone()), None),
            },
            None => (None, None),
        };

        let source_dir = match &source_sub_dir {
            Some(sub) => source_base_dir.join(sub),
            None => source_base_dir.clone(),
        };

        let fetch_target_name = spec
            .filename
            .clone()
            .unwrap_or_else(|| default_filename(spec));
        let fetch_target = port.download_dir.join(fetch_target_name);

        let patches = spec
            .patches
            .iter()
            .filter(|patch| !patch.trim_start().starts_with('#'))
            .map(|patch| port.patches_dir.join(patch))
            .collect();

        SourceLayout {
            index: spec.index.clone(),
            fetch_target,
            source_base_dir,
            source_dir,
            source_sub_dir,
            source_export_subdir,
            patches,
        }
    }

    fn uri_file(&self) -> PathBuf {
        PathBuf::from(format!("{}.uri", self.fetch_target.display()))
    }

    pub fn is_from_source_package(&self) -> bool {
        false
    }
}

/// Compute the default download filename from the first URI.
fn default_filename(spec: &SourceSpec) -> String {
    let uri = spec.uris.first().cloned().unwrap_or_default();
    let uri = uri.split('#').next().unwrap_or(&uri);
    uri.rsplit('/').next().unwrap_or("source").to_string()
}

/// URIs to try, including the configured mirror fallback.
pub fn source_uris(port: &Port, spec: &SourceSpec) -> Vec<String> {
    let mut uris = spec.uris.clone();
    let filename = spec
        .filename
        .clone()
        .unwrap_or_else(|| default_filename(spec));
    if let Some(mirror) = &port.config.download_mirror {
        if let Some(recipe_dir) = port.base_dir.file_name().and_then(|name| name.to_str()) {
            let uri = format!(
                "{}/{}/{}",
                mirror.trim_end_matches('/'),
                recipe_dir,
                filename
            );
            if !uris.contains(&uri) {
                uris.push(uri);
            }
        }
    }
    uris
}

/// Fetch a source, trying every URI in order.
pub fn fetch(port: &Port, layout: &SourceLayout, spec: &SourceSpec) -> Result<()> {
    fs::create_dir_all(&port.download_dir)
        .with_context(|| format!("creating {}", port.download_dir.display()))?;

    if layout.fetch_target.exists() {
        if layout.uri_file().exists() {
            return Ok(());
        }
        // Incomplete download: remove it before retrying.
        util::remove_dir_if_exists(&layout.fetch_target)?;
        let _ = fs::remove_file(&layout.fetch_target);
    }

    let uris = source_uris(port, spec);
    if uris.is_empty() {
        return Err(Error::msg(format!(
            "SOURCE_URI{} is empty",
            if spec.index == "1" {
                String::new()
            } else {
                format!("_{}", spec.index)
            }
        )));
    }

    let mut errors = Vec::new();
    for uri in &uris {
        match fetch_one(port, layout, uri) {
            Ok(()) => {
                util::write_atomic(layout.uri_file(), uri.as_bytes())?;
                return Ok(());
            }
            Err(error) => errors.push(format!("{}: {}", uri, error)),
        }
    }

    Err(Error::msg(format!(
        "failed to fetch source from all known locations:\n  {}",
        errors.join("\n  ")
    )))
}

fn fetch_one(port: &Port, layout: &SourceLayout, uri: &str) -> Result<()> {
    if let Some(rest) = uri.strip_prefix("pkg:") {
        // Source packages are already on disk in the package repository; the
        // build pipeline treats them specially. There is nothing to fetch.
        return Err(Error::msg(format!(
            "source package source '{}' must be provided by the package repository",
            rest
        )));
    }

    if let Some(path) = uri.strip_prefix("file://") {
        let source = Path::new(path);
        copy_file_or_dir(source, &layout.fetch_target)?;
        return Ok(());
    }

    if is_git_uri(uri) {
        return fetch_git(port, layout, uri);
    }

    if uri.starts_with("http://") || uri.starts_with("https://") {
        let response = ureq::get(uri)
            .call()
            .map_err(|error| Error::Http(format!("{}: {}", uri, error)))?;
        let bytes = response
            .into_body()
            .read_to_vec()
            .map_err(|error| Error::Http(format!("reading {}: {}", uri, error)))?;
        util::write_atomic(&layout.fetch_target, &bytes)
            .with_context(|| format!("writing {}", layout.fetch_target.display()))?;
        return Ok(());
    }

    if Path::new(uri).exists() {
        copy_file_or_dir(Path::new(uri), &layout.fetch_target)?;
        return Ok(());
    }

    Err(Error::msg(format!("unsupported source URI '{}'", uri)))
}

fn is_git_uri(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    lower.starts_with("git://")
        || lower.starts_with("git+")
        || lower.starts_with("git@")
        || (lower.ends_with(".git") && !lower.starts_with("http"))
}

fn fetch_git(port: &Port, layout: &SourceLayout, uri: &str) -> Result<()> {
    let (url, revision) = parse_git_uri(uri);
    util::remove_dir_if_exists(&layout.fetch_target)?;

    let mut clone = Command::new("git");
    clone
        .arg("clone")
        .arg("--recursive")
        .arg(url)
        .arg(&layout.fetch_target);
    for (key, value) in git_environment(port) {
        clone.env(key, value);
    }
    util::run_capture(&mut clone)?;

    if let Some(revision) = revision {
        let mut checkout = Command::new("git");
        checkout
            .arg("checkout")
            .arg(&revision)
            .current_dir(&layout.fetch_target);
        util::run_capture(&mut checkout)?;
    }
    Ok(())
}

fn parse_git_uri(uri: &str) -> (&str, Option<String>) {
    let uri = uri.strip_prefix("git+").unwrap_or(uri);
    match uri.split_once('#') {
        Some((url, revision)) => (url, Some(revision.to_string())),
        None => (uri, None),
    }
}

fn git_environment(port: &Port) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("GIT_AUTHOR_NAME".into(), port.config.packager_name.clone());
    env.insert(
        "GIT_AUTHOR_EMAIL".into(),
        port.config.packager_email.clone(),
    );
    env.insert(
        "GIT_COMMITTER_NAME".into(),
        port.config.packager_name.clone(),
    );
    env.insert(
        "GIT_COMMITTER_EMAIL".into(),
        port.config.packager_email.clone(),
    );
    env
}

fn copy_file_or_dir(source: &Path, target: &Path) -> Result<()> {
    if source.is_dir() {
        util::copy_dir_all(source, target)
    } else {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(source, target)
            .with_context(|| format!("copying {} to {}", source.display(), target.display()))?;
        Ok(())
    }
}

/// Validate the SHA-256 checksum of a fetched source.
pub fn validate_checksum(port: &Port, layout: &SourceLayout, spec: &SourceSpec) -> Result<()> {
    if port.check_flag("validate", &layout.index) {
        return Ok(());
    }
    if layout.fetch_target.is_dir() {
        // Git checkouts cannot be validated with a single file checksum.
        port.set_flag("validate", &layout.index)?;
        return Ok(());
    }
    let actual = util::sha256_file(&layout.fetch_target)?;
    match spec
        .checksum
        .as_deref()
        .filter(|checksum| !checksum.is_empty())
    {
        Some(expected) if expected.eq_ignore_ascii_case(&actual) => {}
        Some(expected) => {
            return Err(Error::msg(format!(
                "checksum mismatch for {}:\n  expected {}\n  found    {}",
                layout.fetch_target.display(),
                expected,
                actual
            )));
        }
        None => {
            if !port.config.allow_unsafe_sources {
                return Err(Error::msg(format!(
                    "no CHECKSUM_SHA256 found in recipe for {} (SHA-256 is {})",
                    layout.fetch_target.display(),
                    actual
                )));
            }
            tracing::warn!(
                "no checksum for {}; calculated SHA-256 is {}",
                layout.fetch_target.display(),
                actual
            );
        }
    }
    port.set_flag("validate", &layout.index)?;
    Ok(())
}

/// Unpack a fetched source into its source directory.
pub fn unpack(port: &Port, layout: &SourceLayout) -> Result<()> {
    if port.check_flag("unpack", &layout.index) && layout.source_dir.exists() {
        return Ok(());
    }

    util::remove_dir_if_exists(&layout.source_base_dir)?;
    fs::create_dir_all(&layout.source_base_dir)
        .with_context(|| format!("creating {}", layout.source_base_dir.display()))?;

    let archive = &layout.fetch_target;
    if archive.is_dir() {
        util::copy_dir_all(archive, &layout.source_base_dir)?;
    } else {
        unpack_archive(archive, &layout.source_base_dir)?;
    }

    if !layout.source_dir.exists() {
        return Err(Error::msg(format!(
            "source directory {} doesn't exist after unpacking; define SOURCE_DIR in the recipe",
            layout.source_dir.display()
        )));
    }

    port.set_flag("unpack", &layout.index)?;
    Ok(())
}

fn unpack_archive(archive: &Path, target: &Path) -> Result<()> {
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    if name.ends_with(".zip") {
        let mut command = Command::new("unzip");
        command.arg("-q").arg(archive).arg("-d").arg(target);
        return util::run_capture(&mut command).map(|_| ());
    }

    if name.ends_with(".7z") {
        let mut command = Command::new("7za");
        command
            .arg("x")
            .arg(format!("-o{}", target.display()))
            .arg(archive);
        return util::run_capture(&mut command).map(|_| ());
    }

    if name.ends_with(".lz") {
        let script = format!(
            "lzip -dc {} | tar -xf - -C {}",
            shell_path(archive),
            shell_path(target)
        );
        let mut command = Command::new("bash");
        command.arg("-c").arg(script);
        return util::run_capture(&mut command).map(|_| ());
    }

    // tar handles .tar, .tar.gz, .tgz, .tar.bz2, .tar.xz and .tar.zst when the
    // corresponding decompressor is installed.
    let mut command = Command::new("tar");
    command.arg("-xf").arg(archive).arg("-C").arg(target);
    util::run_capture(&mut command).map(|_| ())
}

fn shell_path(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// Apply the patches declared for a source.
pub fn apply_patches(port: &Port, layout: &SourceLayout, use_git: bool) -> Result<()> {
    if layout.patches.is_empty() {
        return Ok(());
    }
    if port.check_flag("patchset", &layout.index) {
        return Ok(());
    }

    if use_git {
        ensure_git_repository(port, &layout.source_dir)?;
    }

    for patch in &layout.patches {
        if !patch.is_file() {
            return Err(Error::msg(format!(
                "patch file '{}' not found",
                patch.display()
            )));
        }

        let is_patchset =
            patch.extension().and_then(|extension| extension.to_str()) == Some("patchset");

        if use_git && is_patchset {
            let mut command = Command::new("git");
            command
                .arg("am")
                .arg("--ignore-whitespace")
                .arg("-3")
                .arg("--keep-cr")
                .arg(patch)
                .current_dir(&layout.source_dir)
                .envs(git_environment(port));
            util::run_capture(&mut command)?;
        } else if use_git {
            let mut apply = Command::new("git");
            apply
                .arg("apply")
                .arg("--ignore-whitespace")
                .arg("-p1")
                .arg("--index")
                .arg(patch)
                .current_dir(&layout.source_dir);
            util::run_capture(&mut apply)?;

            let mut commit = Command::new("git");
            commit
                .arg("commit")
                .arg("-q")
                .arg("-m")
                .arg(format!(
                    "applying patch {}",
                    patch
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("patch")
                ))
                .current_dir(&layout.source_dir)
                .envs(git_environment(port));
            util::run_capture(&mut commit)?;
        } else {
            let mut command = Command::new("patch");
            command
                .arg("--ignore-whitespace")
                .arg("-p1")
                .arg("-i")
                .arg(patch)
                .current_dir(&layout.source_dir);
            util::run_capture(&mut command)?;
        }
    }

    port.set_flag("patchset", &layout.index)?;
    Ok(())
}

/// Initialise the implicit git repository used for reliable patch handling.
pub fn ensure_git_repository(port: &Port, source_dir: &Path) -> Result<()> {
    if source_dir.join(".git").exists() {
        return Ok(());
    }
    if !util::command_available("git") {
        return Err(Error::msg("git is required for patch handling"));
    }

    let env = git_environment(port);
    let mut init = Command::new("git");
    init.arg("init")
        .arg("-b")
        .arg("main")
        .current_dir(source_dir);
    util::run_capture(&mut init)?;

    let mut config = Command::new("git");
    config
        .arg("config")
        .arg("gc.auto")
        .arg("0")
        .current_dir(source_dir);
    util::run_capture(&mut config)?;

    let mut symbolic = Command::new("git");
    symbolic
        .arg("symbolic-ref")
        .arg("HEAD")
        .arg("refs/heads/haikuport")
        .current_dir(source_dir);
    util::run_capture(&mut symbolic)?;

    let mut add = Command::new("git");
    add.arg("add").arg("-f").arg(".").current_dir(source_dir);
    util::run_capture(&mut add)?;

    let mut commit = Command::new("git");
    commit
        .arg("commit")
        .arg("-m")
        .arg("import")
        .arg("-q")
        .current_dir(source_dir)
        .envs(env);
    util::run_capture(&mut commit)?;

    let mut tag = Command::new("git");
    tag.arg("tag")
        .arg("--no-sign")
        .arg("ORIGIN")
        .current_dir(source_dir);
    util::run_capture(&mut tag)?;
    Ok(())
}

/// Reset a git-backed source tree to `ORIGIN`.
pub fn reset_git(source_dir: &Path) -> Result<()> {
    let mut reset = Command::new("git");
    reset
        .arg("reset")
        .arg("--hard")
        .arg("ORIGIN")
        .current_dir(source_dir);
    util::run_capture(&mut reset)?;
    let mut clean = Command::new("git");
    clean
        .arg("clean")
        .arg("-f")
        .arg("-d")
        .current_dir(source_dir);
    util::run_capture(&mut clean)?;
    Ok(())
}

/// Remove fetched sources for a port.
pub fn clean(port: &Port, layout: &SourceLayout) {
    let _ = util::remove_dir_if_exists(&layout.fetch_target);
    let _ = fs::remove_file(&layout.fetch_target);
    let _ = fs::remove_file(layout.uri_file());
    let _ = util::remove_dir_if_exists(&layout.source_base_dir);
    let _ = port;
}
