//! Machine architectures and per-architecture port status.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// All machine architectures understood by HaikuPorts.
pub const KNOWN_ARCHITECTURES: &[&str] = &[
    "arm", "arm64", "m68k", "ppc", "ppc64", "riscv64", "sparc", "x86", "x86_64", "x86_gcc2",
];

/// A packaging architecture.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Arch(String);

impl Arch {
    pub const ANY: &'static str = "any";
    pub const SOURCE: &'static str = "source";

    pub fn new(value: impl Into<String>) -> Self {
        Arch(value.into().to_ascii_lowercase())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_known(&self) -> bool {
        KNOWN_ARCHITECTURES.contains(&self.0.as_str())
    }

    pub fn is_any(&self) -> bool {
        self.0 == Self::ANY
    }

    pub fn is_source(&self) -> bool {
        self.0 == Self::SOURCE
    }

    /// The GNU machine triple used when building for this architecture.
    pub fn triple(&self) -> Option<&'static str> {
        Some(match self.0.as_str() {
            "arm" => "arm-unknown-haiku",
            "arm64" => "aarch64-unknown-haiku",
            "m68k" => "m68k-unknown-haiku",
            "ppc" => "powerpc-apple-haiku",
            "ppc64" => "powerpc64-unknown-haiku",
            "riscv64" => "riscv64-unknown-haiku",
            "sparc" => "sparc64-unknown-haiku",
            "x86" | "x86_gcc2" => "i586-pc-haiku",
            "x86_64" => "x86_64-unknown-haiku",
            _ => return None,
        })
    }

    /// Map a value reported by `uname -m` or `gcc -dumpmachine` onto a known
    /// packaging architecture.
    pub fn find_match(value: &str) -> Option<Self> {
        let value = value.to_ascii_lowercase();
        let value = value.split('-').next().unwrap_or(&value);
        let mapped = match value {
            "sparc64" => "sparc",
            "aarch64" => "arm64",
            "i386" | "i486" | "i586" | "i686" => "x86",
            other => other,
        };
        let arch = Arch::new(mapped);
        if arch.is_known() {
            Some(arch)
        } else {
            None
        }
    }

    /// Build a "triple as name" (`x86_64_unknown_haiku`) for scriptlets.
    pub fn triple_as_name(&self) -> Option<String> {
        self.triple().map(|t| t.replace('-', "_"))
    }
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for Arch {
    fn from(value: &str) -> Self {
        Arch::new(value)
    }
}

impl From<String> for Arch {
    fn from(value: String) -> Self {
        Arch::new(value)
    }
}

/// The status of a port on one architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Stable,
    Untested,
    Broken,
    Unsupported,
    Source,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Stable => "stable",
            Status::Untested => "untested",
            Status::Broken => "broken",
            Status::Unsupported => "unsupported",
            Status::Source => "source",
        }
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The parsed `ARCHITECTURES`/`SECONDARY_ARCHITECTURES` attribute.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Architectures(pub BTreeMap<String, Status>);

impl Architectures {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, arch: impl Into<String>, status: Status) -> Option<Status> {
        self.0.insert(arch.into().to_ascii_lowercase(), status)
    }

    pub fn get(&self, arch: &str) -> Option<Status> {
        self.0.get(&arch.to_ascii_lowercase()).copied()
    }

    pub fn contains(&self, arch: &str) -> bool {
        self.0.contains_key(&arch.to_ascii_lowercase())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn is_any(&self) -> bool {
        self.contains(Arch::ANY)
    }

    pub fn is_source(&self) -> bool {
        self.contains(Arch::SOURCE)
    }

    /// Status for the given concrete architecture. `any` takes precedence.
    pub fn status_for(&self, arch: &str) -> Status {
        if let Some(status) = self.get(Arch::ANY) {
            return status;
        }
        if self.is_source() {
            return Status::Stable;
        }
        self.get(arch).unwrap_or(Status::Unsupported)
    }

    /// Status for a secondary architecture build.
    pub fn secondary_status_for(&self, arch: &str, secondary: &str) -> Status {
        if self.is_any() {
            return self.status_for(arch);
        }
        self.get(secondary).unwrap_or(Status::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triples_match_haikuports() {
        assert_eq!(Arch::new("x86_64").triple(), Some("x86_64-unknown-haiku"));
        assert_eq!(Arch::new("x86_gcc2").triple(), Some("i586-pc-haiku"));
        assert_eq!(Arch::new("arm64").triple(), Some("aarch64-unknown-haiku"));
    }

    #[test]
    fn find_match_handles_uname_values() {
        assert_eq!(Arch::find_match("x86_64"), Some(Arch::new("x86_64")));
        assert_eq!(Arch::find_match("aarch64"), Some(Arch::new("arm64")));
        assert_eq!(Arch::find_match("i686"), Some(Arch::new("x86")));
        assert_eq!(Arch::find_match("sparc64"), Some(Arch::new("sparc")));
    }
}
