//! Packages and their on-disk metadata.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::architecture::{Arch, Architectures, Status};
use crate::config::Config;
use crate::error::{Context, Result};
use crate::recipe::{PackageKeys, Recipe, SourceSpec};
use crate::scriptlets;
use crate::util;

/// The kinds of packages a port can produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageType {
    General,
    Development,
    DebugInfo,
    Documentation,
    Source,
}

impl PackageType {
    pub fn from_extension(extension: &str) -> Self {
        match extension {
            "devel" => PackageType::Development,
            "debuginfo" => PackageType::DebugInfo,
            "doc" => PackageType::Documentation,
            "source" => PackageType::Source,
            _ => PackageType::General,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            PackageType::General => "",
            PackageType::Development => "devel",
            PackageType::DebugInfo => "debuginfo",
            PackageType::Documentation => "doc",
            PackageType::Source => "source",
        }
    }
}

impl fmt::Display for PackageType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.extension())
    }
}

/// One package produced by a port.
#[derive(Debug, Clone)]
pub struct Package {
    /// The port name including any secondary-architecture suffix.
    pub port_name: String,
    /// The recipe's base name.
    pub base_name: String,
    /// Recipe extension (`""`, `devel`, ...).
    pub extension: String,
    pub package_type: PackageType,
    pub name: String,
    pub version: String,
    pub revision: u32,
    pub architecture: Arch,
    pub keys: PackageKeys,
    pub is_rigged_source_package: bool,
    /// Prefix used for scriptlet prerequirements (`cmd:<prefix>objcopy`).
    /// This is only set for cross-build repositories and never for the
    /// cross-tools packages themselves.
    pub scriptlet_prefix: Option<String>,
}

impl Package {
    pub fn versioned_name(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }

    pub fn full_version(&self) -> String {
        format!("{}-{}", self.version, self.revision)
    }

    pub fn revisioned_name(&self) -> String {
        format!("{}-{}", self.name, self.full_version())
    }

    pub fn hpkg_name(&self) -> String {
        format!("{}-{}.hpkg", self.revisioned_name(), self.architecture)
    }

    pub fn dependency_info_name(&self) -> String {
        format!("{}.DependencyInfo", self.revisioned_name())
    }

    pub fn provides(&self) -> &[String] {
        &self.keys.provides
    }

    pub fn requires(&self) -> &[String] {
        &self.keys.requires
    }

    pub fn build_requires(&self) -> &[String] {
        &self.keys.build_requires
    }

    pub fn build_prerequires(&self) -> &[String] {
        &self.keys.build_prerequires
    }

    pub fn test_requires(&self) -> &[String] {
        &self.keys.test_requires
    }

    pub fn status_for(&self, target: &Arch, secondary: Option<&Arch>) -> Status {
        match secondary {
            Some(secondary) => self
                .keys
                .architectures
                .secondary_status_for(target.as_str(), secondary.as_str()),
            None => self.keys.architectures.status_for(target.as_str()),
        }
    }

    pub fn is_source(&self) -> bool {
        self.package_type == PackageType::Source
    }

    /// Generate a `.DependencyInfo` file into `repository`.
    pub fn write_dependency_info(&self, repository: &Path) -> Result<PathBuf> {
        let info = DependencyInfo {
            name: self.name.clone(),
            version: self.version.clone(),
            revision: self.revision,
            architecture: self.architecture.to_string(),
            provides: self.keys.provides.clone(),
            requires: clean_requires(&self.keys.requires),
            build_requires: clean_requires(&self.keys.build_requires),
            build_prerequires: clean_requires(&self.keys.build_prerequires),
            test_requires: clean_requires(&self.keys.test_requires),
        };
        let path = repository.join(self.dependency_info_name());
        util::write_atomic(&path, serde_json::to_vec_pretty(&info)?)?;
        Ok(path)
    }

    /// Render the `.PackageInfo` contents for this package.
    pub fn render_package_info(
        &self,
        config: &Config,
        recipe: &Recipe,
        with_activation_actions: bool,
    ) -> String {
        let mut out = String::new();
        out.push_str(&format!("name\t\t\t{}\n", self.name));
        out.push_str(&format!("version\t\t\t{}\n", self.full_version()));
        out.push_str(&format!("architecture\t\t{}\n", self.architecture));
        out.push_str(&format!(
            "summary\t\t\t\"{}\"\n",
            escape(&self.keys.summary)
        ));
        out.push_str(&format!(
            "description\t\t\"{}\"\n",
            escape(&self.keys.description.join("\n"))
        ));
        out.push_str(&format!("packager\t\t\"{}\"\n", config.packager));
        out.push_str(&format!("vendor\t\t\t\"{}\"\n", config.vendor));

        if !self.keys.license.is_empty() {
            out.push_str("licenses {\n");
            for license in &self.keys.license {
                out.push_str(&format!("\t\"{}\"\n", license));
            }
            out.push_str("}\n");
        }
        if !self.keys.copyright.is_empty() {
            out.push_str("copyrights {\n");
            for copyright in &self.keys.copyright {
                out.push_str(&format!("\t\"{}\"\n", copyright));
            }
            out.push_str("}\n");
        }

        let mut requires = clean_requires(&self.keys.requires);
        // Scriptlet prerequirements are needed whenever the package is built
        // inside a chroot; the builder adds them to the build package, but
        // runtime packages do not need them.
        if self.is_source() {
            requires.clear();
        }
        write_list(&mut out, "provides", &self.keys.provides);
        write_list(&mut out, "requires", &requires);
        write_list(&mut out, "supplements", &self.keys.supplements);
        write_list(&mut out, "conflicts", &self.keys.conflicts);
        write_list(&mut out, "freshens", &self.keys.freshens);
        write_list(&mut out, "replaces", &self.keys.replaces);
        write_paths(&mut out, "urls", &self.keys.homepage);

        if with_activation_actions {
            write_paths(
                &mut out,
                "global-writable-files",
                &self.keys.global_writable_files,
            );
            write_paths(
                &mut out,
                "user-settings-files",
                &self.keys.user_settings_files,
            );
            write_list(&mut out, "users", &self.keys.package_users);
            write_list(&mut out, "groups", &self.keys.package_groups);
            write_paths(
                &mut out,
                "post-install-scripts",
                &self.keys.post_install_scripts,
            );
            write_paths(
                &mut out,
                "pre-uninstall-scripts",
                &self.keys.pre_uninstall_scripts,
            );
        }

        write_source_urls(&mut out, &recipe.sources);
        out
    }

    /// Write the `.PackageInfo` for a build package (used for dependency
    /// resolution inside a build), including build-requires.
    pub fn render_build_package_info(&self, config: &Config, recipe: &Recipe) -> String {
        let mut out = String::new();
        out.push_str(&format!("name\t\t\t{}\n", self.name));
        out.push_str(&format!("version\t\t\t{}\n", self.full_version()));
        out.push_str(&format!("architecture\t\t{}\n", self.architecture));
        out.push_str(&format!(
            "summary\t\t\t\"{}\"\n",
            escape(&self.keys.summary)
        ));
        out.push_str(&format!(
            "description\t\t\"{}\"\n",
            escape(&self.keys.description.join("\n"))
        ));
        out.push_str(&format!("packager\t\t\"{}\"\n", config.packager));
        out.push_str(&format!("vendor\t\t\t\"{}\"\n", config.vendor));
        write_list(&mut out, "provides", &self.keys.provides);

        let mut requires = clean_requires(&self.keys.requires);
        requires.extend(clean_requires(&self.keys.build_requires));
        requires.extend(clean_requires(&self.keys.build_prerequires));
        requires.extend(scriptlets::scriptlet_prerequirements(
            self.scriptlet_prefix.as_deref(),
        ));
        requires.dedup();
        write_list(&mut out, "requires", &requires);

        write_source_urls(&mut out, &recipe.sources);
        out
    }

    /// Create a package source-package descriptor for a recipe.
    pub fn source_package(
        name: &str,
        base_name: &str,
        version: &str,
        revision: u32,
        keys: PackageKeys,
        rigged: bool,
    ) -> Package {
        let architecture = Arch::new(if rigged { "rigged" } else { Arch::SOURCE });
        Package {
            port_name: name.to_string(),
            base_name: base_name.to_string(),
            extension: "source".to_string(),
            package_type: PackageType::Source,
            name: name.to_string(),
            version: version.to_string(),
            revision,
            architecture,
            keys,
            is_rigged_source_package: rigged,
            scriptlet_prefix: None,
        }
    }
}

fn clean_requires(values: &[String]) -> Vec<String> {
    values
        .iter()
        .map(|value| value.split('#').next().unwrap_or("").trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn write_list(out: &mut String, keyword: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    out.push_str(keyword);
    out.push_str(" {\n");
    for value in values {
        out.push('\t');
        out.push_str(value);
        out.push('\n');
    }
    out.push_str("}\n");
}

fn write_paths(out: &mut String, keyword: &str, values: &[String]) {
    if values.is_empty() {
        return;
    }
    out.push_str(keyword);
    out.push_str(" {\n");
    for value in values {
        out.push('\t');
        if !value.starts_with('"') && value.contains('/') {
            out.push('"');
            out.push_str(value);
            out.push('"');
        } else {
            out.push_str(value);
        }
        out.push('\n');
    }
    out.push_str("}\n");
}

fn write_source_urls(out: &mut String, sources: &[SourceSpec]) {
    out.push_str("source-urls {\n");
    for source in sources {
        let mut count = 1;
        for uri in &source.uris {
            if uri.contains("file://") {
                continue;
            }
            if count == 1 {
                out.push_str("# Download\n");
            } else {
                out.push_str(&format!("# Location {}\n", count));
            }
            out.push_str(&format!("\t\"{}\"\n", uri));
            count += 1;
        }
    }
    out.push_str("}\n");
}

/// Serialized `.DependencyInfo` used for dependency resolution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependencyInfo {
    pub name: String,
    pub version: String,
    #[serde(default = "default_revision")]
    pub revision: u32,
    pub architecture: String,
    pub provides: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(rename = "buildRequires", default)]
    pub build_requires: Vec<String>,
    #[serde(rename = "buildPrerequires", default)]
    pub build_prerequires: Vec<String>,
    #[serde(rename = "testRequires", default)]
    pub test_requires: Vec<String>,
}

fn default_revision() -> u32 {
    1
}

impl DependencyInfo {
    pub fn versioned_name(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }

    pub fn revisioned_name(&self) -> String {
        format!("{}-{}-{}", self.name, self.version, self.revision)
    }

    pub fn read(path: &Path) -> Result<Self> {
        let contents = util::read_to_string(path)?;
        serde_json::from_str(&contents).with_context(|| format!("parsing {}", path.display()))
    }
}

/// Build a source package's keys from the recipe base keys.
pub fn source_package_keys(recipe: &Recipe, name: &str) -> PackageKeys {
    let mut keys = recipe.base.clone();
    keys.package_name = None;
    keys.package_version = None;
    keys.provides = vec![format!("{} = {}", name, recipe.version)];
    keys.requires.clear();
    keys.build_requires.clear();
    keys.build_prerequires.clear();
    keys.test_requires.clear();
    keys.supplements.clear();
    keys.conflicts.clear();
    keys.freshens.clear();
    keys.replaces.clear();
    keys.global_writable_files.clear();
    keys.user_settings_files.clear();
    keys.package_users.clear();
    keys.package_groups.clear();
    keys.post_install_scripts.clear();
    keys.pre_uninstall_scripts.clear();
    keys.additional_files.clear();
    if let Some(suffix) = crate::recipe::summary_suffix("source") {
        keys.summary = format!("{}{}", recipe.base.summary, suffix);
    }
    keys
}

/// Whether a package of the given extension is buildable for the target.
pub fn package_is_buildable(
    keys: &PackageKeys,
    target: &Arch,
    secondary: Option<&Arch>,
    allow_untested: bool,
) -> bool {
    let status = match secondary {
        Some(secondary) => keys
            .architectures
            .secondary_status_for(target.as_str(), secondary.as_str()),
        None => keys.architectures.status_for(target.as_str()),
    };
    status == Status::Stable || (status == Status::Untested && allow_untested)
}

/// Determine the package architecture for a package.
pub fn package_architecture(
    keys: &PackageKeys,
    target: &Arch,
    secondary: Option<&Arch>,
    host: &Arch,
) -> Option<Arch> {
    if keys.architectures.is_any() {
        return Some(Arch::new(Arch::ANY));
    }
    if let Some(secondary) = secondary {
        if keys.architectures.contains(secondary.as_str()) {
            return Some(host.clone());
        }
    }
    if keys.architectures.contains(target.as_str()) {
        return Some(host.clone());
    }
    None
}

/// A build plan item computed by the dependency resolver.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageArtifact {
    pub name: String,
    pub version: String,
    pub versioned_name: String,
    pub hpkg_name: String,
    pub architecture: String,
    pub extension: String,
}

impl PackageArtifact {
    pub fn from_package(package: &Package) -> Self {
        PackageArtifact {
            name: package.name.clone(),
            version: package.version.clone(),
            versioned_name: package.revisioned_name(),
            hpkg_name: package.hpkg_name(),
            architecture: package.architecture.to_string(),
            extension: package.extension.clone(),
        }
    }
}

/// Architectures helper used by callers that need an empty set.
pub fn empty_architectures() -> Architectures {
    Architectures::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_and_dependency_info_keep_revision() {
        let package = Package {
            port_name: "foo".to_string(),
            base_name: "foo".to_string(),
            extension: String::new(),
            package_type: PackageType::General,
            name: "foo".to_string(),
            version: "1.2".to_string(),
            revision: 3,
            architecture: Arch::new("x86_64"),
            keys: PackageKeys::default(),
            is_rigged_source_package: false,
            scriptlet_prefix: None,
        };

        assert_eq!(package.dependency_info_name(), "foo-1.2-3.DependencyInfo");
        let artifact = PackageArtifact::from_package(&package);
        assert_eq!(artifact.versioned_name, "foo-1.2-3");
        assert_eq!(artifact.hpkg_name, "foo-1.2-3-x86_64.hpkg");

        let info = DependencyInfo {
            name: "foo".to_string(),
            version: "1.2".to_string(),
            revision: 3,
            architecture: "x86_64".to_string(),
            provides: Vec::new(),
            requires: Vec::new(),
            build_requires: Vec::new(),
            build_prerequires: Vec::new(),
            test_requires: Vec::new(),
        };
        let json = serde_json::to_vec(&info).unwrap();
        let parsed: DependencyInfo = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed.revision, 3);
        assert_eq!(parsed.revisioned_name(), "foo-1.2-3");

        // Older sidecars without a revision field still parse as revision 1.
        let old_json = br#"{"name":"foo","version":"1.2","architecture":"x86_64","provides":[]}"#;
        let old: DependencyInfo = serde_json::from_slice(old_json).unwrap();
        assert_eq!(old.revision, 1);
        assert_eq!(old.revisioned_name(), "foo-1.2-1");
    }
}
