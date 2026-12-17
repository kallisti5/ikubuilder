---
type: C4 Component
title: Packaging policy
status: stable
groma:
  id: policy
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/policy.rs
  technology: Rust, readelf
description: Validates package metadata and adds implicit ELF runtime requirements
---

Checks package names, summaries, licenses, provides, and staged package directories, records or rejects violations in strict mode, and scans packaged ELF executables and shared objects to add the lib:libstdc++ requirement HaikuPorter expects when it is not declared or provided.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/policy.rs](../../../../crates/ikubuilder-core/src/policy.rs) | [crates/ikubuilder-core/src/package.rs](../../../../crates/ikubuilder-core/src/package.rs) | Validates package metadata and adds requires | Rust API |
| [crates/ikubuilder-core/src/policy.rs](../../../../crates/ikubuilder-core/src/policy.rs) | [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | Checks all packages of a port | Rust API |
| [crates/ikubuilder-core/src/policy.rs](../../../../crates/ikubuilder-core/src/policy.rs) | [crates/ikubuilder-core/src/config.rs](../../../../crates/ikubuilder-core/src/config.rs) | Validates ports tree configuration | Rust API |
| [crates/ikubuilder-core/src/policy.rs](../../../../crates/ikubuilder-core/src/policy.rs) | [Host operating system and tools](../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Scans ELF dependencies with readelf | readelf |
