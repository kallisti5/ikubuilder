---
type: C4 Component
title: Builder agent loop
status: stable
groma:
  id: agent
  parent: ikubuilder-builder
  code:
    - scanner: rust
      file: crates/ikubuilder-builder/src/agent.rs
  technology: Rust, ikubuilder-core, git, chroot
description: Registers, heartbeats, claims jobs, and executes builds as a pull-based worker
---

Runs the agent loop: register with the buildmaster, send periodic heartbeats and observe cancellation, claim one job at a time, sync the ports-tree revision and base or dependency packages, build the port in-process with ikubuilder-core, forward logs, upload resulting packages, and report completion with artifact metadata. Each agent process handles one job at a time.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | [crates/ikubuilder-builder/src/client.rs](../../../../../../crates/ikubuilder-builder/src/client.rs) | Sends API requests and logs | Rust API |
| [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | [crates/ikubuilder-core/src/build.rs](../../../../../../crates/ikubuilder-core/src/build.rs) | Builds claimed ports with core | Rust API |
| [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | [crates/ikubuilder-core/src/repository.rs](../../../../../../crates/ikubuilder-core/src/repository.rs) | Scans synced tree and resolves packages | Rust API |
| [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | [crates/ikubuilder-core/src/config.rs](../../../../../../crates/ikubuilder-core/src/config.rs) | Loads builder configuration | Rust API |
| [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | [crates/ikubuilder-core/src/platform.rs](../../../../../../crates/ikubuilder-core/src/platform.rs) | Detects host target architecture | Rust API |
| [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | [crates/ikubuilder-core/src/policy.rs](../../../../../../crates/ikubuilder-core/src/policy.rs) | Creates packaging policy checks | Rust API |
| [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | [crates/ikubuilder-protocol/src/lib.rs](../../../../../../crates/ikubuilder-protocol/src/lib.rs) | Formats builder and job messages | serde |
| [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | [Host operating system and tools](../../../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Syncs ports tree with git | git |
