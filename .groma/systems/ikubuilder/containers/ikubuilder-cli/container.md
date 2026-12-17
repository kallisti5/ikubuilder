---
type: C4 Container
title: ikubuilder CLI
status: stable
groma:
  id: ikubuilder-cli
  parent: ikubuilder
  technology: Rust binary, clap
description: Local command-line tool for inspecting, validating, and building ports
---

The ikubuilder executable loads haikuports.conf, scans a ports tree, and runs local commands such as list, search, about, deps, lint, build, clean, and purge. It uses ikubuilder-core directly for recipe parsing, dependency planning, source handling, policy checks, and building; it does not run a network service.
