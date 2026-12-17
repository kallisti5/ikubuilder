---
type: C4 Component
title: Build scheduler
status: stable
groma:
  id: scheduler
  parent: ikubuilder-buildmaster
  code:
    - scanner: rust
      file: crates/ikubuilder-buildmaster/src/scheduler.rs
  technology: Rust, git diff-tree
description: Turns build plans into jobs and drives their dependency-aware lifecycle
---

Computes changed-port targets from git diffs, applies plans as blocked or ready jobs, promotes jobs as packages become available, assigns ready jobs by architecture to claiming builders, enforces leases and attempt requeues, propagates failures to dependents, validates uploaded artifacts before publishing them, and updates run and status summaries.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-buildmaster/src/scheduler.rs](../../../../../../crates/ikubuilder-buildmaster/src/scheduler.rs) | [crates/ikubuilder-buildmaster/src/state.rs](../../../../../../crates/ikubuilder-buildmaster/src/state.rs) | Persists jobs, builders, and packages | Store API |
| [crates/ikubuilder-buildmaster/src/scheduler.rs](../../../../../../crates/ikubuilder-buildmaster/src/scheduler.rs) | [crates/ikubuilder-core/src/repository.rs](../../../../../../crates/ikubuilder-core/src/repository.rs) | Reads changed ports and plans targets | Rust API |
| [crates/ikubuilder-buildmaster/src/scheduler.rs](../../../../../../crates/ikubuilder-buildmaster/src/scheduler.rs) | [crates/ikubuilder-buildmaster/src/artifact.rs](../../../../../../crates/ikubuilder-buildmaster/src/artifact.rs) | Validates staged artifacts | Rust API |
| [crates/ikubuilder-buildmaster/src/scheduler.rs](../../../../../../crates/ikubuilder-buildmaster/src/scheduler.rs) | [crates/ikubuilder-protocol/src/lib.rs](../../../../../../crates/ikubuilder-protocol/src/lib.rs) | Builds job specs and states | serde |
| [crates/ikubuilder-buildmaster/src/scheduler.rs](../../../../../../crates/ikubuilder-buildmaster/src/scheduler.rs) | [Host operating system and tools](../../../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Reads tree revisions with git | git |
