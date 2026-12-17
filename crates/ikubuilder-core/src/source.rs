//! Fetching, unpacking and patching sources.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Context, Error, Result};
use crate::port::Port;
use crate::recipe::{Recipe, SourceSpec};
use crate::util;

/// Maximum size of a source download. Source archives can be very large
/// (LLVM, Mesa, ...), so this is deliberately generous.
const MAX_DOWNLOAD_SIZE: u64 = 8 * 1024 * 1024 * 1024;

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
    /// `#noarchive` sources are copied into the source directory instead of
    /// being unpacked (used by recipes for upstream patch files).
    pub no_archive: bool,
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

        let no_archive = spec
            .uris
            .iter()
            .any(|uri| uri.to_ascii_lowercase().ends_with("#noarchive"));

        SourceLayout {
            index: spec.index.clone(),
            fetch_target,
            source_base_dir,
            source_dir,
            source_sub_dir,
            source_export_subdir,
            patches,
            no_archive,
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
        // Incomplete download: remove it before retrying. The fetch target can
        // be a file (archive) or a directory (git checkout / copied directory).
        remove_path_if_exists(&layout.fetch_target)?;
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
    // Fragments carry ikubuilder metadata (for example `#noarchive`) and are
    // not part of the URL/path that is fetched.
    let fetch_uri = uri.split('#').next().unwrap_or(uri);

    if let Some(rest) = fetch_uri.strip_prefix("pkg:") {
        // Source packages are already on disk in the package repository; the
        // build pipeline treats them specially. There is nothing to fetch.
        return Err(Error::msg(format!(
            "source package source '{}' must be provided by the package repository",
            rest
        )));
    }

    if let Some(path) = fetch_uri.strip_prefix("file://") {
        let source = Path::new(path);
        copy_file_or_dir(source, &layout.fetch_target)?;
        return Ok(());
    }

    if is_git_uri(uri) {
        return fetch_git(port, layout, uri);
    }

    if fetch_uri.starts_with("http://") || fetch_uri.starts_with("https://") {
        let response = ureq::get(fetch_uri)
            .call()
            .map_err(|error| Error::Http(format!("{}: {}", fetch_uri, error)))?;
        let body = response.into_body();
        let mut reader = body.into_with_config().limit(MAX_DOWNLOAD_SIZE).reader();
        if let Some(parent) = layout.fetch_target.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let mut file = fs::File::create(&layout.fetch_target)
            .with_context(|| format!("creating {}", layout.fetch_target.display()))?;
        std::io::copy(&mut reader, &mut file)
            .with_context(|| format!("downloading {}", fetch_uri))?;
        file.sync_all()
            .with_context(|| format!("syncing {}", layout.fetch_target.display()))?;
        return Ok(());
    }

    if Path::new(fetch_uri).exists() {
        copy_file_or_dir(Path::new(fetch_uri), &layout.fetch_target)?;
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

fn safe_git_environment() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    // Archives extract with their original ownership, which makes Git refuse
    // to work in the source tree ("dubious ownership"). Build work trees are
    // disposable and owned by the build process, so trust them explicitly.
    env.insert("GIT_CONFIG_COUNT".into(), "1".into());
    env.insert("GIT_CONFIG_KEY_0".into(), "safe.directory".into());
    env.insert("GIT_CONFIG_VALUE_0".into(), "*".into());
    env
}

fn git_environment(port: &Port) -> BTreeMap<String, String> {
    let mut env = safe_git_environment();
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
pub fn unpack(port: &Port, layout: &SourceLayout, force: bool) -> Result<bool> {
    if !force && port.check_flag("unpack", &layout.index) && layout.source_dir.exists() {
        return Ok(false);
    }
    if force {
        port.unset_flag("unpack", &layout.index);
        port.unset_flag("patchset", &layout.index);
    }

    util::remove_dir_if_exists(&layout.source_base_dir)?;
    fs::create_dir_all(&layout.source_base_dir)
        .with_context(|| format!("creating {}", layout.source_base_dir.display()))?;

    let archive = &layout.fetch_target;
    if layout.no_archive {
        copy_no_archive(archive, &layout.source_dir, &layout.source_base_dir)?;
    } else if archive.is_dir() {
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
    Ok(true)
}

/// Copy a `#noarchive` source (an upstream patch file) into the source tree.
fn copy_no_archive(archive: &Path, source_dir: &Path, source_base_dir: &Path) -> Result<()> {
    if archive.is_dir() {
        util::remove_dir_if_exists(source_dir)?;
        util::copy_dir_all(archive, source_dir)
    } else {
        fs::create_dir_all(source_base_dir)
            .with_context(|| format!("creating {}", source_base_dir.display()))?;
        fs::create_dir_all(source_dir)
            .with_context(|| format!("creating {}", source_dir.display()))?;
        let name = archive
            .file_name()
            .ok_or_else(|| Error::msg("noarchive source has no filename"))?;
        fs::copy(archive, source_dir.join(name)).with_context(|| {
            format!(
                "copying noarchive source {} to {}",
                archive.display(),
                source_dir.display()
            )
        })?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Tar,
    TarGzip,
    TarBzip2,
    TarXz,
    TarZstd,
    TarLzip,
    Zip,
    SevenZip,
    Unknown,
}

/// Detect an archive by reading its magic bytes. Downloads such as GNU's
/// `bash53-001` intentionally have no extension, and Haiku's `tar` does not
/// always auto-detect compression from content.
fn detect_archive(archive: &Path) -> ArchiveKind {
    let mut buffer = [0u8; 512];
    let read = fs::File::open(archive)
        .and_then(|mut file| file.read(&mut buffer))
        .unwrap_or(0);
    let data = &buffer[..read];

    if data.starts_with(b"\x1f\x8b") {
        return ArchiveKind::TarGzip;
    }
    if data.starts_with(b"BZh") {
        return ArchiveKind::TarBzip2;
    }
    if data.starts_with(b"\xfd7zXZ\x00") {
        return ArchiveKind::TarXz;
    }
    if data.starts_with(b"\x28\xb5\x2f\xfd") {
        return ArchiveKind::TarZstd;
    }
    if data.starts_with(b"LZIP") {
        return ArchiveKind::TarLzip;
    }
    if data.starts_with(b"PK\x03\x04") || data.starts_with(b"PK\x05\x06") {
        return ArchiveKind::Zip;
    }
    if data.starts_with(b"7z\xbc\xaf\x27\x1c") {
        return ArchiveKind::SevenZip;
    }
    if data.len() >= 262 && &data[257..262] == b"ustar" {
        return ArchiveKind::Tar;
    }

    // Fall back to the filename extension for formats without a magic value
    // in the first block.
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".zip") {
        ArchiveKind::Zip
    } else if name.ends_with(".7z") {
        ArchiveKind::SevenZip
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        ArchiveKind::TarGzip
    } else if name.ends_with(".tar.bz2") || name.ends_with(".tbz2") {
        ArchiveKind::TarBzip2
    } else if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        ArchiveKind::TarXz
    } else if name.ends_with(".tar.zst") {
        ArchiveKind::TarZstd
    } else if name.ends_with(".lz") {
        ArchiveKind::TarLzip
    } else if name.ends_with(".tar") {
        ArchiveKind::Tar
    } else {
        ArchiveKind::Unknown
    }
}

fn unpack_archive(archive: &Path, target: &Path) -> Result<()> {
    let kind = detect_archive(archive);
    match kind {
        ArchiveKind::Zip => {
            let mut command = Command::new("unzip");
            command.arg("-q").arg(archive).arg("-d").arg(target);
            util::run_capture(&mut command).map(|_| ())
        }
        ArchiveKind::SevenZip => {
            let mut command = Command::new("7za");
            command
                .arg("x")
                .arg(format!("-o{}", target.display()))
                .arg(archive);
            util::run_capture(&mut command).map(|_| ())
        }
        ArchiveKind::TarZstd => run_tar_pipe("zstd", archive, target),
        ArchiveKind::TarLzip => run_tar_pipe("lzip", archive, target),
        ArchiveKind::TarGzip => run_tar_flag("-xzf", archive, target),
        ArchiveKind::TarBzip2 => run_tar_flag("-xjf", archive, target),
        ArchiveKind::TarXz => run_tar_flag("-xJf", archive, target),
        ArchiveKind::Tar | ArchiveKind::Unknown => run_tar_flag("-xf", archive, target),
    }
}

fn run_tar_flag(flag: &str, archive: &Path, target: &Path) -> Result<()> {
    let mut command = Command::new("tar");
    command.arg(flag).arg(archive).arg("-C").arg(target);
    util::run_capture(&mut command).map(|_| ())
}

fn run_tar_pipe(decompressor: &str, archive: &Path, target: &Path) -> Result<()> {
    let script = format!(
        "{} -dc {} | tar -xf - -C {}",
        decompressor,
        shell_path(archive),
        shell_path(target)
    );
    let mut command = Command::new("bash");
    command.arg("-c").arg(script);
    util::run_capture(&mut command).map(|_| ())
}

fn shell_path(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// Apply the patches declared for a source.
pub fn apply_patches(
    port: &Port,
    layout: &SourceLayout,
    use_git: bool,
    force: bool,
) -> Result<bool> {
    if layout.patches.is_empty() {
        return Ok(false);
    }
    if !force && port.check_flag("patchset", &layout.index) {
        return Ok(false);
    }
    if force {
        port.unset_flag("patchset", &layout.index);
    }

    if use_git {
        let repo_existed = layout.source_dir.join(".git").exists();
        ensure_git_repository(port, &layout.source_dir)?;
        if repo_existed {
            // The tree may already contain a previous patch application.
            // Reset to the pristine import before applying the patch set again.
            reset_git_to(&layout.source_dir, "ORIGIN")?;
        }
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
                .current_dir(&layout.source_dir)
                .envs(git_environment(port));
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
    Ok(true)
}

/// Initialise the implicit git repository used for reliable patch handling.
pub fn ensure_git_repository(port: &Port, source_dir: &Path) -> Result<()> {
    let env = git_environment(port);
    ensure_git_repository_with_env(source_dir, &env)
}

fn ensure_git_repository_with_env(
    source_dir: &Path,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    if !util::command_available("git") {
        return Err(Error::msg("git is required for patch handling"));
    }

    if source_dir.join(".git").exists() {
        // Git sources are unpacked with their upstream checkout intact. That
        // repository will not have the implicit ORIGIN baseline tag, so record
        // the pristine source state before patches are applied or reset.
        ensure_patch_baseline(source_dir, env)?;
        return Ok(());
    }

    let mut init = Command::new("git");
    init.arg("init")
        .arg("-b")
        .arg("main")
        .current_dir(source_dir)
        .envs(env);
    util::run_capture(&mut init)?;

    let mut config = Command::new("git");
    config
        .arg("config")
        .arg("gc.auto")
        .arg("0")
        .current_dir(source_dir)
        .envs(env);
    util::run_capture(&mut config)?;

    let mut symbolic = Command::new("git");
    symbolic
        .arg("symbolic-ref")
        .arg("HEAD")
        .arg("refs/heads/haikuport")
        .current_dir(source_dir)
        .envs(env);
    util::run_capture(&mut symbolic)?;

    let mut add = Command::new("git");
    add.arg("add")
        .arg("-f")
        .arg(".")
        .current_dir(source_dir)
        .envs(env);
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
        .current_dir(source_dir)
        .envs(env);
    util::run_capture(&mut tag)?;
    Ok(())
}

/// Ensure an existing source checkout has an `ORIGIN` tag pointing at its
/// pristine baseline. Existing implicit repositories already created by older
/// builds have the tag and are left untouched.
fn ensure_patch_baseline(source_dir: &Path, env: &BTreeMap<String, String>) -> Result<()> {
    if git_output(
        source_dir,
        &["rev-parse", "--verify", "ORIGIN^{commit}"],
        env,
    )
    .is_some()
    {
        return Ok(());
    }

    if git_output(
        source_dir,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        env,
    )
    .is_none()
    {
        return Err(Error::msg(format!(
            "cannot record patch baseline in {}: git repository has no HEAD commit",
            source_dir.display()
        )));
    }

    // Preserve uncommitted source files in the baseline rather than allowing a
    // later reset to discard them.
    let mut status = Command::new("git");
    status
        .args(["status", "--porcelain"])
        .current_dir(source_dir)
        .envs(env);
    let status = util::run_capture(&mut status)?;
    if !status.stdout.trim().is_empty() {
        let mut add = Command::new("git");
        add.args(["add", "-A"]).current_dir(source_dir).envs(env);
        util::run_capture(&mut add)?;

        let mut commit = Command::new("git");
        commit
            .args(["commit", "-q", "-m", "source import"])
            .current_dir(source_dir)
            .envs(env);
        util::run_capture(&mut commit)?;
    }

    let mut tag = Command::new("git");
    tag.args(["tag", "--no-sign", "-f", "ORIGIN", "HEAD"])
        .current_dir(source_dir)
        .envs(env);
    util::run_capture(&mut tag)?;
    Ok(())
}

/// Reset a git-backed source tree to `ORIGIN`.
pub fn reset_git(source_dir: &Path) -> Result<()> {
    reset_git_to(source_dir, "ORIGIN")
}

/// Reset a git-backed source tree to an arbitrary revision/tag and remove
/// untracked files.
pub fn reset_git_to(source_dir: &Path, target: &str) -> Result<()> {
    let env = safe_git_environment();
    let mut reset = Command::new("git");
    reset
        .args(["reset", "--hard", target])
        .current_dir(source_dir)
        .envs(&env);
    util::run_capture(&mut reset)?;
    let mut clean = Command::new("git");
    clean
        .args(["clean", "-f", "-d"])
        .current_dir(source_dir)
        .envs(&env);
    util::run_capture(&mut clean)?;
    Ok(())
}

/// Commit the changes made by a recipe's PATCH function and tag the result.
pub fn commit_patch_phase(port: &Port, source_dir: &Path) -> Result<()> {
    if !source_dir.join(".git").exists() {
        return Ok(());
    }
    let env = git_environment(port);
    let mut status = Command::new("git");
    status
        .args(["status", "--porcelain"])
        .current_dir(source_dir)
        .envs(&env);
    let output = util::run_capture(&mut status)?;
    if !output.stdout.trim().is_empty() {
        let mut add = Command::new("git");
        add.args(["add", "-A"]).current_dir(source_dir).envs(&env);
        util::run_capture(&mut add)?;
        let mut commit = Command::new("git");
        commit
            .args(["commit", "-q", "-m", "patch function"])
            .current_dir(source_dir)
            .envs(&env);
        util::run_capture(&mut commit)?;
    }
    let mut tag = Command::new("git");
    tag.args(["tag", "--no-sign", "-f", "PATCH_FUNCTION", "HEAD"])
        .current_dir(source_dir)
        .envs(&env);
    util::run_capture(&mut tag)?;
    Ok(())
}

/// Return true when the source tree is sitting exactly at the commit produced
/// by a previously successful PATCH function.
pub fn patch_phase_tagged(source_dir: &Path) -> bool {
    if !source_dir.join(".git").exists() {
        return false;
    }
    let env = safe_git_environment();
    let head = git_output(source_dir, &["rev-parse", "--verify", "HEAD"], &env);
    let tag = git_output(
        source_dir,
        &["rev-parse", "--verify", "PATCH_FUNCTION^{commit}"],
        &env,
    );
    matches!((head, tag), (Some(head), Some(tag)) if head == tag)
}

fn git_output(dir: &Path, args: &[&str], env: &BTreeMap<String, String>) -> Option<String> {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs(env)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Check whether the main source of a recipe is already at a committed patch
/// phase.
pub fn recipe_sources_are_patched(port: &Port, recipe: &Recipe) -> bool {
    let Some(spec) = recipe
        .sources
        .iter()
        .find(|spec| spec.index == "1")
        .or_else(|| recipe.sources.first())
    else {
        return false;
    };
    let layout = SourceLayout::for_port(port, spec);
    patch_phase_tagged(&layout.source_dir)
}

fn remove_path_if_exists(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => util::remove_dir_if_exists(path),
        Ok(_) => fs::remove_file(path).with_context(|| format!("removing {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::Io(error)),
    }
}

/// Remove fetched sources for a port.
pub fn clean(port: &Port, layout: &SourceLayout) {
    let _ = remove_path_if_exists(&layout.fetch_target);
    let _ = fs::remove_file(layout.uri_file());
    let _ = util::remove_dir_if_exists(&layout.source_base_dir);
    let _ = port;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn magic_file(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(name);
        fs::write(&path, bytes).expect("write magic file");
        (dir, path)
    }

    #[test]
    fn detects_gzip_by_magic_without_extension() {
        let (_dir, path) = magic_file("source-without-extension", b"\x1f\x8b\x08\x00rest");
        assert_eq!(detect_archive(&path), ArchiveKind::TarGzip);
    }

    #[test]
    fn detects_xz_and_zstd_by_magic() {
        let (_dir, xz) = magic_file("source", b"\xfd7zXZ\x00rest");
        assert_eq!(detect_archive(&xz), ArchiveKind::TarXz);
        let (_dir2, zstd) = magic_file("source2", b"\x28\xb5\x2f\xfdrest");
        assert_eq!(detect_archive(&zstd), ArchiveKind::TarZstd);
    }

    #[test]
    fn detects_zip_and_7z() {
        let (_dir, zip) = magic_file("archive", b"PK\x03\x04rest");
        assert_eq!(detect_archive(&zip), ArchiveKind::Zip);
        let (_dir2, seven) = magic_file("archive2", b"7z\xbc\xaf\x27\x1crest");
        assert_eq!(detect_archive(&seven), ArchiveKind::SevenZip);
    }

    #[test]
    fn remove_path_if_exists_handles_files_and_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("archive.tar.gz");
        fs::write(&file, b"partial").expect("write file");
        remove_path_if_exists(&file).expect("remove file");
        assert!(!file.exists());

        let subdir = dir.path().join("checkout");
        fs::create_dir_all(&subdir).expect("create dir");
        fs::write(subdir.join("file"), b"x").expect("write nested file");
        remove_path_if_exists(&subdir).expect("remove dir");
        assert!(!subdir.exists());

        remove_path_if_exists(&file).expect("missing path is ok");
    }

    #[test]
    fn detects_patch_function_tag_at_head() {
        if !util::command_available("git") {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path();
        fs::write(path.join("file"), b"x").expect("write file");

        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(path)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        };

        git(&["init"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "import"]);
        assert!(!patch_phase_tagged(path));

        git(&["tag", "PATCH_FUNCTION"]);
        assert!(patch_phase_tagged(path));

        fs::write(path.join("file2"), b"y").expect("write second file");
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "next"]);
        assert!(!patch_phase_tagged(path));
    }

    fn test_git_environment() -> BTreeMap<String, String> {
        let mut env = safe_git_environment();
        for (key, value) in [
            ("GIT_AUTHOR_NAME", "Test"),
            ("GIT_AUTHOR_EMAIL", "test@example.com"),
            ("GIT_COMMITTER_NAME", "Test"),
            ("GIT_COMMITTER_EMAIL", "test@example.com"),
        ] {
            env.insert(key.to_string(), value.to_string());
        }
        env
    }

    fn run_git(dir: &Path, env: &BTreeMap<String, String>, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .envs(env)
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

    #[test]
    fn existing_git_checkout_gets_origin_baseline() {
        if !util::command_available("git") {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path();
        let env = test_git_environment();
        fs::write(path.join("file"), b"upstream").expect("write source file");
        run_git(path, &env, &["init"]);
        run_git(path, &env, &["add", "-A"]);
        run_git(path, &env, &["commit", "-q", "-m", "upstream"]);
        let baseline = run_git(path, &env, &["rev-parse", "HEAD"]);
        assert!(
            git_output(path, &["rev-parse", "--verify", "ORIGIN^{commit}"], &env).is_none()
        );

        ensure_git_repository_with_env(path, &env).expect("create patch baseline");

        assert_eq!(
            git_output(path, &["rev-parse", "--verify", "ORIGIN^{commit}"], &env).as_deref(),
            Some(baseline.as_str())
        );

        // Simulate a committed local patch, then reset the way apply_patches
        // does before reapplying the patch set.
        fs::write(path.join("file"), b"patched").expect("write patched file");
        run_git(path, &env, &["add", "-A"]);
        run_git(path, &env, &["commit", "-q", "-m", "local patch"]);
        reset_git(path).expect("reset to baseline");
        assert_eq!(
            fs::read_to_string(path.join("file")).expect("read source file"),
            "upstream"
        );
    }

    #[test]
    fn existing_git_baseline_preserves_uncommitted_files() {
        if !util::command_available("git") {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path();
        let env = test_git_environment();
        fs::write(path.join("tracked"), b"tracked").expect("write tracked file");
        run_git(path, &env, &["init"]);
        run_git(path, &env, &["add", "-A"]);
        run_git(path, &env, &["commit", "-q", "-m", "upstream"]);
        fs::write(path.join("extra"), b"uncommitted").expect("write untracked file");

        ensure_git_repository_with_env(path, &env).expect("create patch baseline");
        reset_git(path).expect("reset to baseline");

        assert_eq!(
            fs::read_to_string(path.join("extra")).expect("read untracked file"),
            "uncommitted"
        );
    }
}
