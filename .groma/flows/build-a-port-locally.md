---
type: Groma Flow
title: Build a port locally
groma:
  id: build-a-port-locally
---

A port maintainer uses the CLI to scan a HaikuPorts checkout, resolve dependency order, and build a port through the shared core pipeline: source preparation, a Haiku chroot sandbox when available, recipe phase execution, and package creation.

## Steps

| From | To | Action |
| --- | --- | --- |
| [Port maintainer](../actors/port-maintainer.md "port-maintainer") | [CLI commands](../systems/ikubuilder/containers/ikubuilder-cli/components/commands.md "commands") | Start a local build command |
| [CLI commands](../systems/ikubuilder/containers/ikubuilder-cli/components/commands.md "commands") | [Ports tree repository](../systems/ikubuilder/components/repository.md "repository") | Scan ports tree and resolve target |
| [Ports tree repository](../systems/ikubuilder/components/repository.md "repository") | [Dependency resolver](../systems/ikubuilder/components/dependency.md "dependency") | Compute dependency build plan |
| [CLI commands](../systems/ikubuilder/containers/ikubuilder-cli/components/commands.md "commands") | [Build pipeline](../systems/ikubuilder/components/build.md "build") | Build the requested port |
| [Build pipeline](../systems/ikubuilder/components/build.md "build") | [Packaging policy](../systems/ikubuilder/components/policy.md "policy") | Validate package policy |
| [Build pipeline](../systems/ikubuilder/components/build.md "build") | [Source preparation](../systems/ikubuilder/components/source.md "source") | Prepare source archives |
| [Source preparation](../systems/ikubuilder/components/source.md "source") | [Upstream source hosts](../externals/upstream-source-hosts.md "upstream-source-hosts") | Download and clone sources |
| [Source preparation](../systems/ikubuilder/components/source.md "source") | [Host operating system and tools](../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Unpack archives and apply local patches |
| [Build pipeline](../systems/ikubuilder/components/build.md "build") | [Shell script runtime](../systems/ikubuilder/components/shell.md "shell") | Run the PATCH recipe phase |
| [Build pipeline](../systems/ikubuilder/components/build.md "build") | [Haiku chroot sandbox](../systems/ikubuilder/components/haiku-sandbox.md "haiku-sandbox") | Create the chroot sandbox |
| [Haiku chroot sandbox](../systems/ikubuilder/components/haiku-sandbox.md "haiku-sandbox") | [Host operating system and tools](../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Mount packagefs and filtered devices |
| [Haiku chroot sandbox](../systems/ikubuilder/components/haiku-sandbox.md "haiku-sandbox") | [Shell script runtime](../systems/ikubuilder/components/shell.md "shell") | Run BUILD, INSTALL, and TEST phases |
| [Build pipeline](../systems/ikubuilder/components/build.md "build") | [Package model and metadata](../systems/ikubuilder/components/package.md "package") | Create packages and dependency info |
