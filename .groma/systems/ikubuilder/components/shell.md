---
type: C4 Component
title: Shell script runtime
status: stable
groma:
  id: shell
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/shell.rs
    - scanner: rust
      file: crates/ikubuilder-core/src/scriptlets.rs
  technology: Rust, bash, embedded shell scriptlets
description: Evaluates recipes and recipe phases through embedded bash scriptlets
---

Builds shell environments and variable assignments, runs bash for recipe and config evaluation and streaming phase actions, and embeds shared shell helpers plus recipe-action scriptlets from scriptlets/*.sh. It is the only path that executes recipe bash code.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | [crates/ikubuilder-core/src/util.rs](../../../../crates/ikubuilder-core/src/util.rs) | Builds filtered environments and runs commands | Rust API |
| [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | [Host operating system and tools](../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Executes bash scripts and actions | bash |
| [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | Formats recipe phase names | Rust API |
