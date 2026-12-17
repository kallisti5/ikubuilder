//! `haikuports.conf` handling.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::architecture::Arch;
use crate::error::{Error, Result};
use crate::util;

/// How network access in the build chroot is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowNetwork {
    No,
    Yes,
    TestOnly,
}

impl AllowNetwork {
    pub fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "yes" | "true" => AllowNetwork::Yes,
            "test_only" => AllowNetwork::TestOnly,
            _ => AllowNetwork::No,
        }
    }

    pub fn allows_build(self) -> bool {
        self == AllowNetwork::Yes
    }

    pub fn allows_test(self) -> bool {
        self != AllowNetwork::No
    }
}

/// Global configuration for an ikubuilder ports-tree instance.
#[derive(Debug, Clone)]
pub struct Config {
    pub tree_path: PathBuf,
    pub output_directory: PathBuf,
    pub packages_path: PathBuf,
    pub repository_path: PathBuf,
    pub target_architecture: Option<Arch>,
    pub secondary_target_architectures: Vec<Arch>,
    pub packager: String,
    pub packager_name: String,
    pub packager_email: String,
    pub vendor: String,
    pub licenses_directory: Option<PathBuf>,
    pub system_mime_db: Option<PathBuf>,
    pub package_command: Option<String>,
    pub package_repo_command: Option<String>,
    pub mimeset_command: Option<String>,
    pub package_compression_level: Option<u8>,
    pub download_mirror: Option<String>,
    pub sourceforge_mirror: Option<String>,
    pub allow_network_in_chroot: AllowNetwork,
    pub allow_untested: bool,
    pub allow_unsafe_sources: bool,
    pub create_source_packages: bool,
    pub download_in_port_directory: bool,
    pub cross_tools: Option<PathBuf>,
    pub cross_devel_package: Option<PathBuf>,
    pub secondary_cross_tools: BTreeMap<String, PathBuf>,
    pub secondary_cross_devel_packages: BTreeMap<String, PathBuf>,
    pub is_cross_build_repository: bool,
}

impl Config {
    /// Load the configuration from an explicit path or one of the standard
    /// locations.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        let path = match explicit {
            Some(path) => path.to_path_buf(),
            None => Self::find_default().ok_or_else(|| {
                Error::msg(
                    "unable to find haikuports.conf in ./haikuports.conf, \
                     ~/config/settings/haikuports.conf or \
                     /system/settings/haikuports.conf",
                )
            })?,
        };
        let raw = parse_config_file(&path)?;
        Self::from_raw(&path, raw)
    }

    /// The standard search order for the configuration file.
    pub fn find_default() -> Option<PathBuf> {
        let local = PathBuf::from("haikuports.conf");
        if local.is_file() {
            return Some(local);
        }
        if let Some(home) = std::env::var_os("HOME") {
            let path = PathBuf::from(home).join("config/settings/haikuports.conf");
            if path.is_file() {
                return Some(path);
            }
        }
        let system = PathBuf::from("/system/settings/haikuports.conf");
        if system.is_file() {
            return Some(system);
        }
        None
    }

    fn from_raw(path: &Path, raw: BTreeMap<String, String>) -> Result<Self> {
        let get = |key: &str| raw.get(key).cloned();
        let required = |key: &str| {
            get(key).ok_or_else(|| {
                Error::msg(format!(
                    "required value '{}' is missing from {}",
                    key,
                    path.display()
                ))
            })
        };

        let tree_path = PathBuf::from(required("TREE_PATH")?);
        let tree_path = if let Some(stripped) = tree_path.to_str() {
            PathBuf::from(stripped.trim_end_matches('/'))
        } else {
            tree_path
        };
        let tree_path = absolute(tree_path);

        let output_directory = absolute(
            get("OUTPUT_DIRECTORY")
                .map(PathBuf::from)
                .unwrap_or_else(|| tree_path.clone()),
        );
        let packages_path = absolute(
            get("PACKAGES_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| output_directory.join("packages")),
        );
        let repository_path = absolute(
            get("REPOSITORY_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| output_directory.join("repository")),
        );

        let packager = required("PACKAGER")?;
        let (packager_name, packager_email) = parse_packager(&packager)?;

        let target_architecture = get("TARGET_ARCHITECTURE")
            .filter(|s| !s.trim().is_empty())
            .map(Arch::new);

        let secondary_target_architectures = get("SECONDARY_TARGET_ARCHITECTURES")
            .map(|s| s.split_whitespace().map(Arch::new).collect::<Vec<Arch>>())
            .unwrap_or_default();

        let secondary_cross_tools = pair_lists(
            &secondary_target_architectures,
            get("SECONDARY_CROSS_TOOLS"),
        )?;
        let secondary_cross_devel_packages = pair_lists(
            &secondary_target_architectures,
            get("SECONDARY_CROSS_DEVEL_PACKAGES"),
        )?;

        let allow_network_in_chroot =
            AllowNetwork::parse(&get("ALLOW_NETWORK_IN_CHROOT").unwrap_or_else(|| "no".into()));

        let compression = get("PACKAGE_COMPRESSION_LEVEL").and_then(|v| v.parse::<u8>().ok());
        let package_compression_level = compression.filter(|level| *level <= 9);

        let is_cross_build_repository = tree_path.join(".cross").exists();
        if is_cross_build_repository && target_architecture.is_none() {
            return Err(Error::msg(format!(
                "TARGET_ARCHITECTURE must be set for a cross-build repository ({})",
                path.display()
            )));
        }

        Ok(Config {
            tree_path,
            output_directory,
            packages_path,
            repository_path,
            target_architecture,
            secondary_target_architectures,
            packager,
            packager_name,
            packager_email,
            vendor: get("VENDOR").unwrap_or_else(|| "Haiku Project".into()),
            licenses_directory: get("LICENSES_DIRECTORY").map(PathBuf::from),
            system_mime_db: get("SYSTEM_MIME_DB").map(PathBuf::from),
            package_command: get("PACKAGE_COMMAND"),
            package_repo_command: get("PACKAGE_REPO_COMMAND"),
            mimeset_command: get("MIMESET_COMMAND"),
            package_compression_level,
            download_mirror: get("DOWNLOAD_MIRROR")
                .or_else(|| Some("https://haikuports-mirror.cdn.haiku-os.org".into())),
            sourceforge_mirror: get("SOURCEFORGE_MIRROR"),
            allow_network_in_chroot,
            allow_untested: parse_bool(&get("ALLOW_UNTESTED").unwrap_or_default()),
            allow_unsafe_sources: parse_bool(&get("ALLOW_UNSAFE_SOURCES").unwrap_or_default()),
            create_source_packages: parse_bool(&get("CREATE_SOURCE_PACKAGES").unwrap_or_default()),
            download_in_port_directory: parse_bool(
                &get("DOWNLOAD_IN_PORT_DIRECTORY").unwrap_or_default(),
            ),
            cross_tools: get("CROSS_TOOLS").map(PathBuf::from),
            cross_devel_package: get("CROSS_DEVEL_PACKAGE").map(PathBuf::from),
            secondary_cross_tools,
            secondary_cross_devel_packages,
            is_cross_build_repository,
        })
    }

    /// Build a configuration suitable for a standalone builder agent that does
    /// not have a `haikuports.conf`.
    pub fn for_builder(
        tree_path: PathBuf,
        work_dir: PathBuf,
        packager: String,
        target_architecture: Arch,
        secondary_target_architectures: Vec<Arch>,
        licenses_directory: Option<PathBuf>,
    ) -> Result<Self> {
        let (packager_name, packager_email) = parse_packager(&packager)?;
        let tree_path = absolute(tree_path);
        let work_dir = absolute(work_dir);
        let packages_path = work_dir.join("packages");
        let repository_path = work_dir.join("repository");
        Ok(Config {
            tree_path: tree_path.clone(),
            output_directory: work_dir,
            packages_path,
            repository_path,
            target_architecture: Some(target_architecture),
            secondary_target_architectures,
            packager,
            packager_name,
            packager_email,
            vendor: "Haiku Project".to_string(),
            licenses_directory,
            system_mime_db: None,
            package_command: None,
            package_repo_command: None,
            mimeset_command: None,
            package_compression_level: None,
            download_mirror: Some("https://haikuports-mirror.cdn.haiku-os.org".to_string()),
            sourceforge_mirror: None,
            allow_network_in_chroot: AllowNetwork::No,
            allow_untested: false,
            allow_unsafe_sources: false,
            create_source_packages: false,
            download_in_port_directory: false,
            cross_tools: None,
            cross_devel_package: None,
            secondary_cross_tools: BTreeMap::new(),
            secondary_cross_devel_packages: BTreeMap::new(),
            is_cross_build_repository: tree_path.join(".cross").exists(),
        })
    }

    /// Resolve a configured command, falling back to `PATH`.
    pub fn command(&self, configured: &Option<String>, default: &str) -> Option<PathBuf> {
        match configured {
            Some(command) if !command.is_empty() => {
                let path = PathBuf::from(command);
                if path.exists() {
                    Some(path)
                } else {
                    which(command)
                }
            }
            _ => which(default),
        }
    }

    pub fn package_command(&self) -> Option<PathBuf> {
        self.command(&self.package_command, "package")
    }

    pub fn package_repo_command(&self) -> Option<PathBuf> {
        self.command(&self.package_repo_command, "package_repo")
    }

    pub fn mimeset_command(&self) -> Option<PathBuf> {
        self.command(&self.mimeset_command, "mimeset")
    }

    /// The architecture builds are performed for, defaulting to the platform
    /// architecture when not cross-building.
    pub fn effective_target_architecture(&self, platform_arch: &Arch) -> Arch {
        self.target_architecture
            .clone()
            .unwrap_or_else(|| platform_arch.clone())
    }
}

fn pair_lists(architectures: &[Arch], value: Option<String>) -> Result<BTreeMap<String, PathBuf>> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let entries: Vec<&str> = value.split_whitespace().collect();
    if entries.is_empty() {
        return Ok(BTreeMap::new());
    }
    if entries.len() != architectures.len() {
        return Err(Error::msg(format!(
            "expected {} entries (one per secondary architecture), got {}",
            architectures.len(),
            entries.len()
        )));
    }
    Ok(architectures
        .iter()
        .zip(entries)
        .map(|(arch, path)| (arch.to_string(), PathBuf::from(path)))
        .collect())
}

/// Resolve a possibly-relative path against the current working directory.
///
/// Paths from the configuration are passed into recipes and subprocesses that
/// run with a different working directory, so they must be absolute.
pub fn absolute(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

fn parse_packager(value: &str) -> Result<(String, String)> {
    let trimmed = value.trim();
    let open = trimmed.find('<');
    let close = trimmed.rfind('>');
    match (open, close) {
        (Some(open), Some(close)) if open < close => {
            let name = trimmed[..open].trim().to_string();
            let email = trimmed[open + 1..close].trim().to_string();
            if name.is_empty() || email.is_empty() {
                Err(Error::msg(format!(
                    "couldn't parse name/email from PACKAGER value '{}'",
                    value
                )))
            } else {
                Ok((name, email))
            }
        }
        _ => Err(Error::msg(format!(
            "couldn't parse name/email from PACKAGER value '{}'",
            value
        ))),
    }
}

fn parse_bool(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "yes" | "true" | "1"
    )
}

fn parse_config_file(path: &Path) -> Result<BTreeMap<String, String>> {
    let contents = util::read_to_string(path)?;
    let mut values = BTreeMap::new();
    for (number, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(Error::msg(format!(
                "{}:{}: expected KEY=\"value\"",
                path.display(),
                number + 1
            )));
        };
        let key = key.trim().to_string();
        let value = unquote(value.trim());
        values.insert(key, value);
    }
    Ok(values)
}

fn unquote(value: &str) -> String {
    let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        &value[1..value.len() - 1]
    } else {
        value
    };
    let mut result = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => result.push('\n'),
                Some('t') => result.push('\t'),
                Some(other) => result.push(other),
                None => result.push('\\'),
            }
        } else {
            result.push(c);
        }
    }
    result
}

/// Find an executable on `PATH`.
pub fn which(name: &str) -> Option<PathBuf> {
    let candidate = PathBuf::from(name);
    if candidate.components().count() > 1 {
        return candidate.is_file().then_some(candidate);
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_packager() {
        let (name, email) = parse_packager("Jane Doe <jane@example.com>").unwrap();
        assert_eq!(name, "Jane Doe");
        assert_eq!(email, "jane@example.com");
    }

    #[test]
    fn unquotes_values() {
        assert_eq!(unquote("\"hello world\""), "hello world");
        assert_eq!(unquote("\"a\\nb\""), "a\nb");
    }

    #[test]
    fn resolves_relative_paths_to_absolute() {
        let relative = PathBuf::from("relative/repository");
        assert!(absolute(relative).is_absolute());

        let already_absolute = PathBuf::from("/tmp/repository");
        assert_eq!(absolute(already_absolute.clone()), already_absolute);
    }

    #[test]
    fn builder_config_paths_are_absolute() {
        let config = Config::for_builder(
            PathBuf::from("haikuports"),
            PathBuf::from("builder-work"),
            "Jane Doe <jane@example.com>".to_string(),
            Arch::new("x86_64"),
            Vec::new(),
            None,
        )
        .unwrap();
        assert!(config.tree_path.is_absolute());
        assert!(config.output_directory.is_absolute());
        assert!(config.packages_path.is_absolute());
        assert!(config.repository_path.is_absolute());
    }
}
