---
type: C4 Component
title: Ports tree repository
status: stable
groma:
  id: repository
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/repository.rs
  technology: Rust, JSON recipe cache
description: Indexes a ports tree and answers queries, planning, and cache lookups
---

Repository::scan indexes category/port/recipe entries, lazily parses active versions with an on-disk recipe cache, searches ports, packages, and files, collects installed package records, resolves exact sandbox activation package sets, computes build plans, and lints recipes. It is the main ports-tree entry point shared by the CLI, buildmaster, and builder agent.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [crates/ikubuilder-core/src/config.rs](../../../../crates/ikubuilder-core/src/config.rs) | Reads tree and package locations | Rust API |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [crates/ikubuilder-core/src/platform.rs](../../../../crates/ikubuilder-core/src/platform.rs) | Resolves platform package directories | Rust API |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | Loads and parses ports | Rust API |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | Caches parsed recipes | Rust API |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [crates/ikubuilder-core/src/dependency.rs](../../../../crates/ikubuilder-core/src/dependency.rs) | Builds provides index and plans | Rust API |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [crates/ikubuilder-core/src/version.rs](../../../../crates/ikubuilder-core/src/version.rs) | Orders available port versions | Rust API |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | Requests scriptlet prerequisite packages | Rust API |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [crates/ikubuilder-core/src/architecture.rs](../../../../crates/ikubuilder-core/src/architecture.rs) | Types secondary architecture loads | Rust API |
| [crates/ikubuilder-core/src/repository.rs](../../../../crates/ikubuilder-core/src/repository.rs) | [HaikuPorts ports tree](../../../externals/haikuports-ports-tree.md "haikuports-ports-tree") | Indexes recipes and patch directories | filesystem |
