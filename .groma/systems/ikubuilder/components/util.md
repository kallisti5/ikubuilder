---
type: C4 Component
title: Core utilities
status: stable
groma:
  id: util
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/util.rs
  technology: Rust, sha2
description: Shared filesystem, process, hashing, and environment helpers
---

Provides atomic file writes, SHA-256 hashing, recursive copy and removal helpers, filtered process environments, command execution with captured output, and timestamp formatting used by other core modules and the server.
