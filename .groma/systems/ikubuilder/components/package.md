---
type: C4 Component
title: Package model and metadata
status: stable
groma:
  id: package
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/package.rs
  technology: Rust
description: Represents packages and renders package and DependencyInfo metadata
---

Models general, development, debug-info, documentation, and source packages, derives package names and buildability, renders PackageInfo content, creates source packages, and reads and writes DependencyInfo sidecars.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/package.rs](../../../../crates/ikubuilder-core/src/package.rs) | [crates/ikubuilder-core/src/config.rs](../../../../crates/ikubuilder-core/src/config.rs) | Uses packager and vendor settings | Rust API |
| [crates/ikubuilder-core/src/package.rs](../../../../crates/ikubuilder-core/src/package.rs) | [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | Reads recipe keys and source specs | Rust API |
| [crates/ikubuilder-core/src/package.rs](../../../../crates/ikubuilder-core/src/package.rs) | [crates/ikubuilder-core/src/architecture.rs](../../../../crates/ikubuilder-core/src/architecture.rs) | Resolves package architecture and status | Rust API |
| [crates/ikubuilder-core/src/package.rs](../../../../crates/ikubuilder-core/src/package.rs) | [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | Adds scriptlet prerequirements | Rust API |
