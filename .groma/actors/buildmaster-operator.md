---
type: C4 Actor
title: Buildmaster operator
status: stable
groma:
  id: buildmaster-operator
---

Person who runs the buildmaster server and its builder fleet, enqueues port, changed, or full builds through the dashboard or HTTP API, and monitors builder health, jobs, logs, and status.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [Buildmaster operator](buildmaster-operator.md "buildmaster-operator") | [crates/ikubuilder-buildmaster/src/api.rs](../../crates/ikubuilder-buildmaster/src/api.rs) | Enqueues builds and monitors status | Dashboard and HTTP API |
