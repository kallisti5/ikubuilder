---
type: C4 Component
title: Persistent state store
status: stable
groma:
  id: state
  parent: ikubuilder-buildmaster
  code:
    - scanner: rust
      file: crates/ikubuilder-buildmaster/src/state.rs
  technology: Rust, rusqlite (bundled SQLite), filesystem
description: Persists scheduler state in SQLite and stores logs and packages on disk
---

Owns the in-memory State snapshot and a SQLite-backed Store in WAL mode that writes only changed rows per transaction. It also manages append-only per-job log files, staged and published package artifact paths, package scans, and the data-directory layout.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-buildmaster/src/state.rs](../../../../../../crates/ikubuilder-buildmaster/src/state.rs) | [crates/ikubuilder-protocol/src/lib.rs](../../../../../../crates/ikubuilder-protocol/src/lib.rs) | Persists protocol records | serde |
| [crates/ikubuilder-buildmaster/src/state.rs](../../../../../../crates/ikubuilder-buildmaster/src/state.rs) | [crates/ikubuilder-core/src/dependency.rs](../../../../../../crates/ikubuilder-core/src/dependency.rs) | Derives package names from hpkg files | Rust API |
