# Buildmaster operations

The buildmaster is a long-running server that owns the ports tree, package
store, scheduler and builder registry. Builders are pull-based agents; the
server never opens SSH connections to them. One buildmaster instance can
schedule jobs for multiple target architectures: it discovers architectures
from the `target_architecture` reported by registered builders and from any
explicit `--architecture` flags. Jobs for an architecture queue waiting for a
healthy matching builder even when the only registered builder for that
architecture is currently offline or lost.

## Topology

```
                    ┌────────────────────────────┐
  dashboard / API ─▶│ ikubuilder-buildmaster      │
  (operators)       │  scheduler + state + HTTP  │
                    └───────────┬────────────────┘
                                │ pull: claim / log / upload
                 ┌──────────────┼──────────────┐
                 ▼              ▼              ▼
          ikubuilder-builder  ikubuilder-builder  ikubuilder-builder
             (Haiku 1)          (Haiku 2)         (Haiku N)
```

Each builder needs:

* a git checkout of the HaikuPorts tree,
* a writable build directory,
* the Haiku `package` tool on `PATH`,
* network access to the buildmaster.

The buildmaster needs:

* a HaikuPorts checkout,
* the `package` tool **only** if you want it to inspect `.hpkg` metadata for
  dependency solving,
* a system package set (the packages that are always present, such as `haiku`,
  `haiku_devel`, `coreutils`, `cmd:bash`, ...),
* the static `ikubuilder-buildmaster` binary.

## Starting the server

```sh
ikubuilder-buildmaster \
  --config /var/buildmaster/haikuports/haikuports.conf \
  --data-dir /var/buildmaster/state \
  --system-packages-directory /var/buildmaster/system-packages \
  --bind 0.0.0.0:8080 \
  --token-file /run/secrets/ikubuilder-token
```

Flags:

| Flag | Description |
| --- | --- |
| `--config` | `haikuports.conf` to use (standard search path if omitted) |
| `--data-dir` | persistent state, packages, logs and repositories |
| `--bind` | listen address (default `127.0.0.1:8080`) |
| `--token` | shared secret for builders and mutating API calls |
| `--architecture` | additional target architecture to support; repeatable, and combined with the configured default and registered builder architectures |
| `--system-packages-directory` | root of the per-architecture base system package sets (`<root>/<architecture>/...`), used for dependency solving and synced to builders for build sandboxes |
| `--heartbeat-timeout` | seconds before a builder is considered lost (default 180) |
| `--max-attempts` | attempts before a lost job is failed (default 3) |
| `--stall-timeout` | seconds without build log output before an active job is marked **Stalled** and its run is stopped (default 21600, i.e. 6 hours; 0 disables) |
| `--sync-interval` | seconds between automatic git pulls and changed-port builds (default 900; 0 disables) |
| `--mcp` | expose the optional Model Context Protocol JSON-RPC endpoint at `/mcp` |
| `--everything-on-start` | enqueue all active ports immediately |

The server overrides `PACKAGES_PATH` and `REPOSITORY_PATH` from the
configuration so that everything lives under `--data-dir`.

### Data directory layout

```
<data-dir>/
  state.db          SQLite database for scheduler/builders/jobs/available state
  state.db-wal      SQLite write-ahead log (present while the server is running)
  state.db-shm      SQLite shared-memory index (present while the server is running)
  logs/             <job-id>.log, append-only build logs
  repository/       shared recipe caches and dependency metadata
  repositories/     per-architecture package repositories
    <architecture>/
      packages/     canonical .hpkg files for that architecture, including any packages
```

Buildmaster package files live under `repositories/<architecture>/packages/`.
Architecture-independent `any` packages are replicated into each known
architecture repository so every repository directory is self-contained. On
startup, legacy flat `packages/*`, intermediate `packages/<architecture>/*`,
and old `repositories/any/packages/*` files are migrated into the architecture
repository package directories.

Scheduler state is stored in a normalized SQLite database with WAL mode enabled.
Each mutation commits a transaction containing only the changed rows, so
heartbeats, log chunks and job updates do not rewrite unrelated state. Logs and
packages remain plain files, so they are easy to stream and back up.

## Registering builders

```sh
ikubuilder-builder \
  --server https://build.example.com \
  --name haiku-01 \
  --token-file /run/secrets/ikubuilder-token \
  --ports-tree /boot/home/haikuports \
  --build-dir /boot/home/builder-work \
  --jobs 8 \
  --label x86_64 \
  --label ssd
```

On Haiku the agent runs `BUILD`/`INSTALL`/`TEST` inside a work-directory chroot
with packagefs and the job's exact recursive dependency set activated. Missing
dependencies are fatal and fail the job before any build phase starts. The agent
therefore needs root privileges to run `chroot`, `mount` and `unmount`. Pass
`--no-chroot` for debugging when the sandbox is not desired.

The agent:

1. registers (or re-registers) and receives a builder ID; its target
   architecture is added to the architectures the buildmaster plans and
   queues for;
2. heartbeats every 20 seconds, including while a build is running;
3. claims one job at a time (one job per agent process; run more agents for more
   concurrency);
4. checks out the job's `tree_revision` if the tree is a git checkout;
5. synchronizes the buildmaster's base system packages via
   `/api/v1/system-packages` and downloads any missing dependency `.hpkg` files
   from `/api/v1/packages/<name>` into its build directory;
6. builds the port in-process with `ikubuilder-core`;
7. uploads each resulting `.hpkg`;
8. reports completion (success/failure) with duration and optional artifact
   metadata.

If the buildmaster asks an agent to cancel via a heartbeat response, the agent
stops claiming new work. A build already in progress is allowed to finish.

## Enqueueing work

The dashboard is at `/`. The same operations are available over HTTP:

```sh
# Specific ports (missing dependencies are added automatically)
curl -s -X POST https://build.example.com/api/v1/enqueue \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"mode":"ports","ports":["mesa","zlib_ng"]}'

# Specific ports for selected architectures only
curl -s -X POST https://build.example.com/api/v1/enqueue \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"mode":"ports","ports":["mesa"],"architectures":["x86_64","riscv64"]}'

# All active ports (empty/omitted architectures means every known architecture)
curl -s -X POST https://build.example.com/api/v1/enqueue \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"mode":"everything"}'

# Ports changed since the last processed revision
curl -s -X POST https://build.example.com/api/v1/enqueue \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"mode":"changed"}'
```

`mode: "changed"` runs `git diff-tree` in the ports tree and maps changed files
to ports (recipes, patches, additional files). The baseline is either the
`revision` field in the request or the selected architecture's per-architecture
processed revision. A changed run records the architectures it planned and
advances only those baselines when all jobs in the run complete successfully.
If a changed target is skipped because that port already has a queued or
building job, the run's baseline is left unchanged so the next changed enqueue
replans the target. With no baseline for an architecture, changed mode behaves
like `everything` for that architecture.

The server also runs this automatically every `--sync-interval` seconds
(default 900): it performs `git pull --ff-only`, rescans the ports tree and
recipe/version caches, records the new HEAD, and enqueues changed ports. Each
known architecture's baseline is compared independently. On a fresh state
database the first sync records the current HEAD as the baseline for every
known architecture without enqueueing every port; use `--everything-on-start`
for an initial full build. Architectures added later are initialized at the
current HEAD when first observed.

For `mode: "ports"`, a requested port that is not buildable on one selected
architecture is reported in `skipped` for that architecture while supported
ports and architectures continue to be planned.

`mode: "repository"` currently records a repository-update request in the status
but does not rebuild the published repository yet.

Every enqueue creates a `BuildRun`; its jobs are visible in the dashboard and
`/api/v1/jobs`.

## Scheduling rules

* A job is **Ready** only when all of its `missing` package names are in the
  server's available set.
* Intact packages already in the store are treated as available. If every
  package a port would produce already exists, the port is skipped with
  `all packages already exist (revision bump required)` unless `force` is set.
* A port can only have one non-terminal job at a time.
* Package availability, job readiness, dependency loss propagation, and
  duplicate-job checks are scoped per target architecture. Architecture-
  independent `any` packages satisfy every architecture.
* Each architecture has its own active port set and dependency plan; enqueue
  requests without an `architectures` list plan for every known architecture.
  Ports that are not buildable on a selected architecture are skipped for that
  architecture rather than failing the whole request.
* A job is claimed by a builder whose `target_architecture` matches the job.
  If a known architecture has no healthy matching builder, its ready jobs stay
  queued until one registers or recovers.
* On success, the produced versioned names enter the available set and
  dependents are promoted.
* On failure, direct and transitive dependents are marked **Lost** with the
  failing dependency in the error.

## Leases and failure handling

The server expires builders that have not heartbeat within
`--heartbeat-timeout`. Their jobs are returned to **Ready** and tried again. After
`--max-attempts`, the job is marked **Failed** instead of being requeued.

Builders can keep heartbeating while a build is genuinely stuck. The server also
tracks the last successful log chunk for each active job. If no log output is
received for more than `--stall-timeout` seconds (default 6 hours), the job is
terminated with the terminal **Stalled** state and its build run is stopped;
remaining non-terminal jobs in that run are marked **Skipped**, dependent jobs
in other runs are marked **Lost**, and the builder is asked to cancel on its
next heartbeat.

Jobs are never silently lost: a terminal state is visible in the dashboard and
in `state.db`.

### Optional MCP endpoint

Start the server with `--mcp` to expose a stateless MCP (Model Context Protocol)
JSON-RPC 2.0 endpoint at `POST /mcp`. It uses the same bearer-token
authentication as the HTTP API when `--token` is configured, and implements the
Streamable HTTP JSON request/response flow for `initialize`, `ping`,
`tools/list` and `tools/call`.

Available tools:

* `analyze_dependency_cycles` — find circular build-dependency paths for
  specified ports or all active ports on a selected target architecture,
  including cycle edges and candidate packages that could break each loop.
* `recommend_dependency_resolution` — aggregate candidate prebuilt packages
  that could be seeded into the system-packages directory to break bootstrap
  cycles on a selected target architecture.
* `schedule_builds` — enqueue `ports`, `everything` or `changed` builds for
  selected architectures using the same planning and scheduler path as
  `POST /api/v1/enqueue`.
* `get_build_status` — return job counts by architecture, builders, active jobs
  and recent terminal jobs.

Example MCP request:

```sh
curl -s -X POST http://localhost:8080/mcp \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer $TOKEN" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

## Security

* Bind to a private interface or put the server behind a TLS-terminating proxy.
* Set `--token`; all builder endpoints and `POST /api/v1/enqueue` then require
  `Authorization: Bearer <token>` or `X-Ikubuilder-Token`. The optional `/mcp`
  endpoint uses the same token check.
* The dashboard is read-only by default; it prompts for the token before posting
  an enqueue request.
* Do not expose the package store directly; builders fetch through the
  authenticated endpoint.

## Operations checklist

1. Check out the HaikuPorts tree and configure `haikuports.conf`.
2. Prepare one system package set per architecture under
   `system-packages/<architecture>/` (the `generate_system_packages` tool from
   HaikuPorter is a good starting point).
3. Start the buildmaster with a persistent `--data-dir`. Pass repeatable
   `--architecture` flags for architectures that should be planned before their
   builders connect; otherwise builder target architectures are discovered on
   registration.
4. Start one agent per build slot, with builders for different target
   architectures connected to the same buildmaster.
5. Enqueue `changed` from a timer or CI job, or `everything` for a full run.
6. Watch `build_status`, counts and per-job logs in the dashboard.
7. Back up `state.db` (using `sqlite3 state.db ".backup backup.db"` or after
   stopping the server), `logs/`, and `repositories/`.

## Static deployment

`ikubuilder-buildmaster` is a static musl binary. SQLite is compiled in from the
bundled `rusqlite` source, so building for musl needs a C compiler such as
`musl-gcc`; the resulting binary has no external SQLite runtime dependency. It
can run in a minimal container with only the tools it shells out to:

```sh
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl --workspace
```

Mount the ports tree and data directory, provide `git` (for the tree revision)
and optionally the Haiku `package`/`package_repo` tools, and start the server.
