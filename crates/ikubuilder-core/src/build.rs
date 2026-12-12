//! The fetch/unpack/patch/build/install/package pipeline.
//!
//! The pipeline uses a *staged install*: each package gets a private install
//! tree under the work directory and the recipe's `$prefix` and related
//! variables are redirected there. This keeps the core build logic independent
//! of Haiku build packages while still supporting sub-packages, `packageEntries`
//! and the usual recipe helpers. On Haiku, a sandbox provider runs the
//! `BUILD`/`INSTALL`/`TEST` stages inside a packagefs chroot with the system and
//! dependency packages activated.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::dependency::is_source_package_source;
use crate::error::{Context, Error, Result};
use crate::package::Package;
use crate::policy::Policy;
use crate::port::Port;
use crate::recipe::{Phase, Recipe};
use crate::sandbox::Sandbox;
use crate::shell;
use crate::source::{self, SourceLayout};
use crate::util;

/// Which pipeline stages to execute.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub patch: bool,
    pub build: bool,
    pub package: bool,
    pub test: bool,
    pub force: bool,
    pub quiet: bool,
    pub no_git_repo: bool,
    /// Run BUILD/INSTALL/TEST inside a chroot when supported by the platform.
    pub sandbox: bool,
    /// Explicit dependency packages (`.hpkg` paths) to activate in the chroot.
    pub sandbox_packages: Vec<PathBuf>,
    /// Allow the chroot to use the host network settings.
    pub allow_network: bool,
}

impl std::default::Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            patch: true,
            build: true,
            package: true,
            test: false,
            force: false,
            quiet: false,
            no_git_repo: false,
            sandbox: false,
            sandbox_packages: Vec::new(),
            allow_network: false,
        }
    }
}

struct Staging {
    root: PathBuf,
    base_prefix: PathBuf,
    port_links: PathBuf,
}

impl Staging {
    fn create(port: &Port) -> Result<Self> {
        let root = port.packaging_base_dir.clone();
        let links = root.join("links");
        util::remove_dir_if_exists(&root)?;
        fs::create_dir_all(&links).with_context(|| format!("creating {}", links.display()))?;

        let port_links = links.join(port.revisioned_name());
        fs::create_dir_all(&port_links)
            .with_context(|| format!("creating {}", port_links.display()))?;

        let base_prefix = port_links.join(".self");

        // Packagefs link names are lower-case and include both the package's
        // own provides and the entries it requires. Recipes use these links
        // during BUILD/INSTALL (for example LLVM locates python3.14 through
        // `$packageLinksDir/<subpackage>/cmd~python3.14`).
        let mut providers: BTreeMap<String, String> = BTreeMap::new();
        for package in &port.packages {
            if package.is_source() {
                continue;
            }
            for provide in &package.keys.provides {
                if let Some(name) = provide.split_whitespace().next() {
                    providers.insert(package_fs_link_name(name), package.revisioned_name());
                }
            }
        }

        for package in &port.packages {
            if package.is_source() {
                continue;
            }
            let install_dir = root.join(package.revisioned_name());
            fs::create_dir_all(&install_dir)
                .with_context(|| format!("creating {}", install_dir.display()))?;
            // HaikuPorter pre-creates the settings directory so INSTALL can
            // write there even when it would otherwise be empty.
            fs::create_dir_all(install_dir.join("settings"))
                .with_context(|| format!("creating {}", install_dir.join("settings").display()))?;

            let package_link = links.join(package.revisioned_name());
            fs::create_dir_all(&package_link)
                .with_context(|| format!("creating {}", package_link.display()))?;

            // Relative links so the staging tree works both from the host and
            // from inside the work-directory chroot.
            let self_link = package_link.join(".self");
            let _ = fs::remove_file(&self_link);
            #[cfg(unix)]
            std::os::unix::fs::symlink(
                Path::new("..").join("..").join(package.revisioned_name()),
                &self_link,
            )
            .with_context(|| format!("symlinking {}", self_link.display()))?;

            // packagefs normally builds `lib~...`, `cmd~...` links from the
            // package's provides and requires. Mirror those for the staged
            // package so recipe helpers such as fixLibtoolArchives and the
            // Python install path see the expected layout.
            for provide in &package.keys.provides {
                let Some(name) = provide.split_whitespace().next() else {
                    continue;
                };
                if name.contains('/') {
                    continue;
                }
                let link = package_link.join(package_fs_link_name(name));
                let _ = fs::remove_file(&link);
                #[cfg(unix)]
                std::os::unix::fs::symlink(".self", &link)
                    .with_context(|| format!("symlinking {}", link.display()))?;
            }
            for requirement in &package.keys.requires {
                let Some(name) = requirement.split_whitespace().next() else {
                    continue;
                };
                if name.contains('/') {
                    continue;
                }
                let link_name = package_fs_link_name(name);
                let target = providers.get(&link_name).map_or_else(
                    // System packages all install into /boot/system.
                    || PathBuf::from("/boot/system"),
                    |provider| {
                        if provider == &package.revisioned_name() {
                            PathBuf::from(".self")
                        } else {
                            Path::new("..").join(provider).join(".self")
                        }
                    },
                );
                let link = package_link.join(link_name);
                let _ = fs::remove_file(&link);
                #[cfg(unix)]
                std::os::unix::fs::symlink(&target, &link)
                    .with_context(|| format!("symlinking {}", link.display()))?;
            }
        }

        // The base package link is created by the loop above: the base
        // package's revisioned name is the same as the port's revisioned name.
        Ok(Staging {
            root,
            base_prefix,
            port_links,
        })
    }

    fn install_dir(&self, port: &Port, package: &Package) -> PathBuf {
        let _ = port;
        self.root.join(package.revisioned_name())
    }

    /// Redirect prefix-based shell variables into the staging tree.
    fn shell_variables(&self, port: &Port) -> BTreeMap<String, String> {
        let mut vars = port.action_shell_variables();
        let old_prefix = vars.get("prefix").cloned().unwrap_or_default();
        let new_prefix = self.base_prefix.display().to_string();

        for value in vars.values_mut() {
            if !old_prefix.is_empty() && value.contains(&old_prefix) {
                *value = value.replace(&old_prefix, &new_prefix);
            }
        }
        vars.insert("prefix".into(), new_prefix.clone());
        vars.insert("sysconfDir".into(), format!("{}/settings", new_prefix));
        vars.insert(
            "portPackageLinksDir".into(),
            self.port_links.display().to_string(),
        );
        vars.insert("installDestDir".into(), String::new());
        if let Some(debug) = vars.get_mut("debugInfoDir") {
            *debug = format!("{}/develop/debug", new_prefix);
        }
        vars
    }
}

fn package_fs_link_name(name: &str) -> String {
    name.replace(':', "~").to_ascii_lowercase()
}

fn remove_empty_settings_dirs(port: &Port, staging: &Staging) -> Result<()> {
    for package in &port.packages {
        if package.is_source() {
            continue;
        }
        let settings = staging.install_dir(port, package).join("settings");
        if settings.is_dir() {
            let empty = std::fs::read_dir(&settings)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false);
            if empty {
                let _ = std::fs::remove_dir(&settings);
            }
        }
    }
    Ok(())
}

/// Remove the top-level directories HaikuPorter cleans up after `packageEntries`
/// has moved their contents into sub-packages.
fn remove_empty_top_level_dirs(install_dir: &Path) {
    for name in [
        "add-ons",
        "apps",
        "bin",
        "data",
        "develop",
        "documentation",
        "lib",
        "preferences",
    ] {
        let path = install_dir.join(name);
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let empty = fs::read_dir(&path)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if empty {
            let _ = fs::remove_dir(&path);
        }
    }
}

/// mimeset creates `data/mime_db` even when there is nothing to record.
/// HaikuPorter removes that empty tree, and gives generated MIME entries a
/// fixed timestamp so packages are reproducible.
fn finalize_mime_db(install_dir: &Path) -> Result<()> {
    let mime_db = install_dir.join("data").join("mime_db");
    if !mime_db.is_dir() {
        return Ok(());
    }

    let mut entries =
        fs::read_dir(&mime_db).with_context(|| format!("reading {}", mime_db.display()))?;
    if entries.next().is_none() {
        fs::remove_dir(&mime_db).with_context(|| format!("removing {}", mime_db.display()))?;
        let data = install_dir.join("data");
        if fs::read_dir(&data)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false)
        {
            fs::remove_dir(&data).with_context(|| format!("removing {}", data.display()))?;
        }
        return Ok(());
    }

    // 2001-08-18 00:00:00 UTC, matching HaikuPorter's fixed timestamp.
    let timestamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(998_092_800);
    let times = fs::FileTimes::new()
        .set_accessed(timestamp)
        .set_modified(timestamp);
    for entry in fs::read_dir(&mime_db).with_context(|| format!("reading {}", mime_db.display()))? {
        let entry = entry.with_context(|| format!("reading {}", mime_db.display()))?;
        let path = entry.path();
        if let Ok(file) = fs::OpenOptions::new().write(true).open(&path) {
            let _ = file.set_times(times);
        }
    }
    Ok(())
}

/// Build a port end-to-end.
pub fn build_port<F>(
    port: &mut Port,
    options: &BuildOptions,
    policy: &mut Policy,
    mut log: F,
) -> Result<Vec<PathBuf>>
where
    F: FnMut(&str),
{
    let recipe = port.parse()?.clone();
    port.ensure_prepared_recipe()?;
    policy.check_port(port)?;
    port.create_work_dirs()?;

    log(&format!(
        "host security: dev bindfs filter: {}",
        if crate::sandbox::bindfs_filter_supported() {
            "yes"
        } else {
            "no"
        }
    ));
    log(&format!(
        "host security: process jail: {}",
        if crate::jail::team_jail_supported() {
            "yes"
        } else {
            "no"
        }
    ));

    log(&format!(
        "building {} revision {} for {}",
        port.versioned_name(),
        recipe.revision,
        port.effective_target_architecture
    ));
    log(&format!("work directory: {}", port.work_dir.display()));

    let staging = Staging::create(port)?;
    let variables = staging.shell_variables(port);

    let main_layout = recipe
        .sources
        .iter()
        .find(|spec| spec.index == "1")
        .or_else(|| recipe.sources.first())
        .map(|spec| SourceLayout::for_port(port, spec));
    let source_available = main_layout
        .as_ref()
        .map(|layout| layout.source_dir.is_dir())
        .unwrap_or(true);

    let mut patch_applied = options.patch && !options.force && port.check_flag("patch", "1");
    let detected_patched = options.patch
        && !options.force
        && !options.no_git_repo
        && source_available
        && source::recipe_sources_are_patched(port, &recipe);

    if patch_applied && !source_available {
        log("stale patch flags detected (source tree is missing); resetting them");
        for spec in &recipe.sources {
            port.unset_flag("patchset", &spec.index);
        }
        port.unset_flag("patch", "1");
        patch_applied = false;
    }

    let already_patched = patch_applied || detected_patched;
    if already_patched {
        log("detected previously applied patches; reusing the existing source tree");
        for spec in &recipe.sources {
            port.set_flag("unpack", &spec.index)?;
            port.set_flag("patchset", &spec.index)?;
        }
        port.set_flag("patch", "1")?;
    }

    let layouts = if already_patched {
        recipe
            .sources
            .iter()
            .map(|spec| SourceLayout::for_port(port, spec))
            .collect()
    } else {
        prepare_sources(port, &recipe, options, &mut log)?
    };
    if layouts.is_empty() {
        log("no source archives (meta port or package-based source)");
    }
    populate_additional_files(port, &mut log)?;

    // Recipe actions run in the main source directory (index "1"). Additional
    // sources (for example upstream patch files) have their own directories.
    let action_dir = layouts
        .iter()
        .find(|layout| layout.index == "1")
        .or_else(|| layouts.first())
        .map(|layout| layout.source_dir.clone())
        .unwrap_or_else(|| port.work_dir.clone());
    if !action_dir.exists() {
        fs::create_dir_all(&action_dir)
            .with_context(|| format!("creating {}", action_dir.display()))?;
    }

    if options.patch {
        if already_patched || port.check_flag("patch", "1") {
            log("detected previously applied PATCH function; skipping patch phase");
            for spec in &recipe.sources {
                port.set_flag("patchset", &spec.index)?;
            }
            port.set_flag("patch", "1")?;
        } else if recipe.has_phase(Phase::Patch) {
            // If local patches are already applied, discard any partial PATCH
            // changes and restart from the local-patched commit.
            if !options.no_git_repo {
                if let Some(layout) = main_layout.as_ref() {
                    if port.check_flag("patchset", "1") && layout.source_dir.join(".git").exists() {
                        log("resetting source tree to local-patched state before re-running PATCH");
                        source::reset_git_to(&layout.source_dir, "HEAD")?;
                        port.unset_flag("build", "1");
                    } else if !layout.source_dir.join(".git").exists() {
                        source::ensure_git_repository(port, &layout.source_dir)?;
                    }
                }
            }

            run_phase(
                port,
                Phase::Patch,
                &variables,
                &action_dir,
                options,
                None,
                &mut log,
            )?;

            if !options.no_git_repo {
                for layout in &layouts {
                    source::commit_patch_phase(port, &layout.source_dir)?;
                }
            }
            port.set_flag("patch", "1")?;
            port.unset_flag("build", "1");
        } else {
            log("no PATCH function; skipping patch phase");
            port.set_flag("patch", "1")?;
        }
    } else {
        log("patching disabled");
    }

    let sandbox_needed = options.sandbox
        && (options.build || options.package || options.test)
        && port.platform.is_haiku();
    let sandbox = if sandbox_needed {
        Some(Sandbox::new(
            port,
            options.sandbox_packages.clone(),
            options.allow_network,
        )?)
    } else {
        if options.sandbox && !port.platform.is_haiku() {
            log("sandbox requested but this platform has no packagefs chroot; using staged build");
        }
        None
    };

    if let Some(sandbox) = &sandbox {
        if let Err(error) = sandbox.setup(&mut log) {
            sandbox.cleanup(false, &mut log);
            return Err(error);
        }
    }
    let sandbox_variables = sandbox
        .as_ref()
        .map(|sandbox| sandbox.shell_variables(port, &variables));
    let phase_variables = sandbox_variables.as_ref().unwrap_or(&variables);

    let phases = (|| -> Result<()> {
        if options.build {
            if recipe.has_phase(Phase::Build) {
                if port.check_flag("build", "1") && !options.force {
                    log(
                        "skipping build: already built in this work directory (use --force to rebuild)",
                    );
                } else {
                    run_phase(
                        port,
                        Phase::Build,
                        phase_variables,
                        &action_dir,
                        options,
                        sandbox.as_ref(),
                        &mut log,
                    )?;
                    port.set_flag("build", "1")?;
                }
            } else {
                log("no BUILD function; skipping build phase");
            }
        } else {
            log("building disabled");
        }

        if options.package {
            if recipe.has_phase(Phase::Install) {
                run_phase(
                    port,
                    Phase::Install,
                    phase_variables,
                    &action_dir,
                    options,
                    sandbox.as_ref(),
                    &mut log,
                )?;
            } else {
                log("no INSTALL function; skipping install phase");
            }
        } else {
            log("packaging disabled");
        }

        if options.test {
            if recipe.has_phase(Phase::Test) {
                run_phase(
                    port,
                    Phase::Test,
                    phase_variables,
                    &action_dir,
                    options,
                    sandbox.as_ref(),
                    &mut log,
                )?;
            } else {
                log("no TEST function; skipping test phase");
            }
        }

        Ok(())
    })();

    if let Some(sandbox) = &sandbox {
        sandbox.cleanup(phases.is_ok(), &mut log);
    }
    phases?;

    if options.package {
        remove_empty_settings_dirs(port, &staging)?;
    }

    let mut outputs = Vec::new();
    if options.package {
        log("collecting packages");
        for package in port.packages.clone() {
            if package.is_source() {
                continue;
            }
            let install_dir = staging.install_dir(port, &package);
            create_package(port, &recipe, &package, &install_dir, policy, &mut log)?;
            outputs.push(move_package(port, &package, &mut log)?);
        }

        if let Some(source_package) = port.source_package().cloned() {
            let install_dir = staging.install_dir(port, &source_package);
            create_source_package(
                port,
                &recipe,
                &source_package,
                &install_dir,
                &layouts,
                &mut log,
            )?;
            outputs.push(move_package(port, &source_package, &mut log)?);
        }
    }

    if options.package {
        // Packaging has drained the staged install trees; remove them unless
        // the user is inspecting a failure (errors return before this point).
        util::remove_dir_if_exists(&port.packaging_base_dir)?;
    }

    log(&format!(
        "finished {} ({} package(s))",
        port.versioned_name(),
        outputs.len()
    ));
    Ok(outputs)
}

fn prepare_sources<F>(
    port: &Port,
    recipe: &Recipe,
    options: &BuildOptions,
    log: &mut F,
) -> Result<Vec<SourceLayout>>
where
    F: FnMut(&str),
{
    let mut layouts = Vec::new();
    for spec in &recipe.sources {
        let layout = SourceLayout::for_port(port, spec);
        if is_source_package_source(spec) {
            log(&format!(
                "source {} comes from a package; skipping download",
                layout.index
            ));
            // The source package is expected to have been extracted by the
            // caller. We still record the layout so actions can find it.
            layouts.push(layout);
            continue;
        }

        log(&format!(
            "fetching source {} -> {}",
            layout.index,
            layout.fetch_target.display()
        ));
        source::fetch(port, &layout, spec)?;
        source::validate_checksum(port, &layout, spec)?;
        log(&format!("checksum ready for source {}", layout.index));

        let unpacked = source::unpack(port, &layout, options.force)?;
        if unpacked {
            log(&format!("unpacked source {}", layout.index));
            // A fresh unpack invalidates any previous build output.
            port.unset_flag("build", "1");
        } else {
            log(&format!("source {} is already unpacked", layout.index));
        }

        if options.patch && !layout.patches.is_empty() {
            let applied =
                source::apply_patches(port, &layout, !options.no_git_repo, options.force)?;
            if applied {
                log(&format!(
                    "applied {} patch file(s) to source {}",
                    layout.patches.len(),
                    layout.index
                ));
                port.unset_flag("build", "1");
            } else {
                log(&format!(
                    "patch set for source {} is already applied; skipping",
                    layout.index
                ));
            }
        } else if !options.patch {
            log(&format!("skipping patches for source {}", layout.index));
        }

        layouts.push(layout);
    }
    Ok(layouts)
}

fn populate_additional_files<F>(port: &Port, log: &mut F) -> Result<()>
where
    F: FnMut(&str),
{
    if !port.additional_files_dir.is_dir() {
        return Ok(());
    }
    log(&format!(
        "copying additional files from {}",
        port.additional_files_dir.display()
    ));
    let target = port.work_dir.join("additional-files");
    util::copy_dir_all(&port.additional_files_dir, &target)?;
    Ok(())
}

fn inner_sandbox_path(path: &Path, root: &Path) -> Result<String> {
    let path_text = path.display().to_string();
    let root_text = root.display().to_string();
    let root_text = root_text.trim_end_matches('/');
    if path_text == root_text {
        return Ok("/".to_string());
    }
    if let Some(rest) = path_text.strip_prefix(&format!("{}/", root_text)) {
        return Ok(format!("/{}", rest));
    }
    Err(Error::msg(format!(
        "path {} is outside the sandbox root {}",
        path.display(),
        root.display()
    )))
}

fn run_phase<F>(
    port: &Port,
    phase: Phase,
    variables: &BTreeMap<String, String>,
    cwd: &Path,
    options: &BuildOptions,
    sandbox: Option<&Sandbox>,
    log: &mut F,
) -> Result<()>
where
    F: FnMut(&str),
{
    let mut vars = variables.clone();
    let file_to_parse = if sandbox.is_some() {
        "/port.recipe".to_string()
    } else {
        port.prepared_recipe_file.display().to_string()
    };
    vars.insert("fileToParse".into(), file_to_parse);
    vars.insert("recipeAction".into(), phase.as_str().to_string());
    if options.quiet {
        vars.insert("quiet".into(), "1".into());
    }
    if port.platform.is_haiku()
        && !port.config.is_cross_build_repository
        && port.secondary_architecture.is_none()
    {
        vars.insert("ikubuilderApplyCommonFlags".into(), "1".into());
    }

    let script = format!(
        "{}{}",
        shell::variable_setters(&vars),
        crate::scriptlets::RECIPE_ACTION
    );
    let extra_env = BTreeMap::new();
    let env = shell::shell_env(&extra_env);

    let inner_cwd = if let Some(sandbox) = sandbox {
        Some(inner_sandbox_path(cwd, &sandbox.root)?)
    } else {
        None
    };
    let display_cwd = inner_cwd
        .clone()
        .unwrap_or_else(|| cwd.display().to_string());

    log(&format!("==> {} phase in {}", phase, display_cwd));
    let started = std::time::Instant::now();
    let result = if let (Some(sandbox), Some(inner_cwd)) = (sandbox, inner_cwd.as_deref()) {
        sandbox.run_phase(&script, &env, inner_cwd, &mut *log)
    } else {
        shell::run_shell_streaming(&script, &env, cwd, &mut *log)
    };
    let elapsed = started.elapsed();
    match &result {
        Ok(()) => log(&format!(
            "<== {} phase finished in {:.1}s",
            phase,
            elapsed.as_secs_f64()
        )),
        Err(_) => log(&format!(
            "<== {} phase failed after {:.1}s",
            phase,
            elapsed.as_secs_f64()
        )),
    }
    result.map_err(|error| Error::msg(format!("{} phase failed: {}", phase, error)))
}

fn create_package<F>(
    port: &Port,
    recipe: &Recipe,
    package: &Package,
    install_dir: &Path,
    policy: &mut Policy,
    log: &mut F,
) -> Result<()>
where
    F: FnMut(&str),
{
    let mut package = package.clone();
    policy.add_implicit_requires(
        &mut package,
        install_dir,
        port.secondary_architecture
            .as_ref()
            .map(|architecture| architecture.as_str()),
    )?;

    fs::create_dir_all(install_dir)
        .with_context(|| format!("creating {}", install_dir.display()))?;

    // Ship license files with the package.
    if port.licenses_dir.is_dir() {
        let target = install_dir.join("data/licenses");
        util::copy_dir_all(&port.licenses_dir, &target)?;
    }

    log(&format!(
        "packaging {} from {}",
        package.versioned_name(),
        install_dir.display()
    ));
    let package_info = package.render_package_info(&port.config, recipe, true);
    util::write_atomic(install_dir.join(".PackageInfo"), package_info.as_bytes())?;

    policy.check_package_directory(&port.name, &package, install_dir)?;
    remove_empty_top_level_dirs(install_dir);

    if let Some(mimeset) = port.config.mimeset_command() {
        log("mimesetting packaged files");
        let mut command = std::process::Command::new(mimeset);
        command
            .arg("--all")
            .arg("--mimedb")
            .arg("data/mime_db")
            .arg("--mimedb")
            .arg(
                port.config
                    .system_mime_db
                    .as_deref()
                    .map(Path::display)
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "/boot/system/data/mime_db".to_string()),
            )
            .arg(".")
            .current_dir(install_dir);
        util::run_capture(&mut command).context("running mimeset")?;
        finalize_mime_db(install_dir)?;
    }

    let output = port.hpkg_dir.join(package.hpkg_name());
    let package_command = port
        .config
        .package_command()
        .ok_or_else(|| Error::msg("the 'package' command was not found"))?;

    let mut command = std::process::Command::new(package_command);
    command.arg("create");
    if let Some(level) = port.config.package_compression_level {
        command.arg(format!("-{}", level));
    }
    command.arg(&output).current_dir(install_dir);
    log(&format!("creating package {}", output.display()));
    let result = util::run_capture(&mut command)?;
    if !result.stdout.trim().is_empty() {
        log(result.stdout.trim_end());
    }
    log(&format!("created {}", package.hpkg_name()));

    // Write a sidecar so later dependency resolution does not have to inspect
    // the package itself.
    std::fs::create_dir_all(&port.config.repository_path)?;
    package.write_dependency_info(&port.config.repository_path)?;

    Ok(())
}

fn create_source_package<F>(
    port: &Port,
    recipe: &Recipe,
    package: &Package,
    install_dir: &Path,
    layouts: &[SourceLayout],
    log: &mut F,
) -> Result<()>
where
    F: FnMut(&str),
{
    fs::create_dir_all(install_dir)
        .with_context(|| format!("creating {}", install_dir.display()))?;

    let sources_root = install_dir
        .join("develop/sources")
        .join(port.revisioned_name());
    fs::create_dir_all(&sources_root)?;

    for layout in layouts {
        if !layout.source_dir.is_dir() {
            continue;
        }
        let name = layout
            .source_base_dir
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("source"));
        util::copy_dir_all(&layout.source_dir, sources_root.join(name))?;
    }

    if port.patches_dir.is_dir() {
        let target = sources_root.join("patches");
        util::copy_dir_all(&port.patches_dir, &target)?;
    }
    if port.licenses_dir.is_dir() {
        util::copy_dir_all(&port.licenses_dir, sources_root.join("licenses"))?;
    }
    if port.additional_files_dir.is_dir() {
        util::copy_dir_all(
            &port.additional_files_dir,
            sources_root.join("additional-files"),
        )?;
    }
    if recipe.path.is_file() {
        let _ = fs::copy(
            &recipe.path,
            sources_root.join(
                recipe
                    .path
                    .file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("recipe")),
            ),
        );
    }

    let package_info = package.render_package_info(&port.config, recipe, false);
    util::write_atomic(install_dir.join(".PackageInfo"), package_info.as_bytes())?;

    log(&format!("packaging source {}", package.versioned_name()));
    let output = port.hpkg_dir.join(package.hpkg_name());
    let package_command = port
        .config
        .package_command()
        .ok_or_else(|| Error::msg("the 'package' command was not found"))?;
    let mut command = std::process::Command::new(package_command);
    command.arg("create");
    if let Some(level) = port.config.package_compression_level {
        command.arg(format!("-{}", level));
    }
    command.arg(&output).current_dir(install_dir);
    log(&format!("creating source package {}", output.display()));
    let result = util::run_capture(&mut command)?;
    if !result.stdout.trim().is_empty() {
        log(result.stdout.trim_end());
    }
    Ok(())
}

fn move_package<F>(port: &Port, package: &Package, log: &mut F) -> Result<PathBuf>
where
    F: FnMut(&str),
{
    let source = port.hpkg_dir.join(package.hpkg_name());
    if !source.is_file() {
        return Err(Error::msg(format!(
            "package {} was not created",
            source.display()
        )));
    }
    fs::create_dir_all(&port.config.packages_path)
        .with_context(|| format!("creating {}", port.config.packages_path.display()))?;
    let target = port.config.packages_path.join(package.hpkg_name());
    if target.exists() {
        fs::remove_file(&target).ok();
    }
    fs::rename(&source, &target).or_else(|_| {
        fs::copy(&source, &target)?;
        fs::remove_file(&source)
    })?;
    log(&format!("stored package {}", target.display()));
    Ok(target)
}

/// Convenience function for callers that only need to know the package
/// filenames a port would produce.
pub fn package_names(port: &mut Port) -> Result<Vec<String>> {
    port.parse()?;
    Ok(port
        .packages
        .iter()
        .map(|package| package.hpkg_name())
        .collect())
}

/// Verify that the system can build (package command present, ports tree
/// present, etc.).
pub fn check_build_environment(config: &Config) -> Result<()> {
    if !config.tree_path.is_dir() {
        return Err(Error::msg(format!(
            "ports tree {} does not exist",
            config.tree_path.display()
        )));
    }
    if config.package_command().is_none() {
        return Err(Error::msg(
            "the 'package' command is required to create packages",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_paths_are_relative_to_the_work_directory() {
        let root = Path::new("/work-port-1.0");
        assert_eq!(
            inner_sandbox_path(Path::new("/work-port-1.0/sources/port"), root).unwrap(),
            "/sources/port"
        );
        assert_eq!(inner_sandbox_path(root, root).unwrap(), "/");
    }

    #[test]
    fn paths_outside_the_sandbox_are_rejected() {
        let root = Path::new("/work-port-1.0");
        assert!(inner_sandbox_path(Path::new("/somewhere/else"), root).is_err());
    }

    #[test]
    fn package_fs_links_are_lowercase_and_use_tildes() {
        assert_eq!(package_fs_link_name("cmd:llvm_config"), "cmd~llvm_config");
        assert_eq!(package_fs_link_name("lib:libLLVM"), "lib~libllvm");
        assert_eq!(package_fs_link_name("haiku"), "haiku");
    }

    #[test]
    fn empty_top_level_directories_are_removed() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path();
        fs::create_dir_all(install.join("bin")).unwrap();
        fs::write(install.join("bin/tool"), b"x").unwrap();
        fs::create_dir_all(install.join("develop")).unwrap();
        fs::create_dir_all(install.join("lib")).unwrap();

        remove_empty_top_level_dirs(install);

        assert!(install.join("bin").is_dir());
        assert!(!install.join("lib").exists());
        assert!(!install.join("develop").exists());
    }

    #[test]
    fn empty_mime_database_is_removed() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path();
        fs::create_dir_all(install.join("data/mime_db")).unwrap();

        finalize_mime_db(install).unwrap();

        assert!(!install.join("data/mime_db").exists());
        assert!(!install.join("data").exists());
    }

    #[test]
    fn non_empty_mime_database_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let install = temp.path();
        fs::create_dir_all(install.join("data/mime_db")).unwrap();
        fs::write(install.join("data/mime_db/x-supertype"), b"mime").unwrap();

        finalize_mime_db(install).unwrap();

        assert!(install.join("data/mime_db/x-supertype").is_file());
    }
}
