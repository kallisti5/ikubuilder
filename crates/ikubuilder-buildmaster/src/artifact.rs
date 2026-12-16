//! Server-side validation for uploaded `.hpkg` artifacts.

use std::path::Path;

use ikubuilder_core::{Error, Result};
use ikubuilder_protocol::ArtifactSpec;

/// Parse an uploaded package and verify that its embedded metadata matches the
/// artifact the job was expected to produce.
pub fn validate_hpkg(path: &Path, artifact: &ArtifactSpec) -> Result<()> {
    let package = hpkg::package::Package::load(path).map_err(|error| {
        Error::msg(format!(
            "invalid hpkg {}: {}",
            path.display(),
            error
        ))
    })?;

    let package_name = package.name.as_deref().ok_or_else(|| {
        Error::msg(format!(
            "hpkg {} has no package name attribute",
            path.display()
        ))
    })?;
    if package_name != artifact.name {
        return Err(Error::msg(format!(
            "hpkg {} declares package name '{}', expected '{}'",
            path.display(),
            package_name,
            artifact.name
        )));
    }

    let package_architecture = package.architecture.as_deref().ok_or_else(|| {
        Error::msg(format!(
            "hpkg {} has no architecture attribute",
            path.display()
        ))
    })?;
    if package_architecture != artifact.architecture {
        return Err(Error::msg(format!(
            "hpkg {} declares architecture '{}', expected '{}'",
            path.display(),
            package_architecture,
            artifact.architecture
        )));
    }

    let package_info = package.read_file(".PackageInfo").map_err(|error| {
        Error::msg(format!(
            "hpkg {} is missing a readable .PackageInfo: {}",
            path.display(),
            error
        ))
    })?;
    let package_info = std::str::from_utf8(package_info).map_err(|error| {
        Error::msg(format!(
            "hpkg {} has non-UTF-8 .PackageInfo: {}",
            path.display(),
            error
        ))
    })?;

    let info_name = package_info_field(package_info, "name").ok_or_else(|| {
        Error::msg(format!(
            "hpkg {} .PackageInfo has no name",
            path.display()
        ))
    })?;
    if info_name != artifact.name {
        return Err(Error::msg(format!(
            "hpkg {} .PackageInfo name '{}', expected '{}'",
            path.display(),
            info_name,
            artifact.name
        )));
    }

    let expected_version = artifact
        .versioned_name
        .strip_prefix(&artifact.name)
        .and_then(|rest| rest.strip_prefix('-'))
        .unwrap_or(&artifact.version);
    let info_version = package_info_field(package_info, "version").ok_or_else(|| {
        Error::msg(format!(
            "hpkg {} .PackageInfo has no version",
            path.display()
        ))
    })?;
    if info_version != expected_version {
        return Err(Error::msg(format!(
            "hpkg {} .PackageInfo version '{}', expected '{}'",
            path.display(),
            info_version,
            expected_version
        )));
    }

    let info_architecture =
        package_info_field(package_info, "architecture").ok_or_else(|| {
            Error::msg(format!(
                "hpkg {} .PackageInfo has no architecture",
                path.display()
            ))
        })?;
    if info_architecture != artifact.architecture {
        return Err(Error::msg(format!(
            "hpkg {} .PackageInfo architecture '{}', expected '{}'",
            path.display(),
            info_architecture,
            artifact.architecture
        )));
    }

    Ok(())
}

fn package_info_field<'a>(contents: &'a str, key: &str) -> Option<&'a str> {
    for line in contents.lines() {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix(key) else {
            continue;
        };
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let value = rest.trim();
        let value = if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            &value[1..value.len() - 1]
        } else {
            value
        };
        if !value.is_empty() {
            return Some(value);
        }
    }
    None
}
