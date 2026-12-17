---
type: C4 Component
title: Port model
status: stable
groma:
  id: port
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/port.rs
  technology: Rust
description: Represents one recipe version and its work, source, and package state
---

Combines a recipe path, version, architecture context, work, download, and patch directories, and parsed packages into a Port. It builds recipe shell variables, invokes recipe parsing, derives target-architecture buildability and package lists, manages idempotent step flags, and prepares or cleans work directories.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | [crates/ikubuilder-core/src/config.rs](../../../../crates/ikubuilder-core/src/config.rs) | Reads paths and build settings | Rust API |
| [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | [crates/ikubuilder-core/src/platform.rs](../../../../crates/ikubuilder-core/src/platform.rs) | Uses host and target platform | Rust API |
| [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | Parses recipe into typed model | Rust API |
| [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | [crates/ikubuilder-core/src/package.rs](../../../../crates/ikubuilder-core/src/package.rs) | Builds package list from recipe keys | Rust API |
| [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | [crates/ikubuilder-core/src/architecture.rs](../../../../crates/ikubuilder-core/src/architecture.rs) | Checks architecture status and targets | Rust API |
| [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | [crates/ikubuilder-core/src/util.rs](../../../../crates/ikubuilder-core/src/util.rs) | Writes flags and cleans work directories | Rust API |
