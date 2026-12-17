---
type: C4 Component
title: Dependency resolver
status: stable
groma:
  id: dependency
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/dependency.rs
  technology: Rust
description: Matches provides and computes dependency-ordered build plans
---

Parses versioned resolvable requirements, indexes package provides from recipes, DependencyInfo sidecars, and package metadata, and runs BuildGraph to resolve targets into an ordered build plan with missing dependency information. It reports cycles and the requirement details that caused them.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/dependency.rs](../../../../crates/ikubuilder-core/src/dependency.rs) | [crates/ikubuilder-core/src/package.rs](../../../../crates/ikubuilder-core/src/package.rs) | Reads package metadata and artifacts | Rust API |
| [crates/ikubuilder-core/src/dependency.rs](../../../../crates/ikubuilder-core/src/dependency.rs) | [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | Reads port packages and identities | Rust API |
| [crates/ikubuilder-core/src/dependency.rs](../../../../crates/ikubuilder-core/src/dependency.rs) | [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | Reads source specifications | Rust API |
| [crates/ikubuilder-core/src/dependency.rs](../../../../crates/ikubuilder-core/src/dependency.rs) | [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | Requests scriptlet prerequisites | Rust API |
| [crates/ikubuilder-core/src/dependency.rs](../../../../crates/ikubuilder-core/src/dependency.rs) | [crates/ikubuilder-core/src/version.rs](../../../../crates/ikubuilder-core/src/version.rs) | Compares required and provided versions | Rust API |
| [crates/ikubuilder-core/src/dependency.rs](../../../../crates/ikubuilder-core/src/dependency.rs) | [Host operating system and tools](../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Reads hpkg metadata with package tool | package |
