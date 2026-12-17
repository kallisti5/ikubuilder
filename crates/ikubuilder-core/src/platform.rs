//! Build platform detection and platform-specific directory resolution.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::architecture::{Arch, KNOWN_ARCHITECTURES};
use crate::config::Config;
use crate::error::{Context, Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformKind {
    Haiku,
    Unix,
    BuildMaster,
}

/// The machine ikubuilder is running on and the machine it builds for.
#[derive(Debug, Clone)]
pub struct Platform {
    pub kind: PlatformKind,
    /// Architecture of the build machine.
    pub architecture: Arch,
    /// GNU machine triple of the build machine.
    pub machine_triple: String,
    /// Architecture packages are built for.
    pub target_architecture: Arch,
    pub secondary_target_architectures: Vec<Arch>,
    pub system_packages_directory: Option<PathBuf>,
}

impl Platform {
    /// Detect the platform. `buildmaster` selects the server-side platform,
    /// which cannot build locally and therefore has no implicit provides.
    pub fn detect(config: &Config, buildmaster: bool) -> Result<Self> {
        let kind = if buildmaster {
            PlatformKind::BuildMaster
        } else if cfg!(target_os = "haiku") {
            PlatformKind::Haiku
        } else {
            PlatformKind::Unix
        };

        let architecture = detect_architecture();
        let machine_triple = detect_machine_triple(&architecture);
        let target_architecture = config
            .target_architecture
            .clone()
            .unwrap_or_else(|| architecture.clone());

        Ok(Platform {
            kind,
            architecture,
            machine_triple,
            target_architecture,
            secondary_target_architectures: config.secondary_target_architectures.clone(),
            system_packages_directory: None,
        })
    }

    pub fn with_system_packages_directory(mut self, directory: Option<PathBuf>) -> Self {
        self.system_packages_directory = directory;
        self
    }

    /// Detect local platform information without a configuration file. This is
    /// used by the standalone builder agent.
    pub fn detect_local() -> Self {
        let kind = if cfg!(target_os = "haiku") {
            PlatformKind::Haiku
        } else {
            PlatformKind::Unix
        };
        let architecture = detect_architecture();
        let machine_triple = detect_machine_triple(&architecture);
        Platform {
            kind,
            target_architecture: architecture.clone(),
            architecture,
            machine_triple,
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        }
    }

    pub fn is_haiku(&self) -> bool {
        self.kind == PlatformKind::Haiku
    }

    pub fn is_buildmaster(&self) -> bool {
        self.kind == PlatformKind::BuildMaster
    }

    pub fn uses_chroot(&self) -> bool {
        self.kind == PlatformKind::Haiku
    }

    pub fn triple_for_target(&self) -> Option<&'static str> {
        self.target_architecture.triple()
    }

    /// Resolve a `finddir`-style constant.
    pub fn find_directory(&self, which: &str) -> Result<PathBuf> {
        // A buildmaster-supplied package set overrides the host's package
        // directory on every platform, including Haiku builders that sync a
        // pinned set from the server.
        if which == "B_SYSTEM_PACKAGES_DIRECTORY" {
            if let Some(directory) = &self.system_packages_directory {
                return Ok(directory.clone());
            }
        }

        if self.kind == PlatformKind::Haiku {
            let output = crate::util::run_capture(Command::new("/bin/finddir").arg(which))
                .with_context(|| format!("finddir {}", which))?;
            return Ok(PathBuf::from(output.stdout.trim()));
        }

        Ok(match which {
            "B_PACKAGE_LINKS_DIRECTORY" => PathBuf::from("/packages"),
            "B_SYSTEM_DIRECTORY" => PathBuf::from("/boot/system"),
            "B_SYSTEM_PACKAGES_DIRECTORY" => PathBuf::from("/boot/system/packages"),
            other => return Err(Error::Unsupported(format!("finddir {}", other))),
        })
    }

    /// The cross-sysroot for a work directory.
    pub fn cross_sysroot_dir(&self, work_dir: &Path) -> PathBuf {
        work_dir
            .join("boot/cross-sysroot")
            .join(self.target_architecture.as_str())
    }

    /// Base prefix for cross-tools packages (`binutils_cross`, `gcc_cross`).
    pub fn cross_tools_base_prefix(&self, output_dir: &Path) -> PathBuf {
        output_dir.join("cross_tools")
    }

    pub fn cross_tools_bin_paths(&self, output_dir: &Path) -> Vec<PathBuf> {
        vec![
            self.cross_tools_base_prefix(output_dir)
                .join("boot/cross-tools/bin"),
            self.cross_tools_base_prefix(output_dir)
                .join("boot/system/bin"),
        ]
    }

    /// Provides that are always available on the build host / target.
    pub fn implicit_provides(&self, for_build_host: bool) -> BTreeSet<String> {
        if self.kind == PlatformKind::BuildMaster {
            // The buildmaster itself does not build, but it must be able to
            // resolve the tools that come from the system package set and the
            // scriptlet prerequirements.
            let mut set: BTreeSet<String> = [
                "haiku",
                "haiku_devel",
                "coreutils",
                "diffutils",
                "cmd:bash",
                "cmd:find",
                "cmd:grep",
                "cmd:sed",
                "cmd:xres",
                "cmd:objcopy",
                "cmd:readelf",
                "cmd:strip",
            ]
            .into_iter()
            .map(ToString::to_string)
            .collect();
            if let Some(triple) = self.target_architecture.triple_as_name() {
                for tool in ["objcopy", "readelf", "strip"] {
                    set.insert(format!("cmd:{}_{}", triple, tool));
                }
            }
            for secondary in &self.secondary_target_architectures {
                let secondary = secondary.as_str();
                set.insert(format!("haiku_{}", secondary));
                set.insert(format!("haiku_{}_devel", secondary));
            }
            return set;
        }

        if self.kind != PlatformKind::Unix {
            return BTreeSet::new();
        }

        let target = self.target_architecture.as_str();
        let triple_name = self
            .target_architecture
            .triple_as_name()
            .unwrap_or_default();

        let mut set: BTreeSet<String> = ["haiku", "haiku_devel", "coreutils", "diffutils"]
            .into_iter()
            .map(ToString::to_string)
            .collect();

        if for_build_host {
            for item in [
                "cmd:aclocal",
                "cmd:autoconf",
                "cmd:autoheader",
                "cmd:automake",
                "cmd:autoreconf",
                "cmd:awk",
                "cmd:bash",
                "cmd:cat",
                "cmd:cmake",
                "cmd:cmp",
                "cmd:find",
                "cmd:flex",
                "cmd:gcc",
                "cmd:git",
                "cmd:grep",
                "cmd:gunzip",
                "cmd:ld",
                "cmd:libtool",
                "cmd:libtoolize",
                "cmd:login",
                "cmd:m4",
                "cmd:make",
                "cmd:makeinfo",
                "cmd:nm",
                "cmd:objcopy",
                "cmd:passwd",
                "cmd:perl",
                "cmd:python3",
                "cmd:ranlib",
                "cmd:readelf",
                "cmd:sed",
                "cmd:strip",
                "cmd:tar",
                "cmd:which",
                "cmd:xargs",
                "cmd:xres",
                "cmd:zcat",
            ] {
                set.insert(item.to_string());
            }
            for tool in ["objcopy", "readelf", "strip"] {
                set.insert(format!("cmd:{}_{}", triple_name, tool));
            }
            set.insert(format!("binutils_cross_{}", target));
            set.insert(format!("gcc_cross_{}", target));
        } else {
            for item in [
                "cmd:awk",
                "cmd:cat",
                "cmd:cmp",
                "cmd:gunzip",
                "cmd:less",
                "cmd:login",
                "cmd:passwd",
                "cmd:bash",
                "cmd:zcat",
            ] {
                set.insert(item.to_string());
            }
        }

        for secondary in &self.secondary_target_architectures {
            let secondary = secondary.as_str();
            if for_build_host {
                set.insert(format!("haiku_{}", secondary));
                set.insert(format!("haiku_{}_devel", secondary));
                set.insert(format!("binutils_cross_{}", secondary));
                set.insert(format!("gcc_cross_{}", secondary));
            } else {
                set.insert(format!("haiku_{}", secondary));
                set.insert(format!("haiku_{}_devel", secondary));
            }
        }

        set
    }
}

fn detect_architecture() -> Arch {
    let uname = Command::new("uname")
        .arg("-m")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|value| !value.is_empty());

    if let Some(value) = uname {
        // Haiku reports "BePC" for 32-bit x86.
        if value.eq_ignore_ascii_case("bepc") {
            return Arch::new("x86");
        }
        if let Some(arch) = Arch::find_match(&value) {
            return arch;
        }
    }

    let fallback = match std::env::consts::ARCH {
        "x86" => "x86",
        "x86_64" => "x86_64",
        "aarch64" => "arm64",
        "arm" => "arm",
        "riscv64" => "riscv64",
        "powerpc" => "ppc",
        "powerpc64" => "ppc64",
        "m68k" => "m68k",
        other => other,
    };
    Arch::new(fallback)
}

fn detect_machine_triple(architecture: &Arch) -> String {
    if let Ok(output) = Command::new("gcc").arg("-dumpmachine").output() {
        if output.status.success() {
            let triple = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !triple.is_empty() {
                return triple;
            }
        }
    }
    architecture
        .triple()
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{}-unknown-haiku", architecture))
}

/// List of architectures that can be used as targets.
pub fn known_architectures() -> &'static [&'static str] {
    KNOWN_ARCHITECTURES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_packages_directory_overrides_host_finddir_on_haiku() {
        let synced = PathBuf::from("/boot/home/builder-work/system-packages/x86_64");
        let platform = Platform {
            kind: PlatformKind::Haiku,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-haiku".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: Some(synced.clone()),
        };

        assert_eq!(
            platform
                .find_directory("B_SYSTEM_PACKAGES_DIRECTORY")
                .unwrap(),
            synced
        );
    }

    #[test]
    fn unix_platform_defaults_to_boot_system_packages() {
        let platform = Platform {
            kind: PlatformKind::Unix,
            architecture: Arch::new("x86_64"),
            machine_triple: "x86_64-unknown-linux-gnu".to_string(),
            target_architecture: Arch::new("x86_64"),
            secondary_target_architectures: Vec::new(),
            system_packages_directory: None,
        };

        assert_eq!(
            platform
                .find_directory("B_SYSTEM_PACKAGES_DIRECTORY")
                .unwrap(),
            PathBuf::from("/boot/system/packages")
        );
    }
}
