---
type: C4 Component
title: CLI entry point
status: stable
groma:
  id: cli-entrypoint
  parent: ikubuilder-cli
  code:
    - scanner: rust
      file: crates/ikubuilder/src/main.rs
  technology: Rust, clap
description: Parses command-line arguments and dispatches to CLI commands
---

Defines the clap CLI with global config, tree, jobs, quiet, and strict flags and subcommands for build, list, search, about, deps, lint, tree, get, clean, purge, ports-for-files, and ports-for-packages, then dispatches to the matching command implementation and prints errors.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder/src/main.rs](../../../../../../crates/ikubuilder/src/main.rs) | [crates/ikubuilder/src/commands.rs](../../../../../../crates/ikubuilder/src/commands.rs) | Dispatches CLI subcommands | Rust calls |
