---
type: C4 Component
title: Core errors and library root
status: stable
groma:
  id: error
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/error.rs
    - scanner: rust
      file: crates/ikubuilder-core/src/lib.rs
  technology: Rust, thiserror
description: Shared error model and module root for ikubuilder-core
---

Defines the single Error enum and Result alias with context helpers used across the core library, while lib.rs declares the core modules and re-exports Error, Result, and the supported recipe format version.
