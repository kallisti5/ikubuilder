---
type: C4 System
title: ikubuilder
status: stable
groma:
  id: ikubuilder
  technology: Rust workspace
description: Builds, packages, and distributes HaikuPorts recipes
---

ikubuilder is a clean-room Rust replacement for HaikuPorter with a long-running buildmaster. Recipes remain bash scripts evaluated into a typed model. The shared core library under the system supplies recipe parsing, repository scanning, dependency planning, source preparation, packaging, policy checks, and the build pipeline to three executables: the local CLI, the buildmaster server, and the pull-based builder agent. The buildmaster coordinates queues, persistent state, packages, and builders over an HTTP JSON protocol.
