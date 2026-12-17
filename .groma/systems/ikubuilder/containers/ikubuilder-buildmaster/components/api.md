---
type: C4 Component
title: HTTP API and dashboard
status: stable
groma:
  id: api
  parent: ikubuilder-buildmaster
  code:
    - scanner: rust
      file: crates/ikubuilder-buildmaster/src/api.rs
  technology: Rust, axum, HTTP JSON, embedded HTML dashboard
description: Exposes buildmaster endpoints, authentication, dashboard HTML, and artifact uploads
---

Defines axum routes for status, builders, job claims, heartbeats, logs, completion, package and system-package downloads, enqueue, and the embedded read-only dashboard. It authorizes requests with the optional shared token, validates uploads through artifact validation, and delegates state changes to the scheduler.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-buildmaster/src/api.rs](../../../../../../crates/ikubuilder-buildmaster/src/api.rs) | [crates/ikubuilder-buildmaster/src/scheduler.rs](../../../../../../crates/ikubuilder-buildmaster/src/scheduler.rs) | Delegates job and builder operations | Rust API |
| [crates/ikubuilder-buildmaster/src/api.rs](../../../../../../crates/ikubuilder-buildmaster/src/api.rs) | [crates/ikubuilder-buildmaster/src/state.rs](../../../../../../crates/ikubuilder-buildmaster/src/state.rs) | Reads logs and stages uploads | Store API |
| [crates/ikubuilder-buildmaster/src/api.rs](../../../../../../crates/ikubuilder-buildmaster/src/api.rs) | [crates/ikubuilder-buildmaster/src/artifact.rs](../../../../../../crates/ikubuilder-buildmaster/src/artifact.rs) | Validates uploaded packages | Rust API |
| [crates/ikubuilder-buildmaster/src/api.rs](../../../../../../crates/ikubuilder-buildmaster/src/api.rs) | [crates/ikubuilder-core/src/repository.rs](../../../../../../crates/ikubuilder-core/src/repository.rs) | Resolves enqueue targets and status | Rust API |
| [crates/ikubuilder-buildmaster/src/api.rs](../../../../../../crates/ikubuilder-buildmaster/src/api.rs) | [crates/ikubuilder-protocol/src/lib.rs](../../../../../../crates/ikubuilder-protocol/src/lib.rs) | Exchanges API payloads | serde, JSON |
