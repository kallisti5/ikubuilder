---
type: C4 Component
title: Recipe model and parser
status: stable
groma:
  id: recipe
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/recipe.rs
    - scanner: rust
      file: crates/ikubuilder-core/src/recipe_parser.rs
  technology: Rust, bash
description: Evaluates bash recipes into the typed HaikuPorts recipe model
---

recipe.rs defines supported recipe attributes, inheritance rules, package keys, source specs, phases, and architecture validation. recipe_parser.rs copies a recipe, injects revision-variable updates, evaluates it with bash, and converts the printed environment into the typed Recipe model. This pair is the explicit shell-to-Rust boundary.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | [crates/ikubuilder-core/src/architecture.rs](../../../../crates/ikubuilder-core/src/architecture.rs) | Validates architecture lists | Rust API |
| [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | Evaluates bash recipes | bash |
| [crates/ikubuilder-core/src/recipe.rs](../../../../crates/ikubuilder-core/src/recipe.rs) | [crates/ikubuilder-core/src/version.rs](../../../../crates/ikubuilder-core/src/version.rs) | Compares indexed attribute values | Rust API |
