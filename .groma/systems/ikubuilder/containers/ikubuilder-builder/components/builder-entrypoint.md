---
type: C4 Component
title: Builder entry point
status: stable
groma:
  id: builder-entrypoint
  parent: ikubuilder-builder
  code:
    - scanner: rust
      file: crates/ikubuilder-builder/src/main.rs
      symbol: main
  technology: Rust, clap
description: Parses agent options and launches the builder loop
---

Defines clap options for server URL, builder name, token, ports tree, build and work directories, jobs, labels, poll interval, once mode, and the chroot toggle, then starts the agent with the resolved configuration.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-builder/src/main.rs](../../../../../../crates/ikubuilder-builder/src/main.rs) | [crates/ikubuilder-builder/src/agent.rs](../../../../../../crates/ikubuilder-builder/src/agent.rs) | Starts builder agent loop | Rust call |
