---
type: C4 Component
title: Version comparison
status: stable
groma:
  id: version
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/version.rs
  technology: Rust
description: Orders HaikuPorts versions and pre-release suffixes
---

Implements natural and dotted version comparison matching HaikuPorter semantics, including tilde pre-release ordering where prereleases sort before their release.
