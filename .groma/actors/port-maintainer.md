---
type: C4 Actor
title: Port maintainer
status: stable
groma:
  id: port-maintainer
---

Developer or HaikuPorts porter who inspects recipe trees, resolves dependency plans, validates recipes and packaging policy, and builds packages locally on Haiku or a Unix host using the ikubuilder CLI.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [Port maintainer](port-maintainer.md "port-maintainer") | [crates/ikubuilder/src/commands.rs](../../crates/ikubuilder/src/commands.rs) | Runs local build commands | ikubuilder CLI |
