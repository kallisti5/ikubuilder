//! A ports tree: scanning, querying and build planning.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::architecture::Arch;
use crate::config::Config;
use crate::dependency::{
    architecture_from_hpkg, present_records, read_hpkg_record, revisioned_name_from_hpkg,
    BuildGraph, BuildPlanItem, DependencyAnalysis, PackageRecord, ProvidesIndex, Resolvable,
    ResolvableExpression,
};
use crate::error::{Context, Error, Result};
use crate::package::DependencyInfo;
use crate::platform::Platform;
use crate::port::{Port, PortOptions};
use crate::recipe::Recipe;
use crate::scriptlets;
use crate::util;
use crate::version::version_cmp;

/// Bump when recipe parsing semantics change so old cached recipes are
/// re-evaluated.
const RECIPE_CACHE_VERSION: u32 = 1;

/// On-disk recipe cache entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedRecipe {
    #[serde(default)]
    cache_version: u32,
    modified_nanos: u128,
    recipe: Recipe,
}

/// A recipe location inside the tree.
#[derive(Debug, Clone)]
pub struct PortEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub category: String,
    pub base_dir: PathBuf,
    pub recipe_path: PathBuf,
}

impl PortEntry {
    pub fn versioned_name(&self) -> &str {
        &self.id
    }
}

/// A scanned ports tree.
pub struct Repository {
    pub config: Config,
    pub platform: Platform,
    pub options: PortOptions,
    entries: BTreeMap<String, PortEntry>,
    versions: BTreeMap<String, Vec<String>>,
    recipe_cache: Mutex<BTreeMap<String, Arc<Recipe>>>,
    active_cache: Mutex<BTreeMap<String, Option<String>>>,
    package_index: Mutex<Option<BTreeMap<String, String>>>,
    present_cache: Mutex<Option<Vec<PackageRecord>>>,
}

impl Repository {
    /// Scan a ports tree.
    pub fn scan(config: Config, platform: Platform, options: PortOptions) -> Result<Self> {
        check_format_version(&config.tree_path)?;

        let mut entries = BTreeMap::new();
        let mut versions: BTreeMap<String, Vec<String>> = BTreeMap::new();

        let root = &config.tree_path;
        let categories = std::fs::read_dir(root)
            .with_context(|| format!("reading ports tree {}", root.display()))?;
        for category in categories.flatten() {
            let category_path = category.path();
            if !category_path.is_dir() {
                continue;
            }
            let category_name = category.file_name().to_string_lossy().to_string();
            if category_name.starts_with('.') || !category_name.contains('-') {
                continue;
            }

            let ports = match std::fs::read_dir(&category_path) {
                Ok(ports) => ports,
                Err(_) => continue,
            };
            for port_dir in ports.flatten() {
                let port_path = port_dir.path();
                if !port_path.is_dir() {
                    continue;
                }
                let recipes = match std::fs::read_dir(&port_path) {
                    Ok(recipes) => recipes,
                    Err(_) => continue,
                };
                for recipe in recipes.flatten() {
                    let path = recipe.path();
                    if path.extension() != Some(OsStr::new("recipe")) {
                        continue;
                    }
                    let Some((name, version)) = split_recipe_filename(&path) else {
                        continue;
                    };
                    let id = format!("{}-{}", name, version);
                    entries.insert(
                        id.clone(),
                        PortEntry {
                            id: id.clone(),
                            name: name.clone(),
                            version: version.clone(),
                            category: category_name.clone(),
                            base_dir: port_path.clone(),
                            recipe_path: path.clone(),
                        },
                    );
                    versions.entry(name).or_default().push(version);
                }
            }
        }

        for list in versions.values_mut() {
            list.sort_by(|a, b| version_cmp(a, b));
            list.dedup();
        }

        Ok(Repository {
            config,
            platform,
            options,
            entries,
            versions,
            recipe_cache: Mutex::new(BTreeMap::new()),
            active_cache: Mutex::new(BTreeMap::new()),
            package_index: Mutex::new(None),
            present_cache: Mutex::new(None),
        })
    }

    pub fn entries(&self) -> &BTreeMap<String, PortEntry> {
        &self.entries
    }

    pub fn entry(&self, id: &str) -> Option<&PortEntry> {
        self.entries.get(id)
    }

    pub fn versions_for(&self, name: &str) -> &[String] {
        self.versions.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn port_names(&self) -> impl Iterator<Item = &String> {
        self.versions.keys()
    }

    pub fn all_port_ids(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    /// Load a port, using the recipe cache.
    pub fn load_port(&self, name: &str, version: &str, secondary: Option<Arch>) -> Result<Port> {
        let id = format!("{}-{}", name, version);
        let entry = self
            .entries
            .get(&id)
            .ok_or_else(|| Error::msg(format!("{} not found in tree", id)))?;

        let cache_key = format!(
            "{}::{}",
            id,
            secondary
                .as_ref()
                .map(|a| a.to_string())
                .unwrap_or_default()
        );

        let mut port = Port::new(
            &self.config,
            &self.platform,
            self.options.clone(),
            &entry.name,
            &entry.version,
            &entry.category,
            &entry.base_dir,
            secondary.clone(),
            None,
        );

        let cached = self
            .recipe_cache
            .lock()
            .expect("recipe cache poisoned")
            .get(&cache_key)
            .cloned();
        if let Some(recipe) = cached {
            port.use_recipe(recipe)?;
            return Ok(port);
        }

        if let Some(recipe) = self.load_cached_recipe(entry, secondary.as_ref()) {
            port.use_recipe(recipe.clone())?;
            self.recipe_cache
                .lock()
                .expect("recipe cache poisoned")
                .insert(cache_key, recipe);
            return Ok(port);
        }

        let recipe = port.parse()?;
        self.store_cached_recipe(entry, secondary.as_ref(), &recipe);
        self.recipe_cache
            .lock()
            .expect("recipe cache poisoned")
            .insert(cache_key, recipe);
        Ok(port)
    }

    fn recipe_cache_path(&self, entry: &PortEntry, secondary: Option<&Arch>) -> PathBuf {
        let suffix = secondary
            .map(|arch| format!("-{}", arch))
            .unwrap_or_default();
        let cross = if self.config.is_cross_build_repository {
            "cross"
        } else {
            "native"
        };
        self.config
            .repository_path
            .join("recipeCache")
            .join(format!(
                "{}-{}-{}{}-{}.json",
                entry.name, entry.version, self.platform.target_architecture, suffix, cross
            ))
    }

    fn load_cached_recipe(
        &self,
        entry: &PortEntry,
        secondary: Option<&Arch>,
    ) -> Option<Arc<Recipe>> {
        let path = self.recipe_cache_path(entry, secondary);
        let contents = std::fs::read_to_string(&path).ok()?;
        let cached: CachedRecipe = serde_json::from_str(&contents).ok()?;
        if cached.cache_version != RECIPE_CACHE_VERSION {
            return None;
        }
        if cached.modified_nanos != modified_nanos(&entry.recipe_path) {
            return None;
        }
        if cached.recipe.path != entry.recipe_path {
            return None;
        }
        Some(Arc::new(cached.recipe))
    }

    fn store_cached_recipe(
        &self,
        entry: &PortEntry,
        secondary: Option<&Arch>,
        recipe: &Arc<Recipe>,
    ) {
        let path = self.recipe_cache_path(entry, secondary);
        let cached = CachedRecipe {
            cache_version: RECIPE_CACHE_VERSION,
            modified_nanos: modified_nanos(&entry.recipe_path),
            recipe: recipe.as_ref().clone(),
        };
        match serde_json::to_vec(&cached) {
            Ok(contents) => {
                if let Err(error) = util::write_atomic(&path, contents) {
                    tracing::warn!("unable to write recipe cache {}: {}", path.display(), error);
                }
            }
            Err(error) => tracing::warn!("unable to serialize recipe cache: {}", error),
        }
    }

    /// Whether a port name or port ID resolves to the active buildable version
    /// for this repository's target architecture.
    pub fn is_active_port_target(&self, target: &str) -> bool {
        if let Some(entry) = self.entries.get(target) {
            return self.active_version(&entry.name).as_deref() == Some(entry.version.as_str());
        }
        self.active_version(target).is_some()
    }

    /// The highest version of `name` that is buildable on the target
    /// architecture.
    pub fn active_version(&self, name: &str) -> Option<String> {
        {
            let cache = self.active_cache.lock().expect("active cache poisoned");
            if let Some(cached) = cache.get(name) {
                return cached.clone();
            }
        }

        let mut found = None;
        let versions: Vec<String> = self.versions_for(name).to_vec();
        for version in versions.iter().rev() {
            match self.load_port(name, version, None) {
                Ok(port) if port.is_buildable_on_target_architecture() => {
                    found = Some(version.clone());
                    break;
                }
                _ => continue,
            }
        }

        self.active_cache
            .lock()
            .expect("active cache poisoned")
            .insert(name.to_string(), found.clone());
        found
    }

    pub fn active_port(&self, name: &str) -> Option<Port> {
        let version = self.active_version(name)?;
        self.load_port(name, &version, None).ok()
    }

    /// Load the active version of every port.
    pub fn active_ports(&self) -> Result<Vec<Port>> {
        self.active_ports_with_progress(&mut |_| {})
    }

    /// Load the active version of every port, reporting progress while the
    /// (potentially large) ports tree is scanned.
    pub fn active_ports_with_progress<F>(&self, progress: &mut F) -> Result<Vec<Port>>
    where
        F: FnMut(&str),
    {
        let total = self.versions.len();
        let mut ports = Vec::new();
        for (index, name) in self.versions.keys().enumerate() {
            if index % 100 == 0 || index + 1 == total {
                progress(&format!(
                    "scanning ports: {}/{} ({})",
                    index + 1,
                    total,
                    name
                ));
            }
            if let Some(version) = self.active_version(name) {
                match self.load_port(name, &version, None) {
                    Ok(port) => ports.push(port),
                    Err(error) => progress(&format!("skipping {}: {}", name, error)),
                }
            }
        }
        progress(&format!("loaded {} active ports", ports.len()));
        Ok(ports)
    }

    pub fn search_ports(&self, pattern: Option<&str>) -> Result<Vec<String>> {
        let regex = match pattern {
            Some(pattern) if !pattern.is_empty() => Some(Regex::new(pattern).map_err(|error| {
                Error::msg(format!(
                    "invalid search expression '{}': {}",
                    pattern, error
                ))
            })?),
            _ => None,
        };
        Ok(self
            .versions
            .keys()
            .filter(|name| regex.as_ref().map(|r| r.is_match(name)).unwrap_or(true))
            .cloned()
            .collect())
    }

    /// Build the package-name -> port mapping by parsing every port.
    pub fn package_index(&self) -> Result<BTreeMap<String, String>> {
        if let Some(index) = self
            .package_index
            .lock()
            .expect("package index poisoned")
            .as_ref()
        {
            return Ok(index.clone());
        }

        let mut index = BTreeMap::new();
        for name in self.versions.keys() {
            let Some(version) = self.active_version(name) else {
                continue;
            };
            let Ok(port) = self.load_port(name, &version, None) else {
                continue;
            };
            for package in &port.all_packages {
                index
                    .entry(package.name.clone())
                    .or_insert_with(|| port.id());
            }
        }

        *self.package_index.lock().expect("package index poisoned") = Some(index.clone());
        Ok(index)
    }

    pub fn search_packages(&self, pattern: Option<&str>, filenames: bool) -> Result<Vec<String>> {
        let regex = match pattern {
            Some(pattern) if !pattern.is_empty() => Some(Regex::new(pattern).map_err(|error| {
                Error::msg(format!(
                    "invalid search expression '{}': {}",
                    pattern, error
                ))
            })?),
            _ => None,
        };

        let mut results = Vec::new();
        for name in self.versions.keys() {
            let Some(version) = self.active_version(name) else {
                continue;
            };
            let Ok(port) = self.load_port(name, &version, None) else {
                continue;
            };
            for package in &port.all_packages {
                if regex
                    .as_ref()
                    .map(|r| r.is_match(&package.name))
                    .unwrap_or(true)
                {
                    results.push(if filenames {
                        package.hpkg_name()
                    } else {
                        package.name.clone()
                    });
                }
            }
        }
        results.sort();
        results.dedup();
        Ok(results)
    }

    pub fn ports_for_packages(&self, package_names: &[String]) -> Result<Vec<String>> {
        let mut result = BTreeSet::new();
        for name in self.versions.keys() {
            let Some(version) = self.active_version(name) else {
                continue;
            };
            let Ok(port) = self.load_port(name, &version, None) else {
                continue;
            };
            if port
                .all_packages
                .iter()
                .any(|package| package_names.contains(&package.name))
            {
                result.insert(port.id());
            }
        }
        Ok(result.into_iter().collect())
    }

    pub fn ports_for_files(&self, files: &[PathBuf]) -> Result<Vec<String>> {
        let files: BTreeSet<PathBuf> = files.iter().cloned().collect();
        let mut result = BTreeSet::new();
        // Only map changed files to ports that are active and buildable on the
        // target architecture. A port directory can contain several recipe
        // versions, and an inactive version must not make the whole changed
        // plan fail to resolve.
        for name in self.versions.keys() {
            let Some(version) = self.active_version(name) else {
                continue;
            };
            let id = format!("{}-{}", name, version);
            let Some(entry) = self.entries.get(&id) else {
                continue;
            };
            if files.contains(&entry.recipe_path)
                || files.iter().any(|file| file.starts_with(&entry.base_dir))
            {
                result.insert(id);
            }
        }
        Ok(result.into_iter().collect())
    }

    fn package_directories(&self) -> Vec<PathBuf> {
        let root = &self.config.packages_path;
        let mut directories = vec![root.clone()];
        for architecture in [self.platform.target_architecture.as_str(), Arch::ANY] {
            let legacy = root.join(architecture);
            if legacy.is_dir() && !directories.contains(&legacy) {
                directories.push(legacy.clone());
            }
            let repository_packages = legacy.join("packages");
            if repository_packages.is_dir() && !directories.contains(&repository_packages) {
                directories.push(repository_packages);
            }
        }
        directories
    }

    /// All package filenames and versioned names currently present for this
    /// repository's target architecture (including architecture-independent
    /// `any` packages).
    pub fn available_packages(&self) -> BTreeSet<String> {
        let mut available = BTreeSet::new();
        let target = self.platform.target_architecture.as_str();
        let mut directories = self.package_directories();
        if let Ok(system) = self.platform.find_directory("B_SYSTEM_PACKAGES_DIRECTORY") {
            if !directories.contains(&system) {
                directories.push(system);
            }
        }
        for directory in directories {
            collect_packages(&directory, target, &mut available);
        }
        available
    }

    /// Drop cached package-presence information after new packages have been
    /// added to the packages directory.
    pub fn invalidate_present_cache(&self) {
        *self.present_cache.lock().expect("present cache poisoned") = None;
    }

    /// Extra records from `.DependencyInfo` files and existing packages.
    pub fn present_records(&self) -> Vec<PackageRecord> {
        self.present_records_with_progress(&mut |_| {})
    }

    fn present_records_with_progress<F>(&self, progress: &mut F) -> Vec<PackageRecord>
    where
        F: FnMut(&str),
    {
        if let Some(cached) = self
            .present_cache
            .lock()
            .expect("present cache poisoned")
            .as_ref()
        {
            progress(&format!(
                "using {} cached installed-package record(s)",
                cached.len()
            ));
            return cached.clone();
        }

        let target_architecture = self.platform.target_architecture.as_str();
        let mut directories = vec![self.config.repository_path.clone()];
        directories.extend(self.package_directories());
        if let Ok(system) = self.platform.find_directory("B_SYSTEM_PACKAGES_DIRECTORY") {
            if !directories.contains(&system) {
                directories.push(system);
            }
        }

        // Only sidecars with a matching `.hpkg` on disk may count as present.
        // Otherwise a stale `.DependencyInfo` (for example a removed devel
        // package) would hide the need to build a missing dependency.
        let mut hpkg_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
        for directory in &directories {
            collect_hpkg_paths(directory, target_architecture, &mut hpkg_paths);
        }

        let mut by_name: BTreeMap<String, PackageRecord> = BTreeMap::new();
        let mut stale_sidecars = 0usize;
        for directory in &directories {
            progress(&format!(
                "reading dependency info from {}",
                directory.display()
            ));
            for record in present_records(directory) {
                if !architecture_matches(&record.architecture, target_architecture)
                    || !hpkg_paths.contains_key(&record.revisioned_name())
                {
                    stale_sidecars += 1;
                    continue;
                }
                by_name.entry(record.revisioned_name()).or_insert(record);
            }
        }
        if stale_sidecars > 0 {
            progress(&format!(
                "ignored {} dependency-info file(s) with no matching package",
                stale_sidecars
            ));
        }

        // Existing packages may not have a `.DependencyInfo` sidecar (for
        // example system packages). Read their embedded `.PackageInfo`
        // metadata directly with hpkg-rs.
        let mut inspected = 0usize;
        for directory in &directories {
            let Ok(entries) = std::fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("hpkg") {
                    continue;
                }
                let filename = entry.file_name().to_string_lossy().to_string();
                if let Some(architecture) = architecture_from_hpkg(&filename) {
                    if !architecture_matches(&architecture, target_architecture) {
                        continue;
                    }
                }
                inspected += 1;
                if inspected % 100 == 0 {
                    progress(&format!("  inspected {} installed package(s)", inspected));
                }
                if let Some(record) = read_hpkg_record(&path) {
                    if architecture_matches(&record.architecture, target_architecture) {
                        by_name.entry(record.revisioned_name()).or_insert(record);
                    }
                }
            }
        }
        progress(&format!("inspected {} installed package(s)", inspected));

        let records: Vec<PackageRecord> = by_name.into_values().collect();
        progress(&format!(
            "loaded {} installed-package record(s)",
            records.len()
        ));
        *self.present_cache.lock().expect("present cache poisoned") = Some(records.clone());
        records
    }

    /// Resolve the exact package set the sandbox must activate for a port.
    ///
    /// This starts from the port's build requirements, prerequisites, runtime
    /// requirements and scriptlet prerequisites, then follows the runtime
    /// requirements of every selected package. Unlike the buildmaster plan it
    /// only considers packages that are actually present on this machine, which
    /// is what packagefs must activate for the build.
    pub fn activation_packages(&self, port: &Port, include_test: bool) -> Result<Vec<PathBuf>> {
        self.activation_packages_with_progress(port, include_test, &mut |_| {})
    }

    /// Like [`activation_packages`], but reports skipped packages through the
    /// progress callback.
    pub fn activation_packages_with_progress<F>(
        &self,
        port: &Port,
        include_test: bool,
        progress: &mut F,
    ) -> Result<Vec<PathBuf>>
    where
        F: FnMut(&str),
    {
        let system_directory = self
            .platform
            .find_directory("B_SYSTEM_PACKAGES_DIRECTORY")
            .ok();
        let target_architecture = self.platform.target_architecture.as_str();
        let mut paths: BTreeMap<String, PathBuf> = BTreeMap::new();
        // Prefer the installed system copy when the same version is also
        // present in the package work directory.
        for directory in self.package_directories() {
            collect_hpkg_paths(&directory, target_architecture, &mut paths);
        }
        let mut system_base = BTreeSet::new();
        if let Some(system_directory) = &system_directory {
            let mut system_paths = BTreeMap::new();
            collect_hpkg_paths(system_directory, target_architecture, &mut system_paths);
            system_base.extend(system_paths.values().cloned());
            paths.extend(system_paths);
        }

        // A previously built copy of the port itself must not satisfy its own
        // build tools; use the system-provided package instead.
        let own_package_names: BTreeSet<String> = port
            .packages
            .iter()
            .map(|package| package.name.clone())
            .collect();

        let records = self.present_records();
        let mut index = ProvidesIndex::new();
        for record in &records {
            if record.is_source() {
                continue;
            }
            // Stale `.DependencyInfo` files may describe packages that are no
            // longer on disk; packagefs can only activate real `.hpkg` files.
            let Some(path) = self.record_package_path(record, &paths, system_directory.as_deref())
            else {
                continue;
            };
            if own_package_names.contains(&record.name)
                && path.starts_with(&self.config.packages_path)
            {
                continue;
            }
            index.add(record.clone());
        }

        // Requirements that are satisfied by one of the port's own packages
        // must not pull in an already-installed copy of the port itself.
        let mut own_names: BTreeSet<String> = BTreeSet::new();
        for package in &port.packages {
            own_names.insert(package.name.clone());
            for provide in &package.keys.provides {
                own_names.insert(Resolvable::parse(provide).name);
            }
        }

        // (expression, skip-if-provided-by-this-port, required-by). Build
        // tools and scriptlet prerequisites must still resolve even when the
        // port itself provides them (for example, building bash needs a host
        // `cmd:bash`); only runtime sub-package self-references are skipped.
        let root_name = port.versioned_name();
        let mut queue: VecDeque<(ResolvableExpression, bool, String)> = VecDeque::new();
        // packagefs needs the base system package even if a recipe does not
        // list it explicitly.
        queue.push_back((
            ResolvableExpression::parse("haiku", false),
            false,
            root_name.clone(),
        ));

        for package in &port.packages {
            if package.is_source() {
                continue;
            }
            for requirement in package
                .keys
                .build_requires
                .iter()
                .chain(package.keys.build_prerequires.iter())
            {
                queue.push_back((
                    ResolvableExpression::parse(requirement, false),
                    false,
                    root_name.clone(),
                ));
            }
            for requirement in &package.keys.requires {
                queue.push_back((
                    ResolvableExpression::parse(requirement, false),
                    true,
                    root_name.clone(),
                ));
            }
            if include_test {
                for requirement in &package.keys.test_requires {
                    queue.push_back((
                        ResolvableExpression::parse(requirement, false),
                        false,
                        root_name.clone(),
                    ));
                }
            }
        }

        let triple_name = if self.config.is_cross_build_repository && !port.name.contains("_cross_")
        {
            port.effective_target_architecture.triple_as_name()
        } else {
            None
        };
        for requirement in scriptlets::scriptlet_prerequirements(triple_name.as_deref()) {
            queue.push_back((
                ResolvableExpression::parse(&requirement, false),
                false,
                root_name.clone(),
            ));
        }

        let mut visited: BTreeSet<String> = BTreeSet::new();
        // Every package in the system package directory forms the base of the
        // sandbox, even when a recipe does not explicitly require it.
        let mut result: BTreeSet<PathBuf> = system_base;
        let mut missing: BTreeSet<String> = BTreeSet::new();
        while let Some((expression, skip_own, required_by)) = queue.pop_front() {
            if expression.name.is_empty() || (skip_own && own_names.contains(&expression.name)) {
                continue;
            }
            let Some(record) = index.find(&expression) else {
                missing.insert(format!("{} (required by {})", expression, required_by));
                continue;
            };
            let Some(path) = self.record_package_path(&record, &paths, system_directory.as_deref())
            else {
                missing.insert(format!(
                    "{} (provider {} is not on disk, required by {})",
                    expression,
                    record.revisioned_name(),
                    required_by
                ));
                continue;
            };
            let key = record
                .hpkg_name
                .clone()
                .unwrap_or_else(|| record.revisioned_name());
            if !visited.insert(key) {
                continue;
            }
            result.insert(path);
            for requirement in &record.requires {
                queue.push_back((
                    ResolvableExpression::parse(requirement, false),
                    true,
                    record.revisioned_name(),
                ));
            }
        }

        if !missing.is_empty() {
            return Err(Error::Resolution(format!(
                "missing sandbox dependencies for {}:\n  {}",
                port.versioned_name(),
                missing.into_iter().collect::<Vec<_>>().join("\n  ")
            )));
        }
        if result.is_empty() {
            return Err(Error::msg(format!(
                "no sandbox packages resolved for {}",
                port.versioned_name()
            )));
        }
        progress(&format!(
            "resolved {} sandbox package(s) for {}",
            result.len(),
            port.versioned_name()
        ));
        Ok(result.into_iter().collect())
    }

    fn record_package_path(
        &self,
        record: &PackageRecord,
        paths: &BTreeMap<String, PathBuf>,
        system_directory: Option<&Path>,
    ) -> Option<PathBuf> {
        if let Some(hpkg_name) = &record.hpkg_name {
            if let Some(system_directory) = system_directory {
                let system = system_directory.join(hpkg_name);
                if system.is_file() {
                    return Some(system);
                }
            }
            let downloaded = self.config.packages_path.join(hpkg_name);
            if downloaded.is_file() {
                return Some(downloaded);
            }
        }
        paths.get(&record.revisioned_name()).cloned()
    }

    /// Compute an ordered build plan for the given targets.
    pub fn build_plan(&self, targets: &[String]) -> Result<Vec<BuildPlanItem>> {
        self.build_plan_with_progress(targets, |_| {})
    }

    /// Compute an ordered build plan, reporting progress while ports and
    /// installed package metadata are scanned.
    pub fn build_plan_with_progress<F>(
        &self,
        targets: &[String],
        mut progress: F,
    ) -> Result<Vec<BuildPlanItem>>
    where
        F: FnMut(&str),
    {
        progress(&format!(
            "scanning ports tree for {} target(s)",
            targets.len()
        ));
        let ports = self.active_ports_with_progress(&mut progress)?;
        progress("reading available packages...");
        let mut available = self.available_packages();
        let mut implicit = self.platform.implicit_provides(true);
        implicit.extend(self.platform.implicit_provides(false));

        progress("reading installed package metadata...");
        let extra = self.present_records_with_progress(&mut progress);
        for record in &extra {
            available.insert(record.revisioned_name());
        }

        progress(&format!(
            "resolving {} target(s) against {} ports...",
            targets.len(),
            ports.len()
        ));
        let graph = BuildGraph::new(&ports, extra, available, implicit);
        let plan = graph.resolve(targets)?;
        progress(&format!("resolved build order: {} port(s)", plan.len()));
        Ok(plan)
    }

    /// Analyze dependency loops and unresolved requirements for the requested
    /// ports. An empty target list analyzes all active ports.
    pub fn analyze_dependencies(&self, targets: &[String]) -> Result<DependencyAnalysis> {
        let ports = self.active_ports_with_progress(&mut |_| {})?;
        let mut available = self.available_packages();
        let mut implicit = self.platform.implicit_provides(true);
        implicit.extend(self.platform.implicit_provides(false));
        let extra = self.present_records_with_progress(&mut |_| {});
        for record in &extra {
            available.insert(record.revisioned_name());
        }
        let graph = BuildGraph::new(&ports, extra, available, implicit);
        let effective_targets: Vec<String> = if targets.is_empty() {
            ports.iter().map(|port| port.name.clone()).collect()
        } else {
            targets.to_vec()
        };
        graph.analyze(&effective_targets)
    }

    /// Check every recipe in the tree, returning `(port id, error)` pairs.
    pub fn lint(&self) -> Vec<(String, String)> {
        self.lint_with_progress(&mut |_| {})
    }

    /// Check every recipe, reporting progress.
    pub fn lint_with_progress<F>(&self, progress: &mut F) -> Vec<(String, String)>
    where
        F: FnMut(&str),
    {
        let total = self.entries.len();
        let mut failures = Vec::new();
        for (index, (id, entry)) in self.entries.iter().enumerate() {
            if index % 100 == 0 || index + 1 == total {
                progress(&format!(
                    "checking recipes: {}/{} ({})",
                    index + 1,
                    total,
                    id
                ));
            }
            match self.load_port(&entry.name, &entry.version, None) {
                Ok(_) => {}
                Err(error) => failures.push((id.clone(), error.to_string())),
            }
        }
        progress(&format!(
            "checked {} recipe(s); {} failure(s)",
            total,
            failures.len()
        ));
        failures
    }
}

fn modified_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn split_recipe_filename(path: &Path) -> Option<(String, String)> {
    let stem = path.file_stem()?.to_string_lossy();
    let (name, version) = stem.rsplit_once('-')?;
    if name.is_empty() || version.is_empty() {
        return None;
    }
    Some((name.to_string(), version.to_string()))
}

fn architecture_matches(architecture: &str, target: &str) -> bool {
    architecture.eq_ignore_ascii_case(target) || architecture.eq_ignore_ascii_case(Arch::ANY)
}

fn collect_hpkg_paths(
    directory: &Path,
    target_architecture: &str,
    paths: &mut BTreeMap<String, PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".hpkg") {
            continue;
        }
        if let Some(architecture) = architecture_from_hpkg(&name) {
            if !architecture_matches(&architecture, target_architecture) {
                continue;
            }
        }
        if let Some(revisioned) = revisioned_name_from_hpkg(&name) {
            paths.insert(revisioned, entry.path());
        }
    }
}

fn collect_packages(directory: &Path, target_architecture: &str, available: &mut BTreeSet<String>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".hpkg") {
            if let Some(architecture) = architecture_from_hpkg(&name) {
                if !architecture_matches(&architecture, target_architecture) {
                    continue;
                }
            } else {
                continue;
            }
            available.insert(name.clone());
            if let Some(revisioned) = revisioned_name_from_hpkg(&name) {
                available.insert(revisioned);
            }
        } else if name.ends_with(".DependencyInfo") {
            if let Ok(info) = DependencyInfo::read(&entry.path()) {
                if architecture_matches(&info.architecture, target_architecture) {
                    available.insert(info.revisioned_name());
                }
            }
        }
    }
}

fn check_format_version(tree_path: &Path) -> Result<()> {
    let file = tree_path.join("FormatVersions");
    if !file.is_file() {
        return Ok(());
    }
    let contents = util::read_to_string(&file)?;
    let regex = Regex::new(r"(?m)^RecipeFormatVersion=(.+?)$").expect("valid regex");
    let Some(captures) = regex.captures(&contents) else {
        return Ok(());
    };
    let value = captures.get(1).map(|m| m.as_str().trim()).unwrap_or("");
    let Ok(version) = value.parse::<u64>() else {
        return Ok(());
    };
    if version > crate::RECIPE_FORMAT_VERSION {
        return Err(Error::msg(format!(
            "the recipe format in {} is newer ({}) than supported ({})",
            tree_path.display(),
            version,
            crate::RECIPE_FORMAT_VERSION
        )));
    }
    if version < crate::RECIPE_FORMAT_VERSION {
        return Err(Error::msg(format!(
            "the recipe format in {} is older ({}) than supported ({}); update the ports tree",
            tree_path.display(),
            version,
            crate::RECIPE_FORMAT_VERSION
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::architecture::Arch;
    use crate::platform::PlatformKind;
    use std::fs;

    fn test_repository(
        entries: Vec<PortEntry>,
        versions: BTreeMap<String, Vec<String>>,
        active: BTreeMap<String, Option<String>>,
    ) -> Repository {
        let tree = PathBuf::from("/tmp/ikubuilder-repository-test-tree");
        let config = Config::for_builder(
            tree,
            PathBuf::from("/tmp/ikubuilder-repository-test-work"),
            "Test <test@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .expect("builder config");
        let platform = Platform {
            kind: PlatformKind::BuildMaster,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };
        let entries = entries
            .into_iter()
            .map(|entry| (entry.id.clone(), entry))
            .collect();
        let versions = versions
            .into_iter()
            .map(|(name, mut list)| {
                list.sort_by(|a, b| version_cmp(a, b));
                (name, list)
            })
            .collect();
        Repository {
            config,
            platform,
            options: PortOptions::default(),
            entries,
            versions,
            recipe_cache: Mutex::new(BTreeMap::new()),
            active_cache: Mutex::new(active),
            package_index: Mutex::new(None),
            present_cache: Mutex::new(None),
        }
    }

    fn entry(tree: &Path, category: &str, name: &str, version: &str) -> PortEntry {
        let base_dir = tree.join(category).join(name);
        PortEntry {
            id: format!("{}-{}", name, version),
            name: name.to_string(),
            version: version.to_string(),
            category: category.to_string(),
            recipe_path: base_dir.join(format!("{}-{}.recipe", name, version)),
            base_dir,
        }
    }

    #[test]
    fn available_packages_are_filtered_by_target_architecture() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::write(dir.path().join("x86_only-1.0-1-x86_64.hpkg"), b"hpkg")
            .expect("write x86 package");
        fs::write(dir.path().join("riscv_only-1.0-1-riscv64.hpkg"), b"hpkg")
            .expect("write riscv package");
        fs::write(dir.path().join("portable-1.0-1-any.hpkg"), b"hpkg").expect("write any package");
        for (architecture, name) in [
            ("x86_64", "nested_x86-1.0-1-x86_64.hpkg"),
            ("riscv64", "nested_riscv-1.0-1-riscv64.hpkg"),
            ("any", "nested_any-1.0-1-any.hpkg"),
        ] {
            let directory = dir.path().join(architecture);
            fs::create_dir_all(&directory).expect("create architecture dir");
            fs::write(directory.join(name), b"hpkg").expect("write nested package");
        }
        for (architecture, name) in [
            ("x86_64", "repository_x86-1.0-1-x86_64.hpkg"),
            ("riscv64", "repository_riscv-1.0-1-riscv64.hpkg"),
            ("any", "repository_any-1.0-1-any.hpkg"),
        ] {
            let directory = dir.path().join(architecture).join("packages");
            fs::create_dir_all(&directory).expect("create repository packages dir");
            fs::write(directory.join(name), b"hpkg").expect("write repository package");
        }
        let mut repository = test_repository(vec![], BTreeMap::new(), BTreeMap::new());
        repository.config.packages_path = dir.path().to_path_buf();

        let available = repository.available_packages();
        assert!(available.contains("x86_only-1.0-1"));
        assert!(available.contains("x86_only-1.0-1-x86_64.hpkg"));
        assert!(available.contains("portable-1.0-1"));
        assert!(available.contains("portable-1.0-1-any.hpkg"));
        assert!(available.contains("nested_x86-1.0-1"));
        assert!(available.contains("nested_any-1.0-1"));
        assert!(available.contains("repository_x86-1.0-1"));
        assert!(available.contains("repository_any-1.0-1"));
        assert!(!available.contains("riscv_only-1.0-1"));
        assert!(!available.contains("riscv_only-1.0-1-riscv64.hpkg"));
        assert!(!available.contains("nested_riscv-1.0-1"));
        assert!(!available.contains("repository_riscv-1.0-1"));
    }

    #[test]
    fn active_port_targets_track_active_versions() {
        let tree = PathBuf::from("/tmp/ikubuilder-repository-test-tree");
        let repository = test_repository(
            vec![
                entry(&tree, "dev-libs", "foo", "1.0"),
                entry(&tree, "dev-libs", "foo", "2.0"),
                entry(&tree, "dev-libs", "bar", "1.0"),
            ],
            BTreeMap::from([
                (
                    "foo".to_string(),
                    vec!["1.0".to_string(), "2.0".to_string()],
                ),
                ("bar".to_string(), vec!["1.0".to_string()]),
            ]),
            BTreeMap::from([
                ("foo".to_string(), Some("2.0".to_string())),
                ("bar".to_string(), None),
            ]),
        );

        assert!(!repository.is_active_port_target("foo-1.0"));
        assert!(repository.is_active_port_target("foo-2.0"));
        assert!(repository.is_active_port_target("foo"));
        assert!(!repository.is_active_port_target("bar-1.0"));
        assert!(!repository.is_active_port_target("bar"));
        assert!(!repository.is_active_port_target("missing"));
    }

    #[test]
    fn ports_for_files_returns_only_the_active_version() {
        let tree = PathBuf::from("/tmp/ikubuilder-repository-test-tree");
        let repository = test_repository(
            vec![
                entry(&tree, "dev-libs", "foo", "1.0"),
                entry(&tree, "dev-libs", "foo", "2.0"),
                entry(&tree, "games", "dead", "1.0"),
            ],
            BTreeMap::from([
                (
                    "foo".to_string(),
                    vec!["1.0".to_string(), "2.0".to_string()],
                ),
                ("dead".to_string(), vec!["1.0".to_string()]),
            ]),
            BTreeMap::from([
                ("foo".to_string(), Some("2.0".to_string())),
                ("dead".to_string(), None),
            ]),
        );

        let foo_dir = tree.join("dev-libs/foo");
        assert_eq!(
            repository
                .ports_for_files(&[foo_dir.join("patches/fix.patch")])
                .unwrap(),
            vec!["foo-2.0".to_string()]
        );
        assert_eq!(
            repository
                .ports_for_files(&[foo_dir.join("foo-1.0.recipe")])
                .unwrap(),
            vec!["foo-2.0".to_string()]
        );
        assert!(repository
            .ports_for_files(&[tree.join("games/dead/dead-1.0.recipe")])
            .unwrap()
            .is_empty());
        assert!(repository
            .ports_for_files(&[tree.join("README.md")])
            .unwrap()
            .is_empty());
    }
}
