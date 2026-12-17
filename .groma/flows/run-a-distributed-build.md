---
type: Groma Flow
title: Run a distributed build
groma:
  id: run-a-distributed-build
---

A buildmaster operator enqueues work through the HTTP API. The server resolves targets and dependency-ordered jobs, persists them, and a pull-based builder agent claims a job, executes the shared build pipeline, uploads packages, and reports completion so the server can publish artifacts and promote dependent jobs.

## Steps

| From | To | Action |
| --- | --- | --- |
| [Buildmaster operator](../actors/buildmaster-operator.md "buildmaster-operator") | [HTTP API and dashboard](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/api.md "api") | Enqueue a build request |
| [HTTP API and dashboard](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/api.md "api") | [Ports tree repository](../systems/ikubuilder/components/repository.md "repository") | Resolve targets and build plan |
| [HTTP API and dashboard](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/api.md "api") | [Build scheduler](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/scheduler.md "scheduler") | Create dependency-aware jobs |
| [Build scheduler](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/scheduler.md "scheduler") | [Persistent state store](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/state.md "state") | Persist jobs and run status |
| [Builder agent loop](../systems/ikubuilder/containers/ikubuilder-builder/components/agent.md "agent") | [Buildmaster HTTP client](../systems/ikubuilder/containers/ikubuilder-builder/components/client.md "client") | Request work and send results |
| [Buildmaster HTTP client](../systems/ikubuilder/containers/ikubuilder-builder/components/client.md "client") | [HTTP API and dashboard](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/api.md "api") | Register, heartbeat, and claim job |
| [HTTP API and dashboard](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/api.md "api") | [Build scheduler](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/scheduler.md "scheduler") | Assign a ready job |
| [Build scheduler](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/scheduler.md "scheduler") | [Persistent state store](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/state.md "state") | Record assignment and lease |
| [Builder agent loop](../systems/ikubuilder/containers/ikubuilder-builder/components/agent.md "agent") | [Build pipeline](../systems/ikubuilder/components/build.md "build") | Execute shared build pipeline |
| [Build pipeline](../systems/ikubuilder/components/build.md "build") | [Package model and metadata](../systems/ikubuilder/components/package.md "package") | Create package artifacts |
| [Builder agent loop](../systems/ikubuilder/containers/ikubuilder-builder/components/agent.md "agent") | [Buildmaster HTTP client](../systems/ikubuilder/containers/ikubuilder-builder/components/client.md "client") | Upload artifacts and completion |
| [Buildmaster HTTP client](../systems/ikubuilder/containers/ikubuilder-builder/components/client.md "client") | [HTTP API and dashboard](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/api.md "api") | Upload packages and report completion |
| [HTTP API and dashboard](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/api.md "api") | [Artifact validation](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/artifact.md "artifact") | Validate uploaded packages |
| [HTTP API and dashboard](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/api.md "api") | [Build scheduler](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/scheduler.md "scheduler") | Complete job and update dependents |
| [Build scheduler](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/scheduler.md "scheduler") | [Persistent state store](../systems/ikubuilder/containers/ikubuilder-buildmaster/components/state.md "state") | Publish packages and persist results |
