# CSquared Cloud Builds 1.0.0

## v1.0.0 durable artifact storage

Successful local builds and verified cache hits now publish their outputs into an
immutable content-addressed store at `<artifact_dir>/cas/sha256/<prefix>/<digest>`.
The store verifies SHA-256 before and after publication, makes repeated writes
idempotent, rejects symlink artifact sources, and supports verified restoration
by digest through the `artifact_store::ArtifactStore` API. A corrupted object is
reported as invalid and is never silently accepted or overwritten.

Example:

```rust
let store = csquared_plugin_cloud_builds::artifact_store::ArtifactStore::open("artifacts/cas")?;
let stored = store.store_file(std::path::Path::new("build/output.bin"))?;
assert!(store.verify(&stored.sha256)?);
store.restore(&stored.sha256, std::path::Path::new("restored/output.bin"))?;
```

This is durable content-addressed artifact storage, not yet automatic DAG
checkpoint resume, remote worker failover, or multi-coordinator consensus. The
execution journal still records attempts and interrupted nodes; callers must
reconcile ambiguous remote jobs before retrying them.


## v0.9.0 naming migration

The project has been renamed to CSquared throughout the package,
library crate, environment-variable namespace, cache exclusions, artifact names,
and documentation. Update Rust imports to `csquared_plugin_cloud_builds` and
rename the previous environment-variable names to their `CSQUARED_*` equivalents.
This release does not read the old environment-variable names.

CSquared Cloud Builds provides deterministic local builds and authenticated remote
workers. The worker is intended to run on a dedicated, unprivileged host behind
TLS. Remote builds are untrusted workloads: enable the VM-backed sandbox policy
and host disk quotas before accepting jobs from other users.

## Multi-worker coordinator (0.5.0)

Workers now expose `GET /v1/health` for liveness and authenticated `GET /v1/worker`
for scheduler metadata (`worker_id`, active jobs, capacity and VM-isolation policy).
Set `CSQUARED_WORKER_ID` to a stable identifier and `CSQUARED_WORKER_MAX_CONCURRENT`
to advertise the worker's configured build capacity.

A client can build a least-loaded worker pool:

```rust
use csquared_plugin_cloud_builds::remote::{RemoteBuildClient, RemoteBuildPool};

let pool = RemoteBuildPool::new(vec![
    RemoteBuildClient::new("https://worker-a.example", token_a)?
        .with_attestation_public_key(public_key_a),
    RemoteBuildClient::new("https://worker-b.example", token_b)?
        .with_attestation_public_key(public_key_b),
])?;
let job = pool.submit(&config).await?;
println!("scheduled job {} on {}", job.job_id, job.worker_id);
let status = job.status().await?;
// Once complete, verify the worker signature and every artifact digest:
let files = job.download_attested_artifacts(std::path::Path::new("./artifacts")).await?;
```

The pool probes its statically configured worker endpoints before placement and
chooses the lowest active/capacity ratio, rotating ties. This is worker discovery
and load-aware placement within a configured list, not automatic service
registration or cluster membership. It does not automatically retry an ambiguous submission
network failure: retrying a POST without an idempotency key could create duplicate
builds. The pool is a single-coordinator scheduler; it does not yet provide
consensus, durable coordinator state, cross-region failover or distributed DAG
node placement. Configure TLS and provision each worker's public signing key
through a trusted channel.

### Integration and compatibility tests

The default test suite now exercises authenticated worker discovery, remote cache
blob upload/download (including concurrent writes and restart recovery), lockfile
validation for vcpkg and SwiftPM, worker discovery/load placement, and worker
protocol behavior. Unix test hosts also exercise the quota-helper and mocked VM
runtime integrations. GitHub Actions checks and tests on Windows, Linux and macOS.

A real remote build test is included but ignored by default because it requires a
live Kata-backed worker. Configure `CSQUARED_E2E_WORKER_URL`, `CSQUARED_E2E_TOKEN`,
`CSQUARED_E2E_PUBLIC_KEY`, `CSQUARED_E2E_SANDBOX_IMAGE` (digest-pinned), and optionally
`CSQUARED_E2E_TARGET`, then run:

```sh
cargo test --test remote_worker_e2e -- --ignored --nocapture
```

VM preflight now queries the configured OCI runtime and refuses to proceed unless
the requested Kata runtime is advertised. This is a useful readiness check, not
proof of a VM security boundary; validate the host runtime and guest isolation
operationally. The quota-helper integration test uses a mock helper; production
quota enforcement still depends on a correctly implemented host helper and
filesystem project quotas.

## Build graph scheduling and execution

`build_graph::BuildGraph` now has deterministic scheduling waves. Nodes whose
predecessors have completed are run concurrently; the next wave starts only
after all nodes in the current wave have completed successfully. A failed node
stops downstream work. Declared inputs are checked, outputs are copied into the
graph workspace for dependent nodes, and output paths are checked for traversal
and symlink escapes.

Use the Rust API:

```rust
let result = executor.execute_graph(&base_config, &graph).await?;
```

Or provide a JSON graph to the CLI:

```sh
cloud-build --graph csquared-build-graph.json --language c \
  --target x86_64-unknown-linux-gnu ./project
```

A graph can also be submitted to a remote worker with
`RemoteBuildClient::submit_graph(&config, &graph)`. The graph is included in the
source archive and validated again by the worker.

Example graph:

```json
{
  "schema_version": 1,
  "graph_id": "native-app",
  "nodes": [
    {
      "id": "core",
      "language": "c",
      "target": "x86_64-unknown-linux-gnu",
      "optimization": 2,
      "inputs": ["src/core.c"],
      "outputs": [{"name": "core", "path": "generated/libcore.so", "required": true}]
    },
    {
      "id": "app",
      "language": "cpp",
      "target": "x86_64-unknown-linux-gnu",
      "optimization": 2,
      "depends_on": ["core"],
      "inputs": ["src/main.cpp", "generated/libcore.so"],
      "outputs": [{"name": "app", "path": "generated/app.so", "required": true}]
    }
  ]
}
```

The graph scheduler is a wave-based DAG executor, not a distributed cluster
scheduler: one worker process schedules its own nodes. Independent nodes on a
wave run concurrently on that worker. Cross-worker placement, resource-aware
scheduling and retry policies remain future work.


## v0.8.0 coordinator fault-tolerance primitives

Distributed DAG execution can now be paired with a separate durable node
execution journal. This keeps node-level state (pending/running/succeeded/failed),
attempt counts, worker/job identifiers, artifact digests and the most recent
failure message independently of the existing package-submission journal.

```rust
use csquared_plugin_cloud_builds::{
    execution_journal::NodeExecutionJournal,
    remote::{RemoteBuildClient, RemoteBuildPool},
};

let node_journal = NodeExecutionJournal::open("./coordinator/node-execution.json").await?;

// Call once when a coordinator process starts, before accepting new work.
// This marks records left in `running` by the previous process as interrupted.
node_journal.mark_interrupted().await?;

let pool = RemoteBuildPool::new(vec![
    RemoteBuildClient::new("https://worker-a.example", token_a)?
        .with_attestation_public_key(public_key_a),
    RemoteBuildClient::new("https://worker-b.example", token_b)?
        .with_attestation_public_key(public_key_b),
])?.with_execution_journal(node_journal);

let result = pool.execute_graph_distributed(
    &base_config, &graph, std::path::Path::new("./artifacts")
).await?;
```

Node state is persisted as execution progresses. A node is marked `succeeded`
only after its outputs have been checked and materialized. Status polling retries
a small, bounded number of transient network failures and probes worker health;
it deliberately does not blindly resubmit a job after an ambiguous connection
failure, because that could duplicate remote work.

The node journal is an execution audit/reconciliation primitive, not a
transactional distributed scheduler. It does **not** yet automatically resume
successful nodes from persisted artifact bytes, safely fail over an in-flight
job to another worker, or provide replicated coordinator storage. Keep the
journal on durable local storage, call `mark_interrupted()` once at coordinator
startup, and reconcile interrupted remote jobs before manually retrying them.
The coordinator currently assumes a single active process owns a given journal
file; do not share one journal file between multiple coordinator instances.

## Automatic remote build cache

`LocalExecutor` can transparently read and publish cache entries through the
worker cache API. Configure both environment variables:

```sh
export CSQUARED_REMOTE_CACHE_URL='https://cache.example'
export CSQUARED_REMOTE_CACHE_TOKEN='YOUR_CACHE_BEARER_TOKEN'
```

The executor first checks its local cache, then asks the remote cache for the
build-key index. Each artifact blob is downloaded and SHA-256 verified before
being accepted. On a successful local build, artifact blobs are uploaded first
and the build-key index is published last. A remote-cache outage is treated as
a cache miss/publish warning; it does not turn a successful compilation into a
failed build. Cache endpoints require the worker bearer token and should only
be exposed over HTTPS.

The remote cache is content-addressed and integrity checked, but it is not an
independent trust authority. Do not share one cache credential across mutually
untrusted tenants without adding tenant namespaces and authorization policy.

## Locked dependency handling

Builds are intentionally offline inside the sandbox. The worker does not run
arbitrary package-manager scripts with network access.

- **Rust:** requires `Cargo.lock`; Cargo is invoked with `--locked --offline`.
  The lockfile package names, versions and checksums are recorded in build
  provenance. Dependencies must already be in the Cargo cache or vendored into
  the build image/project.
- **C/C++:** supports vcpkg manifest mode when `vcpkg.json` and
  `vcpkg-lock.json` are committed. The matching `vcpkg_installed/<triplet>`
  tree must be included in the project package at `vcpkg_installed/<triplet>`.
  Include and library search paths are passed to Clang. Projects without a
  vcpkg manifest may use vendored/system dependencies. Conan and arbitrary
  CMake FetchContent downloads are not automatically executed.
- **Swift:** direct `swiftc` projects continue to work. SwiftPM projects with
  `Package.swift` require a committed `Package.resolved`; the worker runs
  `swift build --disable-automatic-resolution` and discovers products under
  `.build`. Package checkouts/build caches must be pre-populated or vendored so
  the offline build can complete.

The local executor clears inherited build-process environment variables and
uses a documented allowlist (toolchain paths, SDK paths, Cargo homes and
compiler/linker flags); sandboxed builds receive only explicitly configured
build variables plus deterministic locale settings. Those effective values are
included in the build key. The dependency resolver validates lockfiles and
offline inputs; it does not fetch or upgrade dependencies. This is deliberate for reproducibility and to
avoid granting untrusted build scripts network access. Package-manager support
is not yet a full universal dependency resolver: CMake/Conan integration,
registry mirroring, lockfile schema coverage and dependency-specific linker
flags still need expansion.

## Persistent worker jobs and garbage collection

The worker persists job status, the bounded event history, result metadata and
attestations as atomic JSON records. Completed jobs survive worker restarts;
records found without a result after a restart are marked interrupted/failed
rather than falsely shown as running. Artifact files are stored under the
configured artifact directory and remain available while their job record is
retained.

Worker environment variables:

```sh
export CSQUARED_WORKER_JOBS='worker-jobs'
export CSQUARED_WORKER_JOB_RETENTION_SECONDS='604800' # 7 days
```

A background collector runs periodically. It removes expired completed job
records, their worker-owned artifact files, and stale remote-cache blobs/indexes.
Workspaces are temporary and are removed after the build task exits. Cache
retention currently uses file modification age; production deployments should
add per-tenant quotas, capacity-based eviction and external object storage.

## Public-key signatures and multi-artifact attestations

Workers now sign attestations with Ed25519. The signed payload covers the build
key, worker identity, toolchain, completion time, and the SHA-256 digest of
**every** artifact, and records whether the worker used a cache hit. Clients verify
using a configured trusted public key; the public key embedded in a response is
not itself a trust anchor.

Generate a 32-byte private seed and store it as 64 hexadecimal characters in a secret
manager/environment variable:

```sh
openssl rand -hex 32
export CSQUARED_WORKER_SIGNING_KEY='64_HEX_CHARACTERS'
```

The worker prints the corresponding public key at startup. Provision that
64-character hexadecimal public key to clients through a trusted channel, then configure:

```rust
let client = RemoteBuildClient::new("https://worker.example", bearer_token)?
    .with_attestation_public_key("TRUSTED_64_HEX_PUBLIC_KEY");

let status = client.status(&job_id).await?;
if let Some(attestation) = status.attestation.as_ref() {
    client.verify_attestation(attestation)?;
}
let artifact_paths = client.download_attested_artifacts(&job_id, std::path::Path::new("./artifacts")).await?;
```

`CSQUARED_WORKER_ATTESTATION_KEY` is accepted as a transitional environment
variable name, but its value is now an Ed25519 private seed, not the former HMAC
shared secret. Rotate old HMAC secrets and provision public keys out of band.
The worker must never disclose its private seed.

## VM-backed sandboxing and disk quotas

Container isolation remains the default local development backend. For stronger
remote-worker isolation, the worker can require a VM-backed OCI runtime such as
Kata Containers. The worker executable defaults to requiring VM isolation and a
disk quota for remote jobs.

The build request must set:

```rust
sandbox: SandboxPolicy {
    enabled: true,
    image: Some("registry.example/toolchain@sha256:IMAGE_DIGEST".into()),
    vm_isolation: true,
    disk_quota_mb: Some(4096),
    ..Default::default()
}
```

Configure the host with:

```sh
export CSQUARED_KATA_RUNTIME='kata'
export CSQUARED_DISK_QUOTA_HELPER='/usr/local/sbin/csquared-project-quota'
export CSQUARED_WORKER_REQUIRE_VM='true' # default true; set false only for trusted test workers
```

`CSQUARED_DISK_QUOTA_HELPER` is a host integration point because disk quotas are
filesystem-specific. The helper must implement:

```text
csquared-project-quota apply --path WORKSPACE --size-mb N
csquared-project-quota remove --path WORKSPACE
```

The worker fails closed if VM isolation or a requested quota is unavailable.
The helper must configure a real filesystem/project quota (for example, on an
XFS/ext4 project-quota volume); merely accepting the command is not sufficient.
The OCI runtime must actually be configured to use Kata/VM isolation. A Docker
or Podman `--runtime=kata` option is not proof by itself: verify the host runtime
configuration and guest boundary operationally. Keep the host unprivileged,
patched and disposable. The worker does not provision Kata, a kernel, a guest
root filesystem, or the host quota helper for you.

## Worker setup

```sh
export CSQUARED_WORKER_TOKEN='REPLACE_WITH_RANDOM_BEARER_SECRET'
export CSQUARED_WORKER_SIGNING_KEY='64_HEX_ED25519_PRIVATE_SEED'
export CSQUARED_WORKER_BIND='127.0.0.1:8787'
export CSQUARED_WORKER_ID='worker-eu-west-01'
export CSQUARED_WORKER_MAX_CONCURRENT='4'
export CSQUARED_WORKER_CACHE='worker-cache'
export CSQUARED_WORKER_ARTIFACTS='worker-artifacts'
export CSQUARED_WORKER_WORKSPACES='worker-workspaces'
export CSQUARED_WORKER_JOBS='worker-jobs'
cargo run --bin cloud-build-worker
```

Place a TLS reverse proxy in front of the worker for remote access. The worker
binary does not terminate TLS itself. Source packages are limited to 256 MiB by
default. The worker requires a digest-pinned image and a configured VM runtime
and disk quota helper unless `CSQUARED_WORKER_REQUIRE_VM=false` is explicitly set
for a trusted development worker.

## Still outstanding / operational requirements

- Automatic failover/retry from permanently lost workers, replicated coordinator
  journal/HA leader election, and graph-level aggregate attestations.
- Full dependency acquisition/lockfile support for Conan, CMake/vcpkg variants,
  SwiftPM registry mirrors and custom CSquared packages.
- Per-tenant cache quotas, eviction and billing.
- A production quota-helper implementation and automated verification that the
  configured OCI runtime really launches Kata VMs.
- KMS/HSM-backed Ed25519 signing, key rotation/revocation and signed toolchain
  image provenance.
- Crash-safe event streaming during an in-progress job (the final bounded event
  history is persisted; intermediate events are flushed to disk at completion).
- Capacity-based cache eviction and object-store-backed artifact retention.

## Build and test

```sh
cargo check
cargo test
cargo build --release
```

Review and commit `Cargo.lock` for reproducible plugin releases.


## Coordinator durability and idempotent submissions (0.6.0)

`RemoteBuildPool` can be attached to a durable coordinator journal:

```rust
use csquared_plugin_cloud_builds::{
    coordinator::CoordinatorJournal,
    remote::{RemoteBuildClient, RemoteBuildPool},
};

let journal = CoordinatorJournal::open("./coordinator-state/jobs.json").await?;
let pool = RemoteBuildPool::new(vec![
    RemoteBuildClient::new("https://worker-a.example", token_a)?,
    RemoteBuildClient::new("https://worker-b.example", token_b)?,
])?.with_journal(journal);

let handle = pool.submit(&config).await?;
```

The coordinator reserves a SHA-256 idempotency key and worker identity before
submitting. Worker submissions carry `Idempotency-Key`; the worker persists the
key-to-job mapping when `CSQUARED_WORKER_JOBS` is configured. A repeated submission
of identical package bytes is routed to the original worker and returns the
original job rather than intentionally starting a duplicate. This protects
against client retries and coordinator restarts, provided the journal directory
and worker job state are durable and the original worker remains in the pool.
It is a single-coordinator journal, not a consensus/HA coordinator cluster.
A journal is scoped to the credential set configured in one pool; use separate
pools and journals for separate tenants. Back up the journal and restrict write
access to it.

## Resource-aware worker selection

Workers advertise capacity and capabilities through authenticated `GET /v1/worker`.
Configure:

```sh
export CSQUARED_WORKER_CPU_SLOTS=8
export CSQUARED_WORKER_MEMORY_MB=32768
export CSQUARED_WORKER_TOOLCHAINS='c,cpp,rust,swift'
export CSQUARED_WORKER_LABELS='linux,x86_64,eu-west'
```

`RemoteBuildPool::submit_with_requirements` accepts `ResourceRequirements` for
minimum CPU slots, memory, toolchains and labels. Older workers that do not
advertise the new optional fields remain compatible for ordinary submissions,
but cannot satisfy explicit capability requirements they do not report.

## Multi-tenant remote cache isolation

The remote cache API now namespaces blobs and indexes by the authenticated
tenant credential. Additional tenant tokens must be at least 32 characters long. The primary `CSQUARED_WORKER_TOKEN` is the `default` tenant.
Additional tenant credentials can be supplied as a JSON object mapping stable
tenant names to bearer tokens:

```sh
export CSQUARED_WORKER_TENANT_TOKENS_JSON='{"team-a":"LONG_RANDOM_TOKEN_A","team-b":"LONG_RANDOM_TOKEN_B"}'
```

Each tenant gets a separate cache namespace and job ownership boundary even when
two tenants submit identical source or upload identical content digests. Job
status, event streams and artifact endpoints return not-found across tenant
boundaries. Use long random tokens, TLS, and secret management.
This is namespace isolation, not a complete quota/billing system; per-tenant
capacity limits, cache eviction policy and administrative tenant lifecycle
remain operational work.

## Attestation key rotation and revocation

Clients can trust a set of Ed25519 public keys during a controlled rotation:

```rust
let client = RemoteBuildClient::new("https://worker.example", bearer_token)?
    .with_trusted_attestation_keys([
        "OLD_TRUSTED_PUBLIC_KEY_HEX",
        "NEW_TRUSTED_PUBLIC_KEY_HEX",
    ]);
```

After all workers have rotated, remove the old key from the configured set to
revoke trust in signatures made by that key. This provides client-side trust
rotation; private-key custody through a cloud KMS/HSM, automated key rollover,
revocation distribution and signed toolchain image provenance still require a
deployment-specific signer/provider integration.

## Cross-worker DAG placement plan

`RemoteBuildPool::plan_graph(&graph)` validates a graph and returns a deterministic
`DistributedDagPlan` assigning each node to a currently discoverable worker that
advertises the node's language toolchain and has capacity. Capacity is accounted
for within each dependency level, and the next level can reuse released capacity.

**Important:** 0.6.0 adds cross-worker placement planning, not distributed node
execution. The current worker build protocol still accepts a complete source
package/graph and executes that graph within one worker. To execute nodes on
different workers safely, a subsequent protocol must stage only declared inputs,
transfer and verify dependency artifacts between workers, preserve graph-wide
build provenance, and sign a coordinator-level multi-worker attestation. Do not
treat a placement plan as proof that nodes have run.

## 0.6.0 verification scope and remaining work

New tests cover coordinator journal restart/reuse, duplicate idempotency keys,
resource filtering, DAG placement, and cache isolation between tenant tokens.
Run:

```sh
cargo check --all-targets
cargo test --all-targets
cargo build --release --bins
```

Still requiring further implementation/operations:

- Automatic failover/retry from permanently lost workers and graph-level aggregate attestations.
- HA coordinator consensus/leader election and journal replication.
- KMS/HSM signing-provider integration, key rotation/revocation and signed toolchain provenance.
- A production filesystem-specific quota helper and runtime verification on real Kata hosts.
- Per-tenant cache quotas, eviction and billing.
- Live multi-worker end-to-end testing with VM-backed workers.

## Distributed DAG execution (0.7.0)

`RemoteBuildPool::execute_graph_distributed` submits each DAG node as an
independent worker job. Independent nodes in a dependency level run concurrently.
The coordinator waits for each job, verifies the worker Ed25519 attestation and
all artifact SHA-256 digests, then materializes declared outputs before submitting
dependent nodes. A failed node prevents downstream levels from running.

```rust
let result = pool.execute_graph_distributed(
    &config,
    &graph,
    std::path::Path::new("./distributed-artifacts"),
).await?;
if !result.success {
    eprintln!("Distributed graph failed: {}", result.logs);
}
```

For coordinator restart recovery, configure the pool with a durable
`CoordinatorJournal`. Source packages use normalized paths and deterministic tar
metadata, allowing identical node submissions to retain their idempotency keys.
Each worker client must be configured with the public attestation key(s) trusted
for that worker. The coordinator currently resumes by replaying the graph and
reusing idempotent worker submissions; automatic failover from a permanently lost
worker is not yet implemented.



## Recovery behavior and limitations

The durable node journal records attempts, worker/job identifiers, artifact digests,
and failures. On coordinator restart, nodes left in `running` are marked interrupted
so they are not falsely reported as successful. Re-running the graph can create a
new attempt. This release does not yet automatically restore successful DAG-node
outputs from durable artifact storage or transparently fail over an in-flight job
to another worker. A worker that becomes unreachable may still be executing; the
coordinator therefore does not blindly duplicate that workload on another worker.
