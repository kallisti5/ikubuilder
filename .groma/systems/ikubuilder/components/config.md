---
type: C4 Component
title: Configuration loader
status: stable
groma:
  id: config
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/config.rs
  technology: Rust
description: Loads and validates haikuports.conf settings
---

Reads haikuports.conf from an explicit path or standard search locations, parses tree, package, and repository paths, packager identity, target and secondary architectures, mirror and network settings, cross-build options, and derives a standalone configuration for builder agents.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/config.rs](../../../../crates/ikubuilder-core/src/config.rs) | [crates/ikubuilder-core/src/architecture.rs](../../../../crates/ikubuilder-core/src/architecture.rs) | Parses target architectures | Rust API |
