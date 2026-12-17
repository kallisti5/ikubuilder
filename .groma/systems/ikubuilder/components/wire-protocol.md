---
type: C4 Component
title: Build protocol
status: stable
groma:
  id: wire-protocol
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-protocol/src/lib.rs
  technology: Rust, serde, UUID
description: Defines JSON request and response types shared by buildmaster and builders
---

Contains the serde wire structs and enums for builder registration, heartbeats, job claims, job specs and states, log chunks, artifact metadata, completion reports, enqueue requests, and status snapshots exchanged between the buildmaster server and builder agents.
