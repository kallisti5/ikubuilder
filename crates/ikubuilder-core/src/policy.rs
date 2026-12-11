//! Packaging policy checks.

use std::path::Path;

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
