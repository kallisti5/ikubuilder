---
type: C4 Container
title: Builder agent
status: stable
groma:
  id: ikubuilder-builder
  parent: ikubuilder
  technology: Rust binary, ureq HTTP client
description: Pull-based worker that claims and executes build jobs
---

The ikubuilder-builder agent registers with a buildmaster, heartbeats, claims one job at a time, syncs the requested ports-tree revision and dependency packages, and builds the port in-process with ikubuilder-core. It runs BUILD, INSTALL, and TEST phases in the Haiku chroot sandbox when available, streams logs, uploads packages, and reports completion.
