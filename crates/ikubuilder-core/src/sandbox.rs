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

use crate::error::{Context, Error, Result};
use crate::port::Port;
use crate::scriptlets;
use crate::shell;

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
        let root = port.work_dir.display().to_string();
        let mut variables = host_variables.clone();
        if !root.is_empty() {
            for value in variables.values_mut() {
                *value = value.replace(&root, "");
            }
        }

        let revisioned_name = port.revisioned_name();
        variables.insert("workDir".to_string(), "/".to_string());
        variables.insert("portBaseDir".to_string(), "/".to_string());
        variables.insert("fileToParse".to_string(), "/port.recipe".to_string());
        variables.insert(
            "portPackageLinksDir".to_string(),
            format!("/packages/{}", revisioned_name),
        );
        variables.insert(
            "prefix".to_string(),
            format!("/packages/{}/.self", revisioned_name),
        );
        variables.insert(
            "sysconfDir".to_string(),
            format!("/packages/{}/.self/settings", revisioned_name),
        );
        variables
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
        sandbox_env.push((
            "LIBRARY_PATH".to_string(),
            "/boot/system/develop/lib:/boot/system/lib".to_string(),
        ));
        sandbox_env.push(("HAIKU_USE_VENDOR_DIRECTORIES".to_string(), "1".to_string()));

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
        // `pre_exec` runs in the forked child immediately before exec. Keep the
        // closure to syscall-level operations only.
        unsafe {
            command.pre_exec(move || {
                if libc::chroot(root.as_ptr()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::chdir(c"/".as_ptr()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        shell::run_command_streaming(command, log).context("running recipe action inside chroot")
    }
}

fn package_filename(path: &Path) -> Option<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
}
