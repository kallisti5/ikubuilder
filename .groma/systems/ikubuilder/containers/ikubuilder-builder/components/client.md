---
type: C4 Component
title: Buildmaster HTTP client
status: stable
groma:
  id: client
  parent: ikubuilder-builder
  code:
    - scanner: rust
      file: crates/ikubuilder-builder/src/client.rs
  technology: Rust, ureq
description: Sends authenticated JSON and artifact requests to the buildmaster
---

Provides blocking HTTP helpers over ureq for GET, POST, and PUT JSON requests, streaming downloads with size limits and partial-file rename, and bearer-token authentication against the buildmaster API.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-builder/src/client.rs](../../../../../../crates/ikubuilder-builder/src/client.rs) | [crates/ikubuilder-buildmaster/src/api.rs](../../../../../../crates/ikubuilder-buildmaster/src/api.rs) | Calls buildmaster HTTP endpoints | HTTP JSON API |
