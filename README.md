# ikubuilder

`ikubuilder` is a clean-room Rust reimplementation of
[HaikuPorter](https://github.com/haikuports/haikuporter), the tool that fetches,
patches, builds and packages [HaikuPorts](https://github.com/haikuports/haikuports)
recipes.

It keeps the parts that make HaikuPorts work — recipes are still ordinary bash
scripts and the on-disk package metadata is unchanged — while redesigning the
internals and, most importantly, replacing the old "run once and loop in a shell
script" buildmaster with a real long-running server.

<img src="docs/iku-compatible.svg" height="32" alt="*iku Compatible">

## Highlights

* **Static, dependency-free binaries.** All three programs build as
  `static-pie` executables against musl. No Python, OpenSSL, CMake or external
  database runtime is required (buildmaster state uses bundled SQLite), which
  matters when bootstrapping a new architecture.
* **A real buildmaster server.** Persistent state, a job scheduler with
  dependency-aware readiness, a pull-based builder protocol, an HTTP API and a
  built-in dashboard.
* **Pull-based builders.** Builders register with the server, claim work, stream
  logs, download dependencies, upload packages and report completion. The master
  never SSHes into a builder.
* **Typed core, small modules.** Recipes are evaluated with `bash` and then
  converted into a strongly typed model. Dependency resolution, packaging,
  sources and the build pipeline are separate, testable modules.
* **Persistent recipe cache.** The first scan of `haikuports` takes ~70 seconds;
  subsequent scans take a couple of seconds even for thousands of recipes.
* **Haiku chroot sandbox.** `BUILD`/`INSTALL`/`TEST` run inside a work-directory
  chroot with packagefs mounted and the host system packages plus the job's
  dependency packages activated. `-C/--no-chroot` is available for debugging.
* **One shared core.** The CLI, the server and the agent are built on the same
  `ikubuilder-core` crate, so planning and building cannot drift apart.

## Workspace

```
crates/
  ikubuilder-core/       recipes, ports, repositories, dependency planning,
                        sources, packaging, the build pipeline
  ikubuilder-protocol/   HTTP wire types shared by server and builders
  ikubuilder/            the `ikubuilder` command line tool
  ikubuilder-buildmaster/ the `ikubuilder-buildmaster` server
  ikubuilder-builder/    the `ikubuilder-builder` agent
```

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) and
[`docs/BUILDMASTER.md`](docs/BUILDMASTER.md) for the design.

## Building

```sh
cargo build --release
```

The binaries are written to `target/release/`:

* `ikubuilder`
* `ikubuilder-buildmaster`
* `ikubuilder-builder`

### Static binaries

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl --workspace
```

The result is fully static:

```sh
$ file target/x86_64-unknown-linux-musl/release/ikubuilder
ELF 64-bit LSB pie executable, x86-64, ... static-pie linked, stripped
$ ldd target/x86_64-unknown-linux-musl/release/ikubuilder
        statically linked
```

The buildmaster bundles SQLite, so cross-compiling it requires a matching C
compiler (such as `musl-gcc`) in addition to the Rust target.

Pushing a tag matching `v*` runs `.github/workflows/release.yml`, which builds
the three static `x86_64-unknown-linux-musl` binaries, verifies they are
static, and attaches a checksummed tarball to the GitHub release.

The same approach works for `aarch64-unknown-linux-musl`,
`riscv64gc-unknown-linux-musl`, and the other musl targets.

## Configuration

`ikubuilder` reads `haikuports.conf` from (in order): `--config`, the current
directory, `~/config/settings/haikuports.conf`, then
`/system/settings/haikuports.conf`.

A minimal native configuration:

```conf
TREE_PATH="/boot/home/haikuports"
PACKAGER="Your Name <you@example.com>"
CREATE_SOURCE_PACKAGES="yes"
```

A cross-build / buildmaster configuration additionally sets
`TARGET_ARCHITECTURE`, `SECONDARY_TARGET_ARCHITECTURES`, `PACKAGE_COMMAND`,
`PACKAGE_REPO_COMMAND`, `LICENSES_DIRECTORY`, and the cross-tool locations. See
[`haikuports-sample.conf`](haikuports-sample.conf).

## Single-machine usage

```sh
# Inspect the tree
ikubuilder list
ikubuilder search zlib
ikubuilder about zlib_ng
ikubuilder deps zlib_ng

# Build the requested port (dependencies are expected to be installed)
ikubuilder build zlib_ng -j8

# Also build missing dependencies first
ikubuilder build zlib_ng --all-dependencies -j8

# Validate recipes
ikubuilder lint
ikubuilder lint zlib_ng

# Housekeeping
ikubuilder clean zlib_ng
ikubuilder purge zlib_ng
ikubuilder get
ikubuilder tree
```

`ikubuilder build` resolves the dependency graph, builds missing ports in
topological order, runs the recipe phases (`PATCH`, `BUILD`, `INSTALL`,
`TEST`), creates packages with the `package` tool and writes `.DependencyInfo`
sidecars for later planning.

## Buildmaster server

The server owns the ports tree, package store, job queue, builders and status.
It runs until stopped; nothing is restarted from a shell loop. One instance can
plan and schedule builds for multiple target architectures, discovered from
registered builders or declared with repeatable `--architecture` flags.

```sh
mkdir -p /var/buildmaster
ikubuilder-buildmaster \
    --config /var/buildmaster/haikuports/haikuports.conf \
    --data-dir /var/buildmaster/state \
    --bind 0.0.0.0:8080 \
    --token-file /run/secrets/ikubuilder-token \
    --system-packages-directory /var/buildmaster/system-packages
```

Open `http://<host>:8080/` for the dashboard. Builders are separate machines or
containers running the agent:

```sh
ikubuilder-builder \
    --server https://build.example.com \
    --name haiku-01 \
    --ports-tree /boot/home/haikuports \
    --build-dir /boot/home/builder-work \
    --jobs 8
```

The agent registers, claims one job at a time, syncs the ports tree to the
revision the job was planned against, downloads dependencies, builds, uploads
the resulting `.hpkg` files and reports completion. It sends heartbeats while a
build is in progress; jobs from lost builders are requeued automatically.

The buildmaster checks its ports-tree git checkout every 15 minutes by default
(`--sync-interval 900`): it fast-forwards the tree, refreshes its recipe and
version indexes, and enqueues ports changed since the last processed revision.

Pass `--mcp` to optionally expose an MCP JSON-RPC endpoint at `/mcp` for agents
to analyze dependency loops, recommend bootstrap packages, schedule builds and
inspect buildmaster status.

Enqueue work from the dashboard or the API. An optional `architectures` array
limits the request to specific architectures; when omitted, all known
architectures are planned:

```sh
# One or more ports (their missing dependencies are added automatically)
curl -s -X POST http://localhost:8080/api/v1/enqueue \
  -H 'Content-Type: application/json' \
  -d '{"mode":"ports","ports":["mesa","zlib_ng"]}'

# Everything
curl -s -X POST http://localhost:8080/api/v1/enqueue \
  -H 'Content-Type: application/json' -d '{"mode":"everything"}'

# Ports changed since the last processed git revision
curl -s -X POST http://localhost:8080/api/v1/enqueue \
  -H 'Content-Type: application/json' -d '{"mode":"changed"}'
```

### Job lifecycle

```
Blocked ──(dependencies available)──▶ Ready ──(claimed)──▶ Assigned
   │                                                          │
   │                                                          ▼
   ├────────(dependency failed)────────▶ Lost             Running
   │                                                          │
   └──────────────────────────────▶ Failed ◀──────────────────┘
                                                          Succeeded
```

Jobs whose dependencies are already in the package store are skipped with a
"revision bump required" reason, exactly like HaikuPorter. State is persisted to
`<data-dir>/state.db`, a local SQLite database; packages and logs live next to
it.

## Compatibility and current scope

Recipes are shell scripts by design, so `ikubuilder` evaluates them with `bash`
and then parses the resulting environment. This is intentional: it keeps every
existing HaikuPorts recipe usable.

Implemented today:

* recipe evaluation, typed attributes, inheritance and package extensions
* persistent recipe cache and ports-tree scanning/search
* dependency planning across recipes, `.DependencyInfo` files and `.hpkg`
  metadata
* live stage/command output, dependency-planning progress, and a readable list
  of the packages activated in the build chroot
* source fetching (`http(s)`, `file://`, git), streaming downloads, SHA-256
  validation, magic-byte archive detection, `#noarchive` sources and patching
* idempotent patch state: flags and `PATCH_FUNCTION` git tags let reruns reuse
  an already-patched tree and skip both local patches and recipe `PATCH()`
* native Haiku compatibility defaults (`-fcommon`, staged settings directories,
  main-source action directory)
* the build pipeline with a staged install, `package create`, and sidecar
  dependency info
* a Haiku chroot sandbox: packagefs, bind-mounted `/dev` (filtered read-only
  when the host bindfs add-on supports include/exclude filtering), RenkuOS team
  jails when available, an exact recursively resolved package activation set
  (missing dependencies are fatal), a `/packages` overlay for staged package
  links, and automatic mount cleanup
* the buildmaster server, scheduler, lease handling, HTTP API, dashboard and
  pull-based builder agent
* static musl builds

Not yet implemented (tracked as follow-up work):

* Haiku build packages as an alternative to the staged install
* sandbox tuning for cross-repository and secondary-architecture builds
  (cross-repository builds currently use the staged host environment)
* repository creation/signing and S3-backed package storage
* source-package rigging and bootstrap-cycle untangling
* full policy validation, `why`, `extract-patchset`, and exact CLI parity with
  every HaikuPorter flag

The core and protocol crates are deliberately small and dependency-light so
these can be added without destabilising the server.

## License

MIT. Portions of the shell scriptlet helpers and recipe semantics are derived
from HaikuPorter, also MIT licensed.
