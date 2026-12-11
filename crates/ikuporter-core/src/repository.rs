//! A ports tree: scanning, querying and build planning.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::architecture::Arch;
use crate::config::Config;
use crate::dependency::{
    present_records, read_hpkg_record, versioned_name_from_hpkg, BuildGraph, BuildPlanItem,
    PackageRecord,
};
use crate::error::{Context, Error, Result};
use crate::platform::Platform;
use crate::port::{Port, PortOptions};
use crate::recipe::Recipe;
use crate::util;
use crate::version::version_cmp;

/// On-disk recipe cache entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedRecipe {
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
        for entry in self.entries.values() {
            if files.contains(&entry.recipe_path) {
                result.insert(entry.id.clone());
                continue;
            }
            if files.iter().any(|file| file.starts_with(&entry.base_dir)) {
                result.insert(entry.id.clone());
            }
        }
        Ok(result.into_iter().collect())
    }

    /// All package filenames and versioned names currently present.
    pub fn available_packages(&self) -> BTreeSet<String> {
        let mut available = BTreeSet::new();
        let mut directories = vec![self.config.packages_path.clone()];
        if let Ok(system) = self.platform.find_directory("B_SYSTEM_PACKAGES_DIRECTORY") {
            if system != self.config.packages_path {
                directories.push(system);
            }
        }
        for directory in directories {
            collect_packages(&directory, &mut available);
        }
        available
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

        let mut directories = vec![
            self.config.repository_path.clone(),
            self.config.packages_path.clone(),
        ];
        if let Ok(system) = self.platform.find_directory("B_SYSTEM_PACKAGES_DIRECTORY") {
            if !directories.contains(&system) {
                directories.push(system);
            }
        }

        let mut by_name: BTreeMap<String, PackageRecord> = BTreeMap::new();
        for directory in &directories {
            progress(&format!(
                "reading dependency info from {}",
                directory.display()
            ));
            for record in present_records(directory) {
                by_name.entry(record.versioned_name()).or_insert(record);
            }
        }

        // Existing packages may not have a `.DependencyInfo` sidecar (for
        // example system packages). Ask the package tool for their metadata.
        if let Some(package_command) = self.config.package_command() {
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
                    inspected += 1;
                    if inspected % 100 == 0 {
                        progress(&format!("  inspected {} installed package(s)", inspected));
                    }
                    if let Some(record) = read_hpkg_record(&path, &package_command) {
                        by_name.entry(record.versioned_name()).or_insert(record);
                    }
                }
            }
            progress(&format!("inspected {} installed package(s)", inspected));
        } else {
            progress("package tool not found; using .DependencyInfo files only");
        }

        let records: Vec<PackageRecord> = by_name.into_values().collect();
        progress(&format!(
            "loaded {} installed-package record(s)",
            records.len()
        ));
        *self.present_cache.lock().expect("present cache poisoned") = Some(records.clone());
        records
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
            available.insert(record.versioned_name());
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

fn collect_packages(directory: &Path, available: &mut BTreeSet<String>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".hpkg") {
            available.insert(name.clone());
            if let Some(versioned) = versioned_name_from_hpkg(&name) {
                available.insert(versioned);
            }
        } else if let Some(versioned) = name.strip_suffix(".DependencyInfo") {
            available.insert(versioned.to_string());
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
