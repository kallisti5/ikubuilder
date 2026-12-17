---
type: C4 Component
title: Architecture model
status: stable
groma:
  id: architecture
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/architecture.rs
  technology: Rust
description: Models HaikuPorts architectures, GNU triples, and per-port statuses
---

Defines known packaging architectures such as x86_64, x86_gcc2, and arm64, maps uname and triple values onto them, and parses ARCHITECTURES and SECONDARY_ARCHITECTURES attributes into per-architecture status values used by recipes and packages.
