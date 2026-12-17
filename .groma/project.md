---
type: Groma Project
title: ikubuilder
groma:
  profile: architecture
description: Clean-room Rust reimplementation of HaikuPorter and a server-based buildmaster
---

ikubuilder fetches, patches, builds, and packages HaikuPorts recipes while keeping recipes as bash scripts and on-disk package metadata compatible with HaikuPorter. The workspace provides a shared core library, a local command-line tool, a long-running buildmaster server that schedules and tracks work, and a pull-based builder agent that executes builds. The server and builders share HTTP wire types and both use the same core build pipeline.
