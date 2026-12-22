# Architecture

## Goals

1. Keep HaikuPorts recipes and package formats working.
2. Make the buildmaster a long-running, observable service instead of a script
   that restarts a one-shot process.
3. Keep the code modular and typed so behaviour is testable and predictable.
4. Produce static binaries that can bootstrap on a new architecture without a
   Python/OpenSSL/CMake/external database runtime.

## Crate graph

```
ikubuilder-protocol
        ▲          ▲
        │          │
ikubuilder-buildmaster  ikubuilder-builder
        ▲          ▲
        └── ikubuilder-core ──┘
                ▲
             ikubuilder
```

`ikubuilder-core` has no server or CLI dependencies. `ikubuilder-protocol` only
contains serde types and the UUID types used on the wire. The three binaries are
thin shells around the core and protocol.

## The recipe boundary

Recipes are bash scripts. They assign attributes such as `SUMMARY`,
`ARCHITECTURES`, `PROVIDES` and `SOURCE_URI`, define package extensions with
suffixes (`PROVIDES_devel`, `SUMMARY_doc`, ...), and define phase functions
(`PATCH`, `BUILD`, `INSTALL`, `TEST`).

`ikubuilder` keeps that contract:

1. `Port::parse` builds the shell environment for the port (architecture,
   secondary-arch suffix, configure directories, revision placeholders, ...).
2. `recipe_parser::parse_recipe` writes a prepared copy of the recipe with
   `updateRevisionVariables` injected after `REVISION`.
3. `bash` sources it and prints every supported key. This is the same technique
   HaikuPorter uses.
4. The output is grouped into `(extension, key, index)` triples and converted to
   the typed `Recipe`, `PackageKeys` and `SourceSpec` structures.
5. Inheritance rules are applied: `Extendable::No` attributes belong to the
   port, `Inherited` attributes fall back to the base package (with `SUMMARY`
   suffixes), and `Default` attributes reset per package.

The boundary is explicit: the rest of the code never parses shell.

### Persistent recipe cache

Parsing thousands of recipes is expensive. Parsed recipes are serialized to
`<repository>/recipeCache/<name>-<version>-<arch>[-<secondary>]-<cross|native>.json`
together with the recipe's mtime in nanoseconds. A cache hit is used only when
the path and mtime match. On a current HaikuPorts checkout this changes a cold
dependency plan from ~70 seconds to ~2 seconds.

## Ports tree and repository

`Repository::scan` indexes `tree/<category>/<port>/<name>-<version>.recipe`
without evaluating recipes. The active version of a port is found lazily by
walking versions newest-first, parsing candidates and asking whether they are
buildable on the target architecture.

`Repository` owns:

* `entries: id -> PortEntry` and `versions: name -> [version]`
* the in-memory and on-disk recipe caches
* the active-version cache
* the package-name index used by `search-packages`
* the cached records of packages already present on disk

## Dependency planning

Two layers exist:

**`ProvidesIndex`** maps provide names to package records. Records come from
parsed recipes, `.DependencyInfo` sidecars and, when a `package` tool is
available, `.hpkg` metadata. A record says whether it is already `present`.

**`BuildGraph`** resolves a target list into an ordered `Vec<BuildPlanItem>`.
For every requirement (build-requires, build-prerequires, scriptlet
prerequirements, plus runtime requires of non-root dependencies) it:

1. checks platform implicit provides (`haiku`, `cmd:bash`, ...);
2. finds a provider in the index;
3. treats a provider from the same port as satisfied (sibling packages are built
   by the same job);
4. treats a provider with an existing package as `present`;
5. otherwise recurses into the provider port, records the package as `missing`,
   and appends the provider before the requester.

The result feeds both the CLI (`ikubuilder deps`, `ikubuilder build`) and the
server scheduler. Cycles currently produce a clear error; bootstrap cycle
untangling is a planned extension.

## Build pipeline

`build::build_port` has deliberately small stages:

```
prepare sources → populate additional files → stage install tree
    → PATCH → BUILD → INSTALL → TEST
    → package create → .DependencyInfo → move into packages/
```

Sources are fetched from `http(s)`, `file://` or git, validated with SHA-256,
unpacked with the system archive tools, and patched with `git apply`/`git am`
(or `patch` when git mode is disabled).

Patch state is idempotent. Local patches and the recipe `PATCH()` phase are
tracked with `flag.patchset`/`flag.patch`, and a successful `PATCH()` is
committed and tagged `PATCH_FUNCTION`. Reruns detect either the flag or the tag
and reuse the existing tree. If `PATCH()` is re-run after a partial failure, the
tree is reset to the local-patched commit first, so reversed-patch failures do
not occur. `--force` discards the state and reapplies from a fresh unpack.

### Staged install and chroot sandbox

`ikubuilder` uses a *staged install* for the package's own files:

* each package receives a private directory under `work-<name>-<version>/packaging`;
* `$prefix`, `$libDir`, `$includeDir`, ... are redirected into that tree;
* `$portPackageLinksDir` is redirected to a staging `packages/` tree, so
  `packageEntries`, `getPackagePrefix` and the usual recipe helpers work;
* staged link directories mirror packagefs: both provides and requires are
  lower-case `lib~`/`cmd~`/`devel~` links, with system providers pointing at
  `/boot/system` and sibling sub-packages pointing at their staged `.self`;
* packaged ELF executables and shared objects are scanned for `libstdc++`; the
  package gains a `lib:libstdc++` requirement when it is not already declared or
  provided, matching HaikuPorter's policy;
* `package create` runs on the staged directory.

On Haiku, `BUILD`/`INSTALL`/`TEST` run inside a chroot rooted at the port's work
directory (`sandbox.rs`):

* at build start the host is probed for bindfs `include`/`exclude` filter
  support and RenkuOS team-jail support, reporting
  `host security: dev bindfs filter: yes/no` and
  `host security: process jail: yes/no`;
* the embedded `setup_chroot.sh` creates the chroot skeleton, symlinks the
  resolved activation package set into `boot/system/packages`, bind-mounts
  `/dev`, and mounts packagefs on `boot/system`;
* when filtering is available, `/dev` is mounted read-only with an allowlist
  (`null`, `zero`, `full`, `random`, `urandom`, tty/ptmx/pt/tt, `console`,
  `dprintf`), keeping disks, graphics, input, USB and other host devices out of
  the build; otherwise it falls back to the unfiltered bind mount;
* the activation set is computed by `Repository::activation_packages`: every
  package in the buildmaster-provided system package base is activated, then
  build requirements, build prerequisites, runtime requirements and scriptlet
  prerequisites are resolved, recursively following the runtime requirements of
  every selected package. Only on-disk packages are activated; an unavailable
  requirement is a hard error that stops the build before the sandbox starts.
  A previously built copy of the port itself is never used to satisfy its own
  tools;
* the chrooted process is started with `Command::pre_exec` calling
  `libc::chroot` and then `enter_team_jail()` (when RenkuOS team jails are
  available) before `exec`-ing `/bin/bash`, so the agent's worker threads are
  never used after `fork`; entering a chroot is not permitted from a jailed
  process, and jailed build teams inherit the jail for all child processes;
* inside the chroot a writable `/packages` overlay combines the packagefs links
  with the staged package links, including generated `lib~`/`cmd~` provide and
  require links;
* `$prefix` is `/packages/<revisioned-name>/.self`, which resolves through the
  overlay to the staged install tree;
* after the phases, `cleanup_chroot.sh` unmounts `/dev` and `boot/system` and
  removes the chroot; package creation happens outside the chroot from the
  staged tree, which is then removed.

`-C/--no-chroot` skips the sandbox for debugging. Cross-repository builds
currently use the staged host environment rather than a chroot.

A plain `ikubuilder build <port>` builds only the requested port against the
installed system packages. `--all-dependencies` additionally computes a build
plan and builds missing ports first. That planning mode can encounter dependency
cycles on a minimal host; the default single-port build is unaffected.

Native Haiku builds also apply a few compatibility defaults that modern
toolchains require:

* recipe actions run in the main source directory (index `1`), not in an
  indexed patch source;
* each package gets a pre-created `settings` directory, and empty ones are
  removed before packaging;
* `CFLAGS`/`CXXFLAGS` default to `-O2 -fcommon` (`-g` when debug-info packages
  are defined) because GCC 10+ switched to `-fno-common`, which old build
  systems such as bash's termcap/readline do not tolerate;
* source archives are detected by magic bytes, and `#noarchive` sources are
  copied instead of unpacked.

Work directories include the port name (`work-<name>-<version>`), not just the
version, so two ports with the same version cannot share build flags.

## Platform abstraction

`platform::Platform` knows whether it is running on Haiku, a Unix host, or as a
buildmaster. It resolves `finddir` constants (using `/bin/finddir` on Haiku),
computes cross-sysroot paths, and exposes implicit provides. This keeps
platform-specific knowledge out of the planner.

## Static-binary constraints

The dependency set was chosen to stay self-contained:

* `ureq` (pinned to 3.5.x) uses `ring` rather than `aws-lc-rs`; 3.6 switched the
  default provider to a C/CMake build.
* HTTP/TLS is rustls-based; no OpenSSL.
* The server uses axum/tokio/hyper, all pure Rust.
* Buildmaster state is stored in a local SQLite database via `rusqlite` with the
  bundled SQLite amalgamation; there is no external SQLite or libpq runtime
  dependency. Static musl builds need a C compiler (`musl-gcc`) to compile the
  bundled SQLite source.
* Archive handling shells out to `tar`/`unzip`/`7za`/`lzip`, keeping compression
  crates out of the binary.

`cargo build --target x86_64-unknown-linux-musl` produces
`static-pie linked` executables.

## Buildmaster

The server is a tokio/axum application around a `State` value protected by an
`RwLock`:

```rust
State {
    builders:  id -> BuilderInfo,
    jobs:      id -> BuildJob,
    runs:      id -> BuildRun,
    available: architecture -> set of versioned package names,
    processed_revisions: architecture -> git revision,
    build_status, ...
}
```

A single buildmaster holds one lazily-created `Repository` context per target
architecture. The known architecture set combines the configured default,
repeatable `--architecture` flags, and `target_architecture` values reported by
registered builders. Shared package and recipe-cache directories are scanned
per target architecture so packages only satisfy dependencies for their own
architecture (plus `any` packages).

State is persisted to `<data-dir>/state.db`, a normalized SQLite database in WAL
mode. The in-memory `State` is compared with the last committed snapshot so each
mutation writes only changed builders, jobs, runs and available packages in one
transaction. Logs are append-only files per job; packages are stored in
`<data-dir>/repositories/<architecture>/packages/`, with architecture-independent
`any` packages replicated into each known architecture repository. Legacy flat
package files, the intermediate `packages/<architecture>/` layout, and old
`repositories/any/packages/` directories are migrated into the architecture
repository layout when the store is opened.

### Scheduling

`apply_plan`/`apply_plans` convert `BuildPlanItem`s into `BuildJob`s, stamping
each job with the planned repository's target architecture. A job is `Ready`
when `missing` is empty, otherwise `Blocked`. `recompute_ready` promotes blocked
jobs when all missing package names are available for that job's architecture.

`claim` picks the oldest ready job for the builder's target architecture and
moves it to `Assigned`. Heartbeats move it to `Running` and refresh the lease. A
background ticker marks builders lost after the heartbeat timeout, requeues
their jobs up to `--max-attempts`, and fails them after that. Jobs for an
architecture with only lost/offline builders remain queued until a matching
builder claims them.

The same ticker tracks active job log activity separately from heartbeats. A
job that produces no log output for longer than `--stall-timeout` (6 hours by
default) is terminated in the terminal **Stalled** state; its build run stops,
remaining jobs in that run are skipped, and dependents outside the run are
marked lost.

On success the server verifies that every expected `.hpkg` was uploaded (and
checks optional size/SHA-256 metadata), adds the produced versioned names to
that artifact architecture's available set, and promotes dependents for that
architecture. On failure it marks direct and transitive dependents on the same
architecture `Lost`.

### Pull-based protocol

Builders are clients; the server is the only listener. The protocol is in
`ikubuilder-protocol`:

| Method | Path | Purpose |
| --- | --- | --- |
| POST | `/api/v1/builders/register` | register/re-register |
| POST | `/api/v1/builders/{id}/heartbeat` | lease + cancellation |
| POST | `/api/v1/jobs/claim` | claim the next ready job |
| POST | `/api/v1/jobs/{id}/log` | append a log chunk |
| PUT | `/api/v1/jobs/{id}/artifacts/{name}` | upload an `.hpkg` |
| POST | `/api/v1/jobs/{id}/complete` | success/failure and metadata |
| GET | `/api/v1/system-packages?architecture=<arch>` | list base system packages for an architecture |
| GET | `/api/v1/packages/{name}?architecture=<arch>` | download a dependency or system package |
| POST | `/api/v1/enqueue` | enqueue ports/everything/changed for all known or selected architectures |
| GET | `/api/v1/status` | dashboard/status snapshot with per-architecture counts |

An optional shared token is checked through `Authorization: Bearer ...` or
`X-Ikubuilder-Token`.

## Error handling

The core uses a single `Error` enum with context helpers. Build steps add path
and command context; recipe evaluation adds the recipe path. Shell commands
capture stdout/stderr and fail with both streams so remote build failures are
diagnosable from the logged message. The binaries use `anyhow` at the edge and
print a clean `ikubuilder: ...` message.

## Extension points

* **Build packages** — use Haiku build packages instead of the staged install.
* **Secondary/cross sandbox support** — tune package activation and tool paths
  for secondary and cross-repository builds.
* **Repository publishing** — add `package_repo create` and signing to the
  server's repository mode.
* **Storage backend** — replace the local package directory with an S3-compatible
  store behind the `Store` API.
* **Scheduler policies** — priorities, per-builder labels/tags and cycle
  untangling live in the scheduler, not the protocol.
* **More CLI parity** — `why`, `extract-patchset`, source-package rigging and
  bootstrap mode are incremental additions on top of the existing model.
