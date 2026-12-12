//! Packaging policy checks.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::package::Package;
use crate::port::Port;

/// A single policy violation.
#[derive(Debug, Clone)]
pub struct Violation {
    pub port: String,
    pub message: String,
}

/// Packaging policy.
#[derive(Debug, Clone)]
pub struct Policy {
    pub strict: bool,
    pub violations: Vec<Violation>,
}

impl Policy {
    pub fn new(strict: bool) -> Self {
        Policy {
            strict,
            violations: Vec::new(),
        }
    }

    /// Check a parsed port before building it.
    pub fn check_port(&mut self, port: &Port) -> Result<()> {
        for package in &port.all_packages {
            for violation in self.check_package(package) {
                self.record(&port.name, violation)?;
            }
        }
        Ok(())
    }

    /// Check a package's metadata.
    pub fn check_package(&self, package: &Package) -> Vec<String> {
        let mut violations = Vec::new();
        if package.name.contains(char::is_whitespace) {
            violations.push(format!(
                "package name '{}' must not contain whitespace",
                package.name
            ));
        }
        if package.keys.summary.is_empty() {
            violations.push(format!("package '{}' has no summary", package.name));
        }
        if package.keys.license.is_empty() && !package.is_source() {
            violations.push(format!("package '{}' has no license", package.name));
        }
        for provide in &package.keys.provides {
            if provide.trim().is_empty() {
                violations.push(format!("package '{}' has an empty provide", package.name));
            }
        }
        violations
    }

    /// Add requirements for libraries that ELF files in the package use but
    /// that are neither declared nor provided by the package.
    ///
    /// HaikuPorter special-cases libstdc++ this way. Other missing libraries
    /// are reported by its policy; for now we add the C++ runtime requirement
    /// so C++ packages remain installable independent of the host's package
    /// set.
    pub fn add_implicit_requires(
        &self,
        package: &mut Package,
        install_dir: &Path,
        secondary_architecture: Option<&str>,
    ) -> Result<()> {
        if package.is_source() {
            return Ok(());
        }

        let suffix = secondary_architecture
            .map(|arch| format!("_{}", arch))
            .unwrap_or_default();
        let requirement = format!("lib:libstdc++{}", suffix);

        let declared: BTreeSet<String> = package
            .keys
            .requires
            .iter()
            .filter_map(|entry| entry.split_whitespace().next())
            .map(str::to_ascii_lowercase)
            .collect();
        if declared.contains(&requirement.to_ascii_lowercase()) {
            return Ok(());
        }

        let provided: BTreeSet<String> = package
            .keys
            .provides
            .iter()
            .filter_map(|entry| entry.split_whitespace().next())
            .map(str::to_ascii_lowercase)
            .collect();
        if provided.contains(&requirement.to_ascii_lowercase()) {
            return Ok(());
        }

        let mut files = Vec::new();
        collect_regular_files(install_dir, &mut files)?;
        if files
            .iter()
            .any(|path| elf_needs_libstdcxx(path).unwrap_or(false))
        {
            package.keys.requires.push(requirement);
        }
        Ok(())
    }

    fn record(&mut self, port: &str, message: String) -> Result<()> {
        self.violations.push(Violation {
            port: port.to_string(),
            message: message.clone(),
        });
        if self.strict {
            return Err(Error::msg(format!(
                "policy violation in {}: {}",
                port, message
            )));
        }
        Ok(())
    }

    /// Run checks that require the package install directory.
    pub fn check_package_directory(
        &mut self,
        port: &str,
        package: &Package,
        install_dir: &Path,
    ) -> Result<()> {
        if !install_dir.is_dir() {
            return self.record(
                port,
                format!("package directory {} is missing", install_dir.display()),
            );
        }
        let has_package_info = install_dir.join(".PackageInfo").is_file();
        if !has_package_info && !package.is_source() {
            return self.record(
                port,
                format!("package {} has no .PackageInfo", package.name),
            );
        }
        Ok(())
    }

    /// Print collected violations.
    pub fn report(&self) {
        for violation in &self.violations {
            eprintln!("policy: {}: {}", violation.port, violation.message);
        }
    }

    /// Ensure a configuration is sane for building.
    pub fn validate_config(&self, config: &Config) -> Result<()> {
        if !config.tree_path.is_dir() {
            return Err(Error::msg(format!(
                "ports tree {} does not exist",
                config.tree_path.display()
            )));
        }
        Ok(())
    }
}

fn collect_regular_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_regular_files(&path, files)?;
        } else if file_type.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

fn elf_needs_libstdcxx(path: &Path) -> Result<bool> {
    let mut header = [0u8; 18];
    let mut file = fs::File::open(path)?;
    if file.read_exact(&mut header).is_err() {
        return Ok(false);
    }
    if &header[0..4] != b"\x7fELF" {
        return Ok(false);
    }
    let little_endian = match header[5] {
        1 => true,
        2 => false,
        _ => return Ok(false),
    };
    let object_type = if little_endian {
        u16::from_le_bytes([header[16], header[17]])
    } else {
        u16::from_be_bytes([header[16], header[17]])
    };
    // Only executable and shared objects have a dynamic section.
    if object_type != 2 && object_type != 3 {
        return Ok(false);
    }

    let Ok(output) = Command::new("readelf").arg("-d").arg(path).output() else {
        return Ok(false);
    };
    if !output.status.success() {
        return Ok(false);
    }
    Ok(String::from_utf8_lossy(&output.stdout).contains("libstdc++.so"))
}
