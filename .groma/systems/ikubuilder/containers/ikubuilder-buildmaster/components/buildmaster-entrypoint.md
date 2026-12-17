---
type: C4 Component
title: Server entry point
status: stable
groma:
  id: buildmaster-entrypoint
  parent: ikubuilder-buildmaster
  code:
    - scanner: rust
      file: crates/ikubuilder-buildmaster/src/main.rs
  technology: Rust, tokio, clap
description: Starts the buildmaster, loads configuration and state, and serves HTTP
---

Parses server options for data directory, bind address, token, system packages, heartbeat timeout, and attempts, opens the SQLite store, scans the ports tree, reconciles available packages, optionally enqueues all ports, starts the lease-expiry ticker, and serves the axum router with graceful shutdown.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-buildmaster/src/main.rs](../../../../../../crates/ikubuilder-buildmaster/src/main.rs) | [crates/ikubuilder-buildmaster/src/api.rs](../../../../../../crates/ikubuilder-buildmaster/src/api.rs) | Starts HTTP router and lease ticker | axum, tokio |
| [crates/ikubuilder-buildmaster/src/main.rs](../../../../../../crates/ikubuilder-buildmaster/src/main.rs) | [crates/ikubuilder-buildmaster/src/state.rs](../../../../../../crates/ikubuilder-buildmaster/src/state.rs) | Opens persistent store | Store API |
| [crates/ikubuilder-buildmaster/src/main.rs](../../../../../../crates/ikubuilder-buildmaster/src/main.rs) | [crates/ikubuilder-buildmaster/src/scheduler.rs](../../../../../../crates/ikubuilder-buildmaster/src/scheduler.rs) | Enqueues all ports at startup | Rust API |
| [crates/ikubuilder-buildmaster/src/main.rs](../../../../../../crates/ikubuilder-buildmaster/src/main.rs) | [crates/ikubuilder-core/src/repository.rs](../../../../../../crates/ikubuilder-core/src/repository.rs) | Scans ports tree on startup | Rust API |
