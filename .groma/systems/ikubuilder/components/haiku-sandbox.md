---
type: C4 Component
title: Haiku chroot sandbox
status: stable
groma:
  id: haiku-sandbox
  parent: ikubuilder
  code:
    - scanner: rust
      file: crates/ikubuilder-core/src/sandbox.rs
    - scanner: rust
      file: crates/ikubuilder-core/src/jail.rs
  technology: Rust, chroot, packagefs, bindfs, libc
description: Runs recipe phases in a packagefs chroot with activated packages
---

Creates a work-directory chroot, mounts packagefs and a filtered /dev, links the resolved system and dependency package set, rewrites package prefixes into package .self locations, runs phase commands after chroot, and cleans up mounts. It detects bindfs include/exclude support and enters a RenkuOS team jail when available. Embedded setup_chroot.sh and cleanup_chroot.sh scriptlets perform the mount setup.

## Relationships

| Source | Target | Description | Technology |
| --- | --- | --- | --- |
| [crates/ikubuilder-core/src/jail.rs](../../../../crates/ikubuilder-core/src/jail.rs) | [Host operating system and tools](../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Enters RenkuOS team jail | libroot team jail |
| [crates/ikubuilder-core/src/sandbox.rs](../../../../crates/ikubuilder-core/src/sandbox.rs) | [crates/ikubuilder-core/src/shell.rs](../../../../crates/ikubuilder-core/src/shell.rs) | Runs chroot scriptlets and phases | bash |
| [crates/ikubuilder-core/src/sandbox.rs](../../../../crates/ikubuilder-core/src/sandbox.rs) | [crates/ikubuilder-core/src/port.rs](../../../../crates/ikubuilder-core/src/port.rs) | Reads port work directory and package name | Rust API |
| [crates/ikubuilder-core/src/sandbox.rs](../../../../crates/ikubuilder-core/src/sandbox.rs) | [Host operating system and tools](../../../externals/host-operating-system-and-tools.md "host-operating-system-and-tools") | Mounts packagefs and enters chroot | chroot, mount, packagefs, team jail |
