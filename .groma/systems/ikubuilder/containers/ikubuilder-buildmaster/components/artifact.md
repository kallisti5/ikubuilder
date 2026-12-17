---
type: C4 Component
title: Artifact validation
status: stable
groma:
  id: artifact
  parent: ikubuilder-buildmaster
  code:
    - scanner: rust
      file: crates/ikubuilder-buildmaster/src/artifact.rs
  technology: Rust, hpkg
description: Validates uploaded packages against expected package metadata
---

Inspects an uploaded hpkg file and checks its identity, architecture, version, and PackageInfo fields against the expected ArtifactSpec, returning errors before the package is published.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-buildmaster/src/artifact.rs](../../../../../../crates/ikubuilder-buildmaster/src/artifact.rs) | [crates/ikubuilder-protocol/src/lib.rs](../../../../../../crates/ikubuilder-protocol/src/lib.rs) | Checks expected artifact metadata | serde types |
