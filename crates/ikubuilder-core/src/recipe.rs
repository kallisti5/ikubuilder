//! The recipe attribute schema and the typed recipe model.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::architecture::{Architectures, Status, KNOWN_ARCHITECTURES};

/// A recipe phase that can be implemented as a shell function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Phase {
    Patch,
    Build,
    Install,
    Test,
}

impl Phase {
    pub const ALL: [Phase; 4] = [Phase::Patch, Phase::Build, Phase::Test, Phase::Install];

    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Patch => "PATCH",
            Phase::Build => "BUILD",
            Phase::Install => "INSTALL",
            Phase::Test => "TEST",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_uppercase().as_str() {
            "PATCH" => Some(Phase::Patch),
            "BUILD" => Some(Phase::Build),
            "INSTALL" => Some(Phase::Install),
            "TEST" => Some(Phase::Test),
            _ => None,
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How an attribute behaves when a sub-package does not specify it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extendable {
    /// Per-port attribute, never suffixed.
    No,
    /// Per-package attribute, inherited from the base package.
    Inherited,
    /// Per-package attribute, reset to its default for sub-packages.
    Default,
}

/// The value type of a recipe attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrKind {
    Str,
    Int,
    List,
    Lines,
    Requires,
    Provides,
    Bool,
    Phase,
    Archs,
    Machine,
}

/// Definition of a supported recipe attribute.
#[derive(Debug, Clone, Copy)]
pub struct AttributeDef {
    pub name: &'static str,
    pub kind: AttrKind,
    pub required: bool,
    pub extendable: Extendable,
    pub indexable: bool,
}

const fn attr(
    name: &'static str,
    kind: AttrKind,
    required: bool,
    extendable: Extendable,
    indexable: bool,
) -> AttributeDef {
    AttributeDef {
        name,
        kind,
        required,
        extendable,
        indexable,
    }
}

use AttrKind::*;
use Extendable::*;

/// Every supported recipe attribute, in the same spirit as HaikuPorter's
/// `recipeAttributes` table.
pub const RECIPE_ATTRIBUTES: &[AttributeDef] = &[
    // Per-port attributes.
    attr("ADDITIONAL_FILES", List, false, No, false),
    attr("BUILD_PACKAGE_ACTIVATION_PHASE", Phase, false, No, false),
    attr("BUILD_PREREQUIRES", Requires, false, No, false),
    attr("BUILD_REQUIRES", Requires, false, No, false),
    attr("DISABLE_SOURCE_PACKAGE", Bool, false, No, false),
    attr("HOMEPAGE", Str, true, No, false),
    attr("MESSAGE", Str, false, No, false),
    attr("REVISION", Int, true, No, false),
    attr("TEST_REQUIRES", Requires, false, No, false),
    // Indexed, per-source attributes.
    attr("CHECKSUM_SHA256", Str, false, No, true),
    attr("PATCHES", List, false, No, true),
    attr("SOURCE_DIR", Str, false, No, true),
    attr("SOURCE_FILENAME", Str, false, No, true),
    attr("SOURCE_URI", List, true, No, true),
    // Per-package attributes.
    attr("ARCHITECTURES", Archs, true, Inherited, false),
    attr("CONFLICTS", Requires, false, Default, false),
    attr("COPYRIGHT", List, false, Inherited, false),
    attr("DESCRIPTION", Lines, true, Inherited, false),
    attr("FRESHENS", Requires, false, Default, false),
    attr("GLOBAL_WRITABLE_FILES", List, false, Default, false),
    attr("LICENSE", List, false, Inherited, false),
    attr("PACKAGE_GROUPS", List, false, Default, false),
    attr("PACKAGE_NAME", Str, false, Default, false),
    attr("PACKAGE_USERS", List, false, Default, false),
    attr("PACKAGE_VERSION", Str, false, Default, false),
    attr("POST_INSTALL_SCRIPTS", List, false, Default, false),
    attr("PRE_UNINSTALL_SCRIPTS", List, false, Default, false),
    attr("PROVIDES", Provides, false, Default, false),
    attr("REPLACES", List, false, Default, false),
    attr("REQUIRES", Requires, false, Default, false),
    attr("SECONDARY_ARCHITECTURES", Archs, false, Inherited, false),
    attr("SUMMARY", Str, true, Inherited, false),
    attr("SUPPLEMENTS", Requires, false, Default, false),
    attr("USER_SETTINGS_FILES", List, false, Default, false),
];

pub fn attribute(name: &str) -> Option<&'static AttributeDef> {
    RECIPE_ATTRIBUTES.iter().find(|a| a.name == name)
}

/// A parsed attribute value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Str(String),
    Int(i64),
    List(Vec<String>),
    Lines(Vec<String>),
    Bool(bool),
    Phase(Phase),
    Architectures(Architectures),
    Machine(String),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::Machine(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[String]> {
        match self {
            Value::List(l) | Value::Lines(l) => Some(l),
            _ => None,
        }
    }

    pub fn as_phase(&self) -> Option<Phase> {
        match self {
            Value::Phase(p) => Some(*p),
            _ => None,
        }
    }

    pub fn as_architectures(&self) -> Option<&Architectures> {
        match self {
            Value::Architectures(a) => Some(a),
            _ => None,
        }
    }
}

/// The default value for an attribute.
pub fn default_value(def: &AttributeDef) -> Value {
    match def.name {
        "ARCHITECTURES" | "SECONDARY_ARCHITECTURES" => Value::Architectures(Architectures::new()),
        "BUILD_PACKAGE_ACTIVATION_PHASE" => Value::Phase(Phase::Build),
        "REVISION" => Value::Int(1),
        "DISABLE_SOURCE_PACKAGE" => Value::Bool(false),
        "DESCRIPTION" => Value::Lines(Vec::new()),
        "ADDITIONAL_FILES" | "PATCHES" => Value::List(Vec::new()),
        "SOURCE_FILENAME" | "CHECKSUM_SHA256" | "SOURCE_DIR" | "MESSAGE" | "PACKAGE_NAME"
        | "PACKAGE_VERSION" => Value::Str(String::new()),
        _ => match def.kind {
            AttrKind::Int => Value::Int(0),
            AttrKind::Bool => Value::Bool(false),
            AttrKind::Phase => Value::Phase(Phase::Build),
            AttrKind::Archs => Value::Architectures(Architectures::new()),
            AttrKind::Machine => Value::Machine(String::new()),
            AttrKind::Lines => Value::Lines(Vec::new()),
            _ => Value::List(Vec::new()),
        },
    }
}

/// SUMMARY suffix appended to inherited sub-package summaries.
pub fn summary_suffix(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "devel" => " (development files)",
        "debuginfo" => " (debug info)",
        "doc" => " (documentation)",
        "source" => " (source files)",
        _ => return None,
    })
}

/// Typed attributes for one package (the base package or a sub-package).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageKeys {
    pub architectures: Architectures,
    pub secondary_architectures: Architectures,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
    pub build_requires: Vec<String>,
    pub build_prerequires: Vec<String>,
    pub test_requires: Vec<String>,
    pub supplements: Vec<String>,
    pub conflicts: Vec<String>,
    pub freshens: Vec<String>,
    pub replaces: Vec<String>,
    pub summary: String,
    pub description: Vec<String>,
    pub homepage: Vec<String>,
    pub copyright: Vec<String>,
    pub license: Vec<String>,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub package_users: Vec<String>,
    pub package_groups: Vec<String>,
    pub global_writable_files: Vec<String>,
    pub user_settings_files: Vec<String>,
    pub post_install_scripts: Vec<String>,
    pub pre_uninstall_scripts: Vec<String>,
    pub additional_files: Vec<String>,
    pub disable_source_package: bool,
    pub build_package_activation_phase: Phase,
    pub revision: u32,
    pub message: Option<String>,
    // Indexed source attributes are only meaningful on the base package but
    // are stored here so the parser can populate the recipe in one pass.
    pub source_uri: BTreeMap<String, Vec<String>>,
    pub source_filename: BTreeMap<String, String>,
    pub checksum_sha256: BTreeMap<String, String>,
    pub source_dir: BTreeMap<String, String>,
    pub patches: BTreeMap<String, Vec<String>>,
}

impl std::default::Default for PackageKeys {
    fn default() -> Self {
        Self {
            architectures: Architectures::new(),
            secondary_architectures: Architectures::new(),
            provides: Vec::new(),
            requires: Vec::new(),
            build_requires: Vec::new(),
            build_prerequires: Vec::new(),
            test_requires: Vec::new(),
            supplements: Vec::new(),
            conflicts: Vec::new(),
            freshens: Vec::new(),
            replaces: Vec::new(),
            summary: String::new(),
            description: Vec::new(),
            homepage: Vec::new(),
            copyright: Vec::new(),
            license: Vec::new(),
            package_name: None,
            package_version: None,
            package_users: Vec::new(),
            package_groups: Vec::new(),
            global_writable_files: Vec::new(),
            user_settings_files: Vec::new(),
            post_install_scripts: Vec::new(),
            pre_uninstall_scripts: Vec::new(),
            additional_files: Vec::new(),
            disable_source_package: false,
            build_package_activation_phase: Phase::Build,
            revision: 1,
            message: None,
            source_uri: BTreeMap::new(),
            source_filename: BTreeMap::new(),
            checksum_sha256: BTreeMap::new(),
            source_dir: BTreeMap::new(),
            patches: BTreeMap::new(),
        }
    }
}

impl PackageKeys {
    /// Apply a parsed attribute value. `index` is only used for indexed
    /// attributes (and is `"1"` for ordinary ones).
    pub fn set(&mut self, key: &str, index: &str, value: Value) {
        match key {
            "ARCHITECTURES" => {
                if let Value::Architectures(a) = value {
                    self.architectures = a;
                }
            }
            "SECONDARY_ARCHITECTURES" => {
                if let Value::Architectures(a) = value {
                    self.secondary_architectures = a;
                }
            }
            "PROVIDES" => self.provides = list(value),
            "REQUIRES" => self.requires = list(value),
            "BUILD_REQUIRES" => self.build_requires = list(value),
            "BUILD_PREREQUIRES" => self.build_prerequires = list(value),
            "TEST_REQUIRES" => self.test_requires = list(value),
            "SUPPLEMENTS" => self.supplements = list(value),
            "CONFLICTS" => self.conflicts = list(value),
            "FRESHENS" => self.freshens = list(value),
            "REPLACES" => self.replaces = list(value),
            "SUMMARY" => {
                if let Value::Str(s) = value {
                    self.summary = s;
                }
            }
            "DESCRIPTION" => self.description = lines(value),
            "HOMEPAGE" => self.homepage = list(value),
            "COPYRIGHT" => self.copyright = list(value),
            "LICENSE" => self.license = list(value),
            "PACKAGE_NAME" => self.package_name = non_empty_str(value),
            "PACKAGE_VERSION" => self.package_version = non_empty_str(value),
            "PACKAGE_USERS" => self.package_users = list(value),
            "PACKAGE_GROUPS" => self.package_groups = list(value),
            "GLOBAL_WRITABLE_FILES" => self.global_writable_files = list(value),
            "USER_SETTINGS_FILES" => self.user_settings_files = list(value),
            "POST_INSTALL_SCRIPTS" => self.post_install_scripts = list(value),
            "PRE_UNINSTALL_SCRIPTS" => self.pre_uninstall_scripts = list(value),
            "ADDITIONAL_FILES" => self.additional_files = list(value),
            "DISABLE_SOURCE_PACKAGE" => {
                if let Value::Bool(b) = value {
                    self.disable_source_package = b;
                }
            }
            "BUILD_PACKAGE_ACTIVATION_PHASE" => {
                if let Value::Phase(p) = value {
                    self.build_package_activation_phase = p;
                }
            }
            "REVISION" => {
                if let Value::Int(i) = value {
                    self.revision = i.max(1) as u32;
                }
            }
            "MESSAGE" => self.message = non_empty_str(value),
            "SOURCE_URI" => {
                if let Some(values) = value_to_list(value) {
                    self.source_uri.insert(index.to_string(), values);
                }
            }
            "SOURCE_FILENAME" => {
                if let Some(s) = non_empty_str(value) {
                    self.source_filename.insert(index.to_string(), s);
                }
            }
            "CHECKSUM_SHA256" => {
                if let Some(s) = non_empty_str(value) {
                    self.checksum_sha256.insert(index.to_string(), s);
                }
            }
            "SOURCE_DIR" => {
                if let Some(s) = non_empty_str(value) {
                    self.source_dir.insert(index.to_string(), s);
                }
            }
            "PATCHES" => {
                if let Some(values) = value_to_list(value) {
                    self.patches.insert(index.to_string(), values);
                }
            }
            _ => {}
        }
    }

    /// Merge values from a base package for attributes that were not explicitly
    /// set on this package.
    pub fn inherit_from(&mut self, base: &PackageKeys, extension: &str) {
        if self.architectures.is_empty() {
            self.architectures = base.architectures.clone();
        }
        if self.secondary_architectures.is_empty() {
            self.secondary_architectures = base.secondary_architectures.clone();
        }
        if self.summary.is_empty() {
            self.summary = base.summary.clone();
            if let Some(suffix) = summary_suffix(extension) {
                self.summary.push_str(suffix);
            }
        }
        if self.description.is_empty() {
            self.description = base.description.clone();
        }
        if self.homepage.is_empty() {
            self.homepage = base.homepage.clone();
        }
        if self.copyright.is_empty() {
            self.copyright = base.copyright.clone();
        }
        if self.license.is_empty() {
            self.license = base.license.clone();
        }
    }
}

fn list(value: Value) -> Vec<String> {
    value_to_list(value).unwrap_or_default()
}

fn lines(value: Value) -> Vec<String> {
    match value {
        Value::Lines(l) | Value::List(l) => l,
        _ => Vec::new(),
    }
}

fn value_to_list(value: Value) -> Option<Vec<String>> {
    match value {
        Value::List(l) | Value::Lines(l) => Some(l),
        Value::Str(s) if !s.is_empty() => Some(vec![s]),
        _ => None,
    }
}

fn non_empty_str(value: Value) -> Option<String> {
    match value {
        Value::Str(s) | Value::Machine(s) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// A source referenced by a recipe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSpec {
    pub index: String,
    pub uris: Vec<String>,
    pub filename: Option<String>,
    pub checksum: Option<String>,
    pub source_dir: Option<String>,
    pub patches: Vec<String>,
}

/// A fully parsed recipe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recipe {
    pub path: PathBuf,
    pub base_name: String,
    pub version: String,
    pub category: String,
    pub revision: u32,
    pub full_version: String,
    pub revisioned_name: String,
    pub base: PackageKeys,
    /// All packages, keyed by extension. The base package uses `""`.
    pub packages: BTreeMap<String, PackageKeys>,
    pub sources: Vec<SourceSpec>,
    pub defined_phases: BTreeSet<Phase>,
    pub shell_variables: BTreeMap<String, String>,
}

impl Recipe {
    pub fn is_meta_port(&self) -> bool {
        self.category == "meta-ports"
    }

    pub fn package_keys(&self, extension: &str) -> Option<&PackageKeys> {
        self.packages.get(extension)
    }

    pub fn has_phase(&self, phase: Phase) -> bool {
        self.defined_phases.contains(&phase)
    }
}

/// Validate the permitted architecture set for a recipe.
pub fn validate_architecture_list(archs: &Architectures, path: &str) -> Result<(), String> {
    for key in archs.0.keys() {
        if key != crate::architecture::Arch::ANY
            && key != crate::architecture::Arch::SOURCE
            && !KNOWN_ARCHITECTURES.contains(&key.as_str())
        {
            return Err(format!("{} refers to unknown architecture {}", path, key));
        }
    }
    if archs.is_any() && archs.0.len() > 1 {
        return Err(format!(
            "{} specifies both 'any' and other architectures",
            path
        ));
    }
    if archs.is_source() && archs.0.len() > 1 {
        return Err(format!(
            "{} specifies both 'source' and other architectures",
            path
        ));
    }
    Ok(())
}

/// Parse an `ARCHITECTURES`-style value.
pub fn parse_architectures(value: &str) -> Result<Architectures, String> {
    let mut result = Architectures::new();
    for token in value.split_whitespace() {
        let token = token.to_ascii_lowercase();
        let (status, arch) = if let Some(rest) = token.strip_prefix('?') {
            (Status::Untested, rest)
        } else if let Some(rest) = token.strip_prefix('!') {
            (Status::Broken, rest)
        } else {
            (Status::Stable, token.as_str())
        };

        if arch == "all" {
            if !result.is_empty() {
                return Err("'all' must not follow other architectures".into());
            }
            for known in KNOWN_ARCHITECTURES {
                result.insert(*known, status);
            }
        } else {
            if arch != crate::architecture::Arch::ANY
                && arch != crate::architecture::Arch::SOURCE
                && !KNOWN_ARCHITECTURES.contains(&arch)
            {
                return Err(format!("unknown architecture '{}'", arch));
            }
            result.insert(arch, status);
        }
    }
    Ok(result)
}
