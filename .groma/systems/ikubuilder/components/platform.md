---
type: C4 Component
title: Platform detection
status: stable
groma:
  id: platform
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/platform.rs
  technology: Rust
description: Detects Haiku, Unix, or buildmaster hosts and resolves platform paths
---

Builds a Platform describing host and target architectures, resolves finddir-style directories, computes cross-sysroot and cross-tool paths, and supplies platform implicit provides for dependency resolution, keeping OS-specific probing out of the planner.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/platform.rs](../../../../crates/ikubuilder-core/src/platform.rs) | [crates/ikubuilder-core/src/architecture.rs](../../../../crates/ikubuilder-core/src/architecture.rs) | Models host and target architectures | Rust API |
| [crates/ikubuilder-core/src/platform.rs](../../../../crates/ikubuilder-core/src/platform.rs) | [crates/ikubuilder-core/src/config.rs](../../../../crates/ikubuilder-core/src/config.rs) | Reads configured target architectures | Rust API |
| [crates/ikubuilder-core/src/platform.rs](../../../../crates/ikubuilder-core/src/platform.rs) | [Host operating system and tools](../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Resolves Haiku directories and machine info | finddir, uname, gcc |
