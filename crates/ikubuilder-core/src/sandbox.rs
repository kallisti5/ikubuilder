//! Haiku chroot sandbox for recipe phases.
//!
//! On Haiku, recipe `BUILD`/`INSTALL`/`TEST` phases run inside a work-directory
//! chroot. The system package set plus the job's dependency packages are
//! symlinked into the chroot and activated via packagefs, matching HaikuPorter's
//! native build model. Source preparation and patching still happen outside the
//! chroot; packaging happens outside it once the mounts have been cleaned up.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use crate::error::{Context, Error, Result};
use crate::port::Port;
use crate::scriptlets;
use crate::shell;

/// Devices that are useful inside a build chroot. Everything else in the
/// host's `/dev` (disks, graphics, input, USB, ...) is hidden when bindfs
/// supports filtering.
pub const DEFAULT_DEV_INCLUDE: &str =
    "null,zero,full,random,urandom,tty,ptmx,pt,tt,console,dprintf";

/// Detect whether the installed bindfs add-on understands the `include` and
/// `exclude` mount parameters.
///
/// The reliable check is a short mount probe; without root (or outside Haiku)
/// fall back to scanning the bindfs add-on for the parameter strings.
pub fn bindfs_filter_supported() -> bool {
    static SUPPORT: OnceLock<bool> = OnceLock::new();
    *SUPPORT.get_or_init(|| match probe_bindfs_filter() {
        Some(supported) => supported,
        None => bindfs_module_has_filter_strings(),
    })
}

fn probe_bindfs_filter() -> Option<bool> {
    if unsafe { libc::geteuid() } != 0 || !Path::new("/boot/system/bin/mount").is_file() {
        return None;
    }

    let temp = tempfile::Builder::new()
        .prefix("ikubuilder-bindfs-probe-")
        .tempdir()
        .ok()?;
    let source = temp.path().join("source");
    let target = temp.path().join("target");
    std::fs::create_dir_all(&source).ok()?;
    std::fs::create_dir_all(&target).ok()?;
    std::fs::write(source.join("visible"), b"").ok()?;
    std::fs::write(source.join("hidden"), b"").ok()?;
    std::fs::write(source.join("excluded"), b"").ok()?;

    let parameters = format!(
        "source={};include=visible,excluded;exclude=excluded",
        source.display()
    );
    let mounted = Command::new("/boot/system/bin/mount")
        .arg("-t")
        .arg("bindfs")
        .arg("-ro")
        .arg("-p")
        .arg(&parameters)
        .arg(&target)
        .output()
        .ok()
        .map(|output| output.status.success())
        .unwrap_or(false);

    let result = if mounted {
        Some(
            target.join("visible").exists()
                && !target.join("hidden").exists()
                && !target.join("excluded").exists(),
        )
    } else {
        None
    };

    if mounted {
        let _ = Command::new("/boot/system/bin/unmount")
            .arg(&target)
            .output();
    }
    result
}

fn bindfs_module_has_filter_strings() -> bool {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("IKUBUILDER_BINDFS_MODULE") {
        candidates.push(PathBuf::from(path));
    }
    candidates.extend([
        PathBuf::from("/boot/system/add-ons/kernel/file_systems/bindfs"),
        PathBuf::from("/boot/system/non-packaged/add-ons/kernel/file_systems/bindfs"),
        PathBuf::from("/boot/home/config/non-packaged/add-ons/kernel/file_systems/bindfs"),
    ]);

    module_has_filter_strings(&candidates)
}

fn module_has_filter_strings(candidates: &[PathBuf]) -> bool {
    for path in candidates {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if bytes.windows(8).any(|window| window == b"include\0")
            && bytes.windows(8).any(|window| window == b"exclude\0")
        {
            return true;
        }
    }
    false
}

/// A prepared chroot sandbox rooted at a port's work directory.
pub struct Sandbox {
    pub root: PathBuf,
    /// All packages activated in packagefs (system + dependencies).
    pub packages: Vec<PathBuf>,
    /// Packages from the builder's system package directory.
    pub system_packages: Vec<PathBuf>,
    /// Packages explicitly required by the job.
    pub dependency_packages: Vec<PathBuf>,
    pub allow_network: bool,
    pub target_architecture: String,
    pub cross_sysroot_dir: Option<PathBuf>,
}

impl Sandbox {
    /// Build the sandbox description.
    ///
    /// `explicit_packages` is the exact activation set resolved by
    /// [`Repository::activation_packages`](crate::repository::Repository::activation_packages).
    /// No extra host packages are added.
    pub fn new(port: &Port, explicit_packages: Vec<PathBuf>, allow_network: bool) -> Result<Self> {
        let mut by_name: BTreeMap<String, PathBuf> = BTreeMap::new();
        for path in explicit_packages {
            let name = package_filename(&path).ok_or_else(|| {
                Error::msg(format!(
                    "sandbox package path has no filename: {}",
                    path.display()
                ))
            })?;
            if !path.is_file() {
                return Err(Error::msg(format!(
                    "sandbox dependency package {} does not exist",
                    path.display()
                )));
            }
            by_name.insert(name, path);
        }

        let system_directory = port
            .platform
            .find_directory("B_SYSTEM_PACKAGES_DIRECTORY")
            .ok();
        let is_system = |path: &PathBuf| {
            system_directory
                .as_ref()
                .map(|directory| path.starts_with(directory))
                .unwrap_or(false)
        };
        let system_packages: Vec<PathBuf> = by_name
            .values()
            .filter(|path| is_system(path))
            .cloned()
            .collect();
        let dependency_packages: Vec<PathBuf> = by_name
            .values()
            .filter(|path| !is_system(path))
            .cloned()
            .collect();
        let packages: Vec<PathBuf> = by_name.into_values().collect();
        if packages.is_empty() {
            return Err(Error::msg(
                "sandbox has no packages to activate (dependency resolution produced an empty set)",
            ));
        }

        std::fs::create_dir_all(&port.work_dir)
            .with_context(|| format!("creating {}", port.work_dir.display()))?;
        // Recipe actions source `/port.recipe` inside the chroot.
        let prepared = port.work_dir.join("port.recipe");
        std::fs::copy(&port.prepared_recipe_file, &prepared).with_context(|| {
            format!(
                "copying {} to {}",
                port.prepared_recipe_file.display(),
                prepared.display()
            )
        })?;

        Ok(Sandbox {
            root: port.work_dir.clone(),
            packages,
            system_packages,
            dependency_packages,
            allow_network,
            target_architecture: port.effective_target_architecture.to_string(),
            cross_sysroot_dir: None,
        })
    }

    /// Mount packagefs, bind /dev and activate the package set.
    pub fn setup<F>(&self, log: &mut F) -> Result<()>
    where
        F: FnMut(&str),
    {
        // The chroot itself only needs privileges; mounting packagefs and
        // bind-mounting /dev additionally require root.
        if unsafe { libc::geteuid() } != 0 {
            return Err(Error::msg(
                "the Haiku chroot sandbox requires root privileges; \
                 run ikubuilder as root or pass --no-chroot",
            ));
        }

        log(&format!(
            "sandbox: activating {} package(s) in {} ({} system + {} dependency)",
            self.packages.len(),
            self.root.display(),
            self.system_packages.len(),
            self.dependency_packages.len()
        ));
        if !self.dependency_packages.is_empty() {
            log("sandbox: dependency packages:");
            for package in &self.dependency_packages {
                if let Some(name) = package_filename(package) {
                    log(&format!("sandbox:   {}", name));
                }
            }
        }
        log("sandbox: system packages:");
        for package in &self.system_packages {
            if let Some(name) = package_filename(package) {
                log(&format!("sandbox:   {}", name));
            }
        }
        let mut variables = BTreeMap::new();
        variables.insert(
            "packages".to_string(),
            self.packages
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        variables.insert("recipeFile".to_string(), "/port.recipe".to_string());
        variables.insert(
            "targetArchitecture".to_string(),
            self.target_architecture.clone(),
        );
        variables.insert("portDir".to_string(), "/".to_string());
        variables.insert(
            "networkEnabled".to_string(),
            if self.allow_network { "true" } else { "false" }.to_string(),
        );
        variables.insert(
            "devFilterEnabled".to_string(),
            if bindfs_filter_supported() {
                "true"
            } else {
                "false"
            }
            .to_string(),
        );
        variables.insert("devInclude".to_string(), DEFAULT_DEV_INCLUDE.to_string());
        if let Some(cross) = &self.cross_sysroot_dir {
            variables.insert("crossSysrootDir".to_string(), cross.display().to_string());
        }

        let env = shell::shell_env(&variables);
        shell::run_shell_streaming(scriptlets::SETUP_CHROOT, &env, &self.root, log)
            .context("setting up build chroot")
    }

    /// Unmount the chroot and clean it up. This is best-effort and safe to call
    /// after a failed setup.
    pub fn cleanup<F>(&self, build_ok: bool, log: &mut F)
    where
        F: FnMut(&str),
    {
        log(&format!(
            "sandbox: cleaning up {} (build {})",
            self.root.display(),
            if build_ok { "succeeded" } else { "failed" }
        ));
        let mut variables = BTreeMap::new();
        if build_ok {
            variables.insert("buildOk".to_string(), "1".to_string());
        }
        if let Some(cross) = &self.cross_sysroot_dir {
            variables.insert("crossSysrootDir".to_string(), cross.display().to_string());
        }
        let env = shell::shell_env(&variables);
        if let Err(error) =
            shell::run_shell_streaming(scriptlets::CLEANUP_CHROOT, &env, &self.root, &mut *log)
        {
            log(&format!("sandbox: cleanup reported an error: {:#}", error));
        }
    }

    /// Convert host absolute shell variables into chroot-relative ones.
    pub fn shell_variables(
        &self,
        port: &Port,
        host_variables: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        rewrite_sandbox_variables(&port.work_dir, &port.revisioned_name(), host_variables)
    }

    /// Run a recipe action script inside the chroot.
    pub fn run_phase<F>(
        &self,
        script: &str,
        env: &[(String, String)],
        inner_cwd: &str,
        log: &mut F,
    ) -> Result<()>
    where
        F: FnMut(&str),
    {
        // Populate /packages with both the packagefs links and the staged
        // package links so helpers such as fixLibtoolArchives see the same
        // layout as a normal Haiku build.
        let script = format!(
            "set -e\n\
             mkdir -p /packages\n\
             for entry in /boot/system/package-links/*; do\n\
             \t[ -e \"$entry\" ] || continue\n\
             \tln -sfn \"$entry\" \"/packages/$(basename \"$entry\")\"\n\
             done\n\
             for entry in /packaging/links/*; do\n\
             \t[ -e \"$entry\" ] || continue\n\
             \tln -sfn \"$entry\" \"/packages/$(basename \"$entry\")\"\n\
             done\n\
             cd {}\n\
             {}",
            shell::shell_quote(inner_cwd),
            script
        );

        let sandbox_env = sandbox_phase_env(env);

        let mut command = Command::new("/bin/bash");
        command
            .arg("-c")
            .arg(script)
            .env_clear()
            .envs(sandbox_env.iter().map(|(key, value)| (key, value)));

        let root = CString::new(self.root.as_os_str().as_bytes()).map_err(|_| {
            Error::msg(format!(
                "sandbox root contains a NUL byte: {}",
                self.root.display()
            ))
        })?;
        let use_jail = crate::jail::team_jail_supported();
        // `pre_exec` runs in the forked child immediately before exec. Keep the
        // closure to syscall-level operations only.
        unsafe {
            command.pre_exec(move || {
                // Entering a chroot is not allowed from a jailed process, so
                // chroot first and only then enter the team jail.
                if libc::chroot(root.as_ptr()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::chdir(c"/".as_ptr()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if use_jail {
                    crate::jail::enter_team_jail()?;
                }
                Ok(())
            });
        }

        shell::run_command_streaming(command, log).context("running recipe action inside chroot")
    }
}

fn sandbox_phase_env(env: &[(String, String)]) -> Vec<(String, String)> {
    let mut sandbox_env: Vec<(String, String)> = env
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "PATH" | "HOME" | "TMPDIR" | "LIBRARY_PATH"))
        .cloned()
        .collect();
    sandbox_env.push((
        "PATH".to_string(),
        "/bin:/boot/system/bin:/boot/system/develop/tools/bin:\
         /boot/system/develop/tools/x86/bin"
            .to_string(),
    ));
    sandbox_env.push(("HOME".to_string(), "/".to_string()));
    sandbox_env.push(("TMPDIR".to_string(), "/tmp".to_string()));
    // Deliberately leave LIBRARY_PATH unset. Haiku's runtime_loader treats
    // LIBRARY_PATH as an override for its default search path, and setting it
    // to only the standard system directories hides tool-local libraries such
    // as /boot/system/develop/tools/rust/lib (breaking rustc silently).
    sandbox_env.push(("HAIKU_USE_VENDOR_DIRECTORIES".to_string(), "1".to_string()));
    sandbox_env
}

fn rewrite_sandbox_variables(
    root: &Path,
    revisioned_name: &str,
    host_variables: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let root_text = root.display().to_string();
    let old_prefix = host_variables.get("prefix").cloned().unwrap_or_default();
    let old_prefix_inner = if root_text.is_empty() {
        old_prefix.clone()
    } else {
        old_prefix.replace(&root_text, "")
    };
    let new_prefix = format!("/packages/{}/.self", revisioned_name);

    let mut variables = host_variables.clone();
    for value in variables.values_mut() {
        if !root_text.is_empty() {
            *value = value.replace(&root_text, "");
        }
        // Rewrite every prefix-derived directory (libDir, developDir, ...),
        // not just `prefix`, so helpers such as packageEntries see paths below
        // the sandbox package prefix.
        if !old_prefix_inner.is_empty() {
            *value = value.replace(&old_prefix_inner, &new_prefix);
        }
    }

    variables.insert("workDir".to_string(), "/".to_string());
    variables.insert("portBaseDir".to_string(), "/".to_string());
    variables.insert("fileToParse".to_string(), "/port.recipe".to_string());
    variables.insert(
        "portPackageLinksDir".to_string(),
        format!("/packages/{}", revisioned_name),
    );
    variables.insert("prefix".to_string(), new_prefix.clone());
    variables.insert("sysconfDir".to_string(), format!("{}/settings", new_prefix));
    if !old_prefix_inner.is_empty() {
        // Files generated before the prefix rewrite (or by an earlier build in
        // the same work directory) can still contain the staging path. Helpers
        // such as fixDevelopLibDirReferences use this to rewrite them.
        variables.insert(
            "ikubuilderStagePrefix".to_string(),
            old_prefix_inner.clone(),
        );
    }
    variables
}

fn package_filename(path: &Path) -> Option<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn sandbox_variables_normalize_all_prefix_directories() {
        let root = Path::new("/work-yara-4.4.0");
        let host_prefix = "/work-yara-4.4.0/packaging/links/yara-4.4.0-2/.self";
        let mut host = BTreeMap::new();
        host.insert("prefix".to_string(), host_prefix.to_string());
        host.insert("developDir".to_string(), format!("{}/develop", host_prefix));
        host.insert("libDir".to_string(), format!("{}/lib", host_prefix));
        host.insert("workDir".to_string(), root.display().to_string());
        host.insert(
            "configureDirArgs".to_string(),
            format!("--prefix={} --libdir={}/lib", host_prefix, host_prefix),
        );

        let variables = rewrite_sandbox_variables(root, "yara-4.4.0-2", &host);
        let sandbox_prefix = "/packages/yara-4.4.0-2/.self";
        assert_eq!(variables["prefix"], sandbox_prefix);
        assert_eq!(
            variables["developDir"],
            format!("{}/develop", sandbox_prefix)
        );
        assert_eq!(variables["libDir"], format!("{}/lib", sandbox_prefix));
        assert_eq!(variables["workDir"], "/");
        assert!(variables["configureDirArgs"].contains(sandbox_prefix));
        assert!(!variables["configureDirArgs"].contains("/packaging/links"));
        assert_eq!(
            variables["ikubuilderStagePrefix"],
            "/packaging/links/yara-4.4.0-2/.self"
        );
    }

    #[test]
    fn sandbox_phase_env_does_not_override_library_path() {
        let env = vec![
            ("PATH".to_string(), "/host/bin".to_string()),
            ("LIBRARY_PATH".to_string(), "/host/lib".to_string()),
            ("CUSTOM".to_string(), "1".to_string()),
        ];
        let sandbox_env: BTreeMap<String, String> = sandbox_phase_env(&env).into_iter().collect();
        assert!(!sandbox_env.contains_key("LIBRARY_PATH"));
        assert_eq!(sandbox_env["HOME"], "/");
        assert_eq!(sandbox_env["TMPDIR"], "/tmp");
        assert_eq!(sandbox_env["CUSTOM"], "1");
        assert!(sandbox_env["PATH"].contains("/boot/system/bin"));
    }

    #[test]
    fn default_dev_include_keeps_required_devices() {
        assert!(DEFAULT_DEV_INCLUDE.split(',').any(|name| name == "null"));
        assert!(DEFAULT_DEV_INCLUDE.split(',').any(|name| name == "random"));
        assert!(!DEFAULT_DEV_INCLUDE.split(',').any(|name| name == "disk"));
    }

    #[test]
    fn module_filter_strings_are_detected() {
        let temp = tempfile::tempdir().unwrap();
        let filtered = temp.path().join("bindfs-filtered");
        std::fs::write(&filtered, b"prefix\0include\0middle\0exclude\0suffix").unwrap();
        assert!(module_has_filter_strings(&[filtered]));

        let unfiltered = temp.path().join("bindfs-unfiltered");
        std::fs::write(&unfiltered, b"prefix\0include\0suffix").unwrap();
        assert!(!module_has_filter_strings(&[unfiltered]));
    }
}
