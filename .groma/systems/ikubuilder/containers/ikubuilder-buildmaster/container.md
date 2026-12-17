---
type: C4 Container
title: Buildmaster server
status: stable
groma:
  id: ikubuilder-buildmaster
  parent: ikubuilder
  technology: Rust, tokio, axum, SQLite (rusqlite)
description: Long-running coordinator for build jobs, builders, state, and packages
---

The ikubuilder-buildmaster server owns a ports tree snapshot, persistent scheduler state, package store, and builder registry. It exposes an HTTP JSON API and read-only dashboard for operators and builders, schedules dependency-aware jobs, validates uploaded packages, persists state in SQLite, and serves packages and base system package sets to builders. Builders pull work from the server; the server never connects to them.
