---
type: C4 Component
title: Build pipeline
status: stable
groma:
  id: build
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/build.rs
  technology: Rust
description: Orchestrates source preparation, recipe phases, staging, and packaging
---

build_port runs the end-to-end pipeline for a parsed port: check policy, create work and staged install trees, fetch and patch sources, run PATCH, BUILD, INSTALL, and TEST phases (inside the Haiku chroot sandbox when enabled), create packages and dependency sidecars, and clean staged trees. It coordinates the shell runner, sandbox, source handling, packaging metadata, and policy checks.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/config.rs](../../../../crates/ikubuilder-core/src/config.rs) | Reads build options and tool paths | Rust API |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | Reads port state and work directories | Rust API |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | Reads phases, sources, and packages | Rust API |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | Runs recipe phases and scriptlets | bash |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/source.rs](../../../../crates/ikubuilder-core/src/source.rs) | Prepares and patches sources | Rust API |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/sandbox.rs](../../../../crates/ikubuilder-core/src/sandbox.rs) | Runs phases inside Haiku chroot | Rust API |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/package.rs](../../../../crates/ikubuilder-core/src/package.rs) | Creates packages and dependency info | Rust API |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/policy.rs](../../../../crates/ikubuilder-core/src/policy.rs) | Checks and augments package policy | Rust API |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [crates/ikubuilder-core/src/dependency.rs](../../../../crates/ikubuilder-core/src/dependency.rs) | Identifies source package sources | Rust API |
| [crates/ikubuilder-core/src/build.rs](../../../../crates/ikubuilder-core/src/build.rs) | [Host operating system and tools](../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Runs package and mimeset commands | package, mimeset |
