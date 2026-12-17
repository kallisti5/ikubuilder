---
type: C4 Component
title: Source preparation
status: stable
groma:
  id: source
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/source.rs
  technology: Rust, HTTP(S), git, tar/unzip/patch
description: Fetches, verifies, unpacks, and patches port source trees
---

Handles http(s), file, and git sources with streaming downloads and mirror fallback, validates SHA-256 checksums, detects archives by magic bytes, unpacks them with host tools, copies noarchive sources, and applies local patches with idempotent git or patch state and reset support.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/source.rs](../../../../crates/ikubuilder-core/src/source.rs) | [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | Reads source layout and work paths | Rust API |
| [crates/ikubuilder-core/src/source.rs](../../../../crates/ikubuilder-core/src/source.rs) | [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | Reads source specs and patch lists | Rust API |
| [crates/ikubuilder-core/src/source.rs](../../../../crates/ikubuilder-core/src/source.rs) | [Upstream source hosts](../../../externals/upstream-source-hosts.md "upstream-source-hosts") | Downloads archives and clones sources | HTTP(S), git, file |
| [crates/ikubuilder-core/src/source.rs](../../../../crates/ikubuilder-core/src/source.rs) | [Host operating system and tools](../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Unpacks archives and applies patches | tar, unzip, 7za, git, patch |
