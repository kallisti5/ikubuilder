//! A concrete port: a recipe plus its version, directories and packages.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::architecture::{Arch, Status, KNOWN_ARCHITECTURES};
use crate::config::Config;
use crate::error::{Context, Error, Result};
use crate::package::{
    package_architecture, package_is_buildable, source_package_keys, Package, PackageType,
};
use crate::platform::Platform;
use crate::recipe::{PackageKeys, Recipe};
use crate::recipe_parser::{parse_recipe, ParseInput};
use crate::util;

/// Build options that influence the shell environment.
#[derive(Debug, Clone)]
pub struct PortOptions {
    pub jobs: usize,
    pub quiet: bool,
}

impl std::default::Default for PortOptions {
    fn default() -> Self {
        PortOptions {
            jobs: 1,
            quiet: false,
        }
    }
}

/// A port instance.
#[derive(Debug, Clone)]
pub struct Port {
    pub config: Config,
    pub platform: Platform,
    pub options: PortOptions,

    pub base_name: String,
    /// Name including a secondary-architecture suffix, if any.
    pub name: String,
    pub version: String,
    pub category: String,
    pub base_dir: PathBuf,
    pub recipe_path: PathBuf,
    pub secondary_architecture: Option<Arch>,
    pub effective_target_architecture: Arch,
    pub host_architecture: Arch,

    pub work_dir: PathBuf,
    pub download_dir: PathBuf,
    pub patches_dir: PathBuf,
    pub licenses_dir: PathBuf,
    pub additional_files_dir: PathBuf,
    pub source_base_dir: PathBuf,
    pub build_package_dir: PathBuf,
    pub packaging_base_dir: PathBuf,
    pub hpkg_dir: PathBuf,
    pub dummy_prefix_dir: PathBuf,
    pub prepared_recipe_file: PathBuf,

    pub recipe: Option<Arc<Recipe>>,
    pub all_packages: Vec<Package>,
    pub packages: Vec<Package>,
    pub is_meta_port: bool,
}

impl Port {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: &Config,
        platform: &Platform,
        options: PortOptions,
        base_name: impl Into<String>,
        version: impl Into<String>,
        category: impl Into<String>,
        base_dir: impl Into<PathBuf>,
        secondary_architecture: Option<Arch>,
        prepared_recipe: Option<Arc<Recipe>>,
    ) -> Self {
        let base_name = base_name.into();
        let version = version.into();
        let category = category.into();
        let base_dir = base_dir.into();
        let is_meta_port = category == "meta-ports";

        let name = match &secondary_architecture {
            Some(arch) => format!("{}_{}", base_name, arch),
            None => base_name.clone(),
        };

        let work_dir = config
            .output_directory
            .join(format!("work-{}-{}", name, version));

        let download_dir = if config.download_in_port_directory {
            base_dir.join("download")
        } else {
            config.output_directory.join("download")
        };

        let effective_target_architecture = secondary_architecture
            .clone()
            .unwrap_or_else(|| platform.target_architecture.clone());
        let host_architecture = if config.is_cross_build_repository && name.contains("_cross_") {
            platform.architecture.clone()
        } else {
            platform.target_architecture.clone()
        };

        let recipe_path = base_dir.join(format!("{}-{}.recipe", base_name, version));

        let source_base_dir = work_dir.join("sources");
        let build_package_dir = work_dir.join("build-packages");
        let packaging_base_dir = work_dir.join("packaging");
        let hpkg_dir = work_dir.join("hpkgs");
        let dummy_prefix_dir = work_dir.join("dummy-prefix");

        let mut port = Port {
            config: config.clone(),
            platform: platform.clone(),
            options,
            base_name,
            name,
            version,
            category,
            recipe_path,
            patches_dir: base_dir.join("patches"),
            licenses_dir: base_dir.join("licenses"),
            additional_files_dir: base_dir.join("additional-files"),
            base_dir,
            secondary_architecture,
            effective_target_architecture,
            host_architecture,
            work_dir,
            download_dir,
            source_base_dir,
            build_package_dir,
            packaging_base_dir,
            hpkg_dir,
            dummy_prefix_dir,
            prepared_recipe_file: PathBuf::new(),
            recipe: prepared_recipe,
            all_packages: Vec::new(),
            packages: Vec::new(),
            is_meta_port,
        };
        port.prepared_recipe_file = port
            .config
            .repository_path
            .join("recipeCache")
            .join("prepared")
            .join(format!(
                "{}-{}{}-{}.recipe",
                port.name,
                port.version,
                port.secondary_architecture
                    .as_ref()
                    .map(|arch| format!("-{}", arch))
                    .unwrap_or_default(),
                port.effective_target_architecture
            ));
        port
    }

    pub fn id(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }

    pub fn versioned_name(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }

    pub fn revision(&self) -> u32 {
        self.recipe
            .as_ref()
            .map(|recipe| recipe.revision)
            .unwrap_or(1)
    }

    pub fn full_version(&self) -> String {
        format!("{}-{}", self.version, self.revision())
    }

    pub fn revisioned_name(&self) -> String {
        format!("{}-{}", self.name, self.full_version())
    }

    /// Parse the recipe if it has not been parsed yet.
    pub fn parse(&mut self) -> Result<Arc<Recipe>> {
        if let Some(recipe) = &self.recipe {
            if !self.all_packages.is_empty() || recipe.packages.is_empty() {
                return Ok(recipe.clone());
            }
        }

        if !self.recipe_path.is_file() {
            return Err(Error::msg(format!(
                "{} version {} not found (expected {})",
                self.base_name,
                self.version,
                self.recipe_path.display()
            )));
        }

        let shell_variables = self.shell_variables(None, None, false);
        let input = ParseInput {
            path: self.recipe_path.clone(),
            prepared_path: self.prepared_recipe_file.clone(),
            base_name: self.base_name.clone(),
            version: self.version.clone(),
            category: self.category.clone(),
            shell_variables,
            allow_unsafe_sources: self.config.allow_unsafe_sources,
        };
        let recipe = Arc::new(parse_recipe(&input)?);
        self.recipe = Some(recipe.clone());
        self.build_packages(&recipe)?;
        Ok(recipe)
    }

    /// Make sure the prepared recipe file that recipe actions source exists
    /// and is at least as new as the recipe. This is needed when the recipe
    /// came from the persistent cache instead of being parsed in this process.
    pub fn ensure_prepared_recipe(&self) -> Result<()> {
        let needs_write = match (
            std::fs::metadata(&self.prepared_recipe_file).and_then(|m| m.modified()),
            std::fs::metadata(&self.recipe_path).and_then(|m| m.modified()),
        ) {
            (Ok(prepared), Ok(recipe)) => prepared < recipe,
            _ => true,
        };
        if needs_write {
            crate::recipe_parser::prepare_recipe_file(
                &self.recipe_path,
                &self.prepared_recipe_file,
            )?;
        }
        Ok(())
    }

    /// Install an already parsed recipe (used by repositories that cache
    /// parsed recipes).
    pub fn use_recipe(&mut self, recipe: Arc<Recipe>) -> Result<()> {
        self.build_packages(&recipe)?;
        self.recipe = Some(recipe);
        Ok(())
    }

    pub fn recipe(&self) -> Option<&Recipe> {
        self.recipe.as_deref()
    }

    fn build_packages(&mut self, recipe: &Recipe) -> Result<()> {
        self.all_packages.clear();
        self.packages.clear();

        for (extension, keys) in &recipe.packages {
            let package_type = PackageType::from_extension(extension);
            let base_name = if keys.architectures.is_any() {
                self.base_name.clone()
            } else {
                self.name.clone()
            };
            let mut name = if extension.is_empty() {
                base_name
            } else {
                format!("{}_{}", base_name, extension)
            };
            if let Some(custom) = &keys.package_name {
                name = custom.clone();
            }
            let version = keys
                .package_version
                .clone()
                .unwrap_or_else(|| self.version.clone());

            let architecture = package_architecture(
                keys,
                &self.effective_target_architecture,
                self.secondary_architecture.as_ref(),
                &self.host_architecture,
            );

            let scriptlet_prefix =
                if self.config.is_cross_build_repository && !self.name.contains("_cross_") {
                    self.effective_target_architecture.triple_as_name()
                } else {
                    None
                };
            let package = Package {
                port_name: self.name.clone(),
                base_name: self.base_name.clone(),
                extension: extension.clone(),
                package_type,
                name,
                version,
                revision: recipe.revision,
                architecture: architecture
                    .clone()
                    .unwrap_or_else(|| self.host_architecture.clone()),
                keys: keys.clone(),
                is_rigged_source_package: false,
                scriptlet_prefix: scriptlet_prefix.clone(),
            };

            let buildable = architecture.is_some()
                && package_is_buildable(
                    keys,
                    &self.effective_target_architecture,
                    self.secondary_architecture.as_ref(),
                    self.config.allow_untested,
                );
            self.all_packages.push(package.clone());
            if buildable {
                self.packages.push(package);
            }
        }

        // Synthesize a source package unless the recipe disables it, already
        // defines one, or is itself based on a source package.
        let based_on_source_package = recipe.sources.iter().any(|source| {
            source
                .uris
                .iter()
                .any(|uri| uri.to_ascii_lowercase().starts_with("pkg:"))
        });
        if !self.is_meta_port
            && self.config.create_source_packages
            && !recipe.base.disable_source_package
            && !recipe.packages.contains_key("source")
            && !based_on_source_package
        {
            let source_name = format!("{}_source", self.name);
            let keys = source_package_keys(recipe, &source_name);
            let package = Package::source_package(
                &source_name,
                &self.base_name,
                &self.version,
                recipe.revision,
                keys,
                false,
            );
            self.all_packages.push(package.clone());
            self.packages.push(package);
        }

        Ok(())
    }

    /// The status of the port on its effective target architecture.
    pub fn status_on_target_architecture(&self) -> Status {
        let base = self.all_packages.first();
        let Some(base) = base else {
            return Status::Unsupported;
        };
        if base.keys.architectures.is_any() && self.secondary_architecture.is_some() {
            return Status::Unsupported;
        }
        base.status_for(
            &self.effective_target_architecture,
            self.secondary_architecture.as_ref(),
        )
    }

    pub fn is_buildable_on_target_architecture(&self) -> bool {
        matches!(
            self.status_on_target_architecture(),
            Status::Stable | Status::Untested
        ) && (self.status_on_target_architecture() == Status::Stable || self.config.allow_untested)
    }

    pub fn main_package(&self) -> Option<&Package> {
        self.packages
            .iter()
            .find(|package| package.extension.is_empty())
            .or_else(|| self.packages.first())
    }

    pub fn source_package(&self) -> Option<&Package> {
        self.packages
            .iter()
            .find(|package| package.package_type == PackageType::Source)
    }

    /// The `.DependencyInfo` files for all active packages.
    pub fn dependency_info_files(&self, repository: &Path) -> Vec<PathBuf> {
        self.packages
            .iter()
            .map(|package| repository.join(package.dependency_info_name()))
            .collect()
    }

    /// Build the complete shell variable set for recipe parsing and actions.
    pub fn shell_variables(
        &self,
        revision: Option<u32>,
        recipe: Option<&Recipe>,
        include_sources: bool,
    ) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::new();

        // Global variables.
        vars.insert("haikuVersion".into(), "r1~alpha1".into());
        vars.insert(
            "buildArchitecture".into(),
            self.platform.architecture.to_string(),
        );
        vars.insert(
            "targetArchitecture".into(),
            self.platform.target_architecture.to_string(),
        );
        vars.insert("jobs".into(), self.options.jobs.to_string());
        if self.options.jobs > 1 {
            vars.insert("jobArgs".into(), format!("-j{}", self.options.jobs));
        }
        if self.options.quiet {
            vars.insert("quiet".into(), "1".into());
        }

        if self.config.is_cross_build_repository {
            vars.insert("isCrossRepository".into(), "true".into());
            let mut build_triple = self.platform.machine_triple.clone();
            let target_triple = self
                .effective_target_architecture
                .triple()
                .unwrap_or("unknown-unknown-haiku")
                .to_string();
            if build_triple == target_triple {
                build_triple.push_str("_build");
            }
            vars.insert("buildMachineTriple".into(), build_triple.clone());
            vars.insert(
                "buildMachineTripleAsName".into(),
                build_triple.replace('-', "_"),
            );
            vars.insert("targetMachineTriple".into(), target_triple.clone());
            vars.insert(
                "targetMachineTripleAsName".into(),
                target_triple.replace('-', "_"),
            );
        } else {
            vars.insert("isCrossRepository".into(), "false".into());
        }

        // Port variables.
        vars.insert("portName".into(), self.name.clone());
        vars.insert("portBaseName".into(), self.base_name.clone());
        vars.insert("portVersion".into(), self.version.clone());
        vars.insert("portVersionedName".into(), self.versioned_name());
        vars.insert("portBaseDir".into(), self.base_dir.display().to_string());
        vars.insert("packagerName".into(), self.config.packager_name.clone());
        vars.insert("packagerEmail".into(), self.config.packager_email.clone());

        let (revision_text, full_version, revisioned_name) = match revision {
            Some(revision) => (
                revision.to_string(),
                format!("{}-{}", self.version, revision),
                format!("{}-{}-{}", self.name, self.version, revision),
            ),
            None => (
                "$REVISION".to_string(),
                format!("{}-$REVISION", self.version),
                format!("{}-{}-$REVISION", self.name, self.version),
            ),
        };
        vars.insert("portRevision".into(), revision_text);
        vars.insert("portFullVersion".into(), full_version);
        vars.insert("portRevisionedName".into(), revisioned_name.clone());
        vars.insert(
            "SOURCE_DIR".into(),
            format!("{}-{}", self.base_name, self.version),
        );

        // Secondary architecture variables.
        let (secondary_sub_dir, secondary_suffix) = match &self.secondary_architecture {
            Some(arch) => (format!("/{}", arch), format!("_{}", arch)),
            None => (String::new(), String::new()),
        };
        vars.insert("secondaryArchSubDir".into(), secondary_sub_dir.clone());
        vars.insert("secondaryArchSuffix".into(), secondary_suffix);

        let effective_triple = self
            .effective_target_architecture
            .triple()
            .unwrap_or("unknown-unknown-haiku")
            .to_string();
        vars.insert(
            "effectiveTargetArchitecture".into(),
            self.effective_target_architecture.to_string(),
        );
        vars.insert(
            "effectiveTargetMachineTriple".into(),
            effective_triple.clone(),
        );
        vars.insert(
            "effectiveTargetMachineTripleAsName".into(),
            effective_triple.replace('-', "_"),
        );

        // Cross-build directories.
        let mut base_prefix = String::new();
        if self.config.is_cross_build_repository {
            if self.name.contains("_cross_") {
                base_prefix = self
                    .platform
                    .cross_tools_base_prefix(&self.config.output_directory)
                    .display()
                    .to_string();
            } else {
                vars.insert(
                    "installDestDir".into(),
                    self.platform
                        .cross_sysroot_dir(&self.work_dir)
                        .display()
                        .to_string(),
                );
            }
            vars.insert(
                "crossSysrootDir".into(),
                self.platform
                    .cross_sysroot_dir(&self.work_dir)
                    .display()
                    .to_string(),
            );
        }
        vars.entry("installDestDir".into()).or_default();

        let port_package_links_dir = format!("{}/packages/{}", base_prefix, revisioned_name);
        vars.insert("portPackageLinksDir".into(), port_package_links_dir.clone());

        let has_base_package = recipe
            .map(|recipe| {
                recipe
                    .packages
                    .get("")
                    .map(|keys| !keys.provides.is_empty())
                    .unwrap_or(false)
            })
            .unwrap_or(true);

        let prefix = if !has_base_package {
            self.dummy_prefix_dir.display().to_string()
        } else {
            format!("{}/.self", port_package_links_dir)
        };
        let sysconf_dir = if !has_base_package {
            format!("{}/settings", self.dummy_prefix_dir.display())
        } else {
            format!("{}/.settings", port_package_links_dir)
        };

        vars.insert("prefix".into(), prefix.clone());
        vars.insert("sysconfDir".into(), sysconf_dir.clone());

        let relative_configure_dirs: &[(&str, String)] = &[
            ("dataDir", "data".to_string()),
            ("dataRootDir", "data".to_string()),
            ("binDir", format!("bin{}", secondary_sub_dir)),
            ("sbinDir", format!("bin{}", secondary_sub_dir)),
            ("libDir", format!("lib{}", secondary_sub_dir)),
            (
                "includeDir",
                format!("develop/headers{}", secondary_sub_dir),
            ),
            (
                "oldIncludeDir",
                format!("develop/headers{}", secondary_sub_dir),
            ),
            ("docDir", format!("documentation/packages/{}", self.name)),
            ("infoDir", "documentation/info".to_string()),
            ("manDir", "documentation/man".to_string()),
            ("libExecDir", "lib".to_string()),
            ("sharedStateDir", "var".to_string()),
            ("localStateDir", "var".to_string()),
        ];

        let mut configure_args = vec![
            format!("--prefix={}", prefix),
            format!("--sysconfdir={}", sysconf_dir),
        ];
        let mut cmake_args = vec![
            format!("-DCMAKE_INSTALL_PREFIX={}", prefix),
            format!("-DCMAKE_INSTALL_SYSCONFDIR={}", sysconf_dir),
        ];
        let mut configure_variables = vec!["prefix".to_string(), "sysconfDir".to_string()];

        for (name, relative) in relative_configure_dirs {
            let relative_name = format!("relative{}{}", name[..1].to_uppercase(), &name[1..]);
            vars.insert(relative_name, relative.clone());
            let full = format!("{}/{}", prefix, relative);
            vars.insert((*name).to_string(), full.clone());
            configure_args.push(format!("--{}={}", name.to_lowercase(), full));
            cmake_args.push(format!(
                "-DCMAKE_INSTALL_{}={}",
                name.to_uppercase(),
                relative
            ));
            configure_variables.push((*name).to_string());
        }

        vars.insert("configureDirArgs".into(), configure_args.join(" "));
        vars.insert("cmakeDirArgs".into(), cmake_args.join(" "));
        vars.insert(
            "configureDirVariables".into(),
            configure_variables.join(" "),
        );

        let relative_other_dirs: &[(&str, String)] = &[
            ("addOnsDir", format!("add-ons{}", secondary_sub_dir)),
            ("appsDir", "apps".to_string()),
            ("debugInfoDir", "develop/debug".to_string()),
            ("developDir", "develop".to_string()),
            (
                "developDocDir",
                format!("develop/documentation/{}", self.name),
            ),
            ("developLibDir", format!("develop/lib{}", secondary_sub_dir)),
            ("documentationDir", "documentation".to_string()),
            ("fontsDir", "data/fonts".to_string()),
            ("postInstallDir", "boot/post-install".to_string()),
            ("preUninstallDir", "boot/pre-uninstall".to_string()),
            ("preferencesDir", "preferences".to_string()),
            ("settingsDir", "settings".to_string()),
        ];
        for (name, relative) in relative_other_dirs {
            let relative_name = format!("relative{}{}", name[..1].to_uppercase(), &name[1..]);
            vars.insert(relative_name, relative.clone());
            vars.insert((*name).to_string(), format!("{}/{}", prefix, relative));
        }

        // Source directories.
        if include_sources {
            if let Some(recipe) = recipe {
                for source in &recipe.sources {
                    let base = if source.index == "1" {
                        self.source_base_dir.clone()
                    } else {
                        PathBuf::from(format!(
                            "{}-{}",
                            self.source_base_dir.display(),
                            source.index
                        ))
                    };
                    let dir = match &source.source_dir {
                        Some(sub) => {
                            let sub = sub.split('/').next().unwrap_or(sub);
                            base.join(sub)
                        }
                        None => base,
                    };
                    if source.index == "1" {
                        vars.insert("sourceDir".into(), dir.display().to_string());
                    } else {
                        vars.insert(
                            format!("sourceDir{}", source.index),
                            dir.display().to_string(),
                        );
                    }
                }
            }
            vars.insert(
                "packagingBaseDir".into(),
                self.packaging_base_dir.display().to_string(),
            );
            vars.insert("workDir".into(), self.work_dir.display().to_string());
        }

        vars
    }

    /// The shell variables for executing a recipe action.
    pub fn action_shell_variables(&self) -> BTreeMap<String, String> {
        let recipe = self.recipe.as_deref();
        let revision = recipe.map(|r| r.revision);
        self.shell_variables(revision, recipe, true)
    }

    /// Flags are used to make repeated phases and downloads idempotent.
    pub fn set_flag(&self, name: &str, index: &str) -> Result<()> {
        let path = self.flag_path(name, index);
        util::write_atomic(path, b"")
    }

    pub fn unset_flag(&self, name: &str, index: &str) {
        let path = self.flag_path(name, index);
        let _ = std::fs::remove_file(path);
    }

    pub fn check_flag(&self, name: &str, index: &str) -> bool {
        self.flag_path(name, index).exists()
    }

    fn flag_path(&self, name: &str, index: &str) -> PathBuf {
        if index == "1" {
            self.work_dir.join(format!("flag.{}", name))
        } else {
            self.work_dir.join(format!("flag.{}-{}", name, index))
        }
    }

    /// Create the directory skeleton used by a build.
    pub fn create_work_dirs(&self) -> Result<()> {
        for directory in [
            &self.work_dir,
            &self.source_base_dir,
            &self.build_package_dir,
            &self.packaging_base_dir,
            &self.hpkg_dir,
            &self.dummy_prefix_dir,
        ] {
            std::fs::create_dir_all(directory)
                .with_context(|| format!("creating {}", directory.display()))?;
        }
        std::fs::create_dir_all(&self.download_dir)
            .with_context(|| format!("creating {}", self.download_dir.display()))?;
        Ok(())
    }

    pub fn clean_work_directory(&self) -> Result<()> {
        util::remove_dir_if_exists(&self.work_dir)
    }

    /// Utility used by tooling that needs the list of known architectures.
    pub fn known_architectures() -> &'static [&'static str] {
        KNOWN_ARCHITECTURES
    }

    /// Merge package keys for callers that need the base package description.
    pub fn base_keys(&self) -> Option<&PackageKeys> {
        self.recipe.as_ref().map(|recipe| &recipe.base)
    }
}
