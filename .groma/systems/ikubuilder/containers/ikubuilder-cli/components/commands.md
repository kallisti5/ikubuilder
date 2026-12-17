---
type: C4 Component
title: CLI commands
status: stable
groma:
  id: commands
  parent: ikubuilder-cli
  code:
    - scanner: rust
      file: crates/ikubuilder/src/commands.rs
  technology: Rust, ikubuilder-core
description: Implements local ports-tree inspection, planning, validation, and build commands
---

Loads configuration and scans the ports tree into a shared context, resolves targets, invokes dependency planning, builds ports with the core pipeline and policy checks, and implements list, search, about, deps, lint, tree, get, clean, purge, and file or package to port lookups.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder/src/commands.rs](../../../../../../crates/ikubuilder/src/commands.rs) | [crates/ikubuilder-core/src/config.rs](../../../../../../crates/ikubuilder-core/src/config.rs) | Loads haikuports.conf | Rust API |
| [crates/ikubuilder/src/commands.rs](../../../../../../crates/ikubuilder/src/commands.rs) | [crates/ikubuilder-core/src/platform.rs](../../../../../../crates/ikubuilder-core/src/platform.rs) | Detects build platform | Rust API |
| [crates/ikubuilder/src/commands.rs](../../../../../../crates/ikubuilder/src/commands.rs) | [crates/ikubuilder-core/src/repository.rs](../../../../../../crates/ikubuilder-core/src/repository.rs) | Scans ports and resolves targets | Rust API |
| [crates/ikubuilder/src/commands.rs](../../../../../../crates/ikubuilder/src/commands.rs) | [crates/ikubuilder-core/src/build.rs](../../../../../../crates/ikubuilder-core/src/build.rs) | Builds ports with shared pipeline | Rust API |
| [crates/ikubuilder/src/commands.rs](../../../../../../crates/ikubuilder/src/commands.rs) | [crates/ikubuilder-core/src/policy.rs](../../../../../../crates/ikubuilder-core/src/policy.rs) | Checks and reports packaging policy | Rust API |
| [crates/ikubuilder/src/commands.rs](../../../../../../crates/ikubuilder/src/commands.rs) | [crates/ikubuilder-core/src/source.rs](../../../../../../crates/ikubuilder-core/src/source.rs) | Cleans downloaded source trees | Rust API |
| [crates/ikubuilder/src/commands.rs](../../../../../../crates/ikubuilder/src/commands.rs) | [Host operating system and tools](../../../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Clones and updates ports tree | git |
