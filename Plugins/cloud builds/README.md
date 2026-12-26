# Fusion Cloud Builds 0.4.0

Fusion Cloud Builds provides deterministic local builds and authenticated remote
workers. The worker is intended to run on a dedicated, unprivileged host behind
TLS. Remote builds are untrusted workloads: enable the VM-backed sandbox policy
and host disk quotas before accepting jobs from other users.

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
cloud-build --graph fusion-build-graph.json --language c \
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

## Automatic remote build cache

`LocalExecutor` can transparently read and publish cache entries through the
worker cache API. Configure both environment variables:

```sh
export FUSION_REMOTE_CACHE_URL='https://cache.example'
export FUSION_REMOTE_CACHE_TOKEN='YOUR_CACHE_BEARER_TOKEN'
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
export FUSION_WORKER_JOBS='worker-jobs'
export FUSION_WORKER_JOB_RETENTION_SECONDS='604800' # 7 days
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
export FUSION_WORKER_SIGNING_KEY='64_HEX_CHARACTERS'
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

`FUSION_WORKER_ATTESTATION_KEY` is accepted as a transitional environment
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
export FUSION_KATA_RUNTIME='kata'
export FUSION_DISK_QUOTA_HELPER='/usr/local/sbin/fusion-project-quota'
export FUSION_WORKER_REQUIRE_VM='true' # default true; set false only for trusted test workers
```

`FUSION_DISK_QUOTA_HELPER` is a host integration point because disk quotas are
filesystem-specific. The helper must implement:

```text
fusion-project-quota apply --path WORKSPACE --size-mb N
fusion-project-quota remove --path WORKSPACE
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
export FUSION_WORKER_TOKEN='REPLACE_WITH_RANDOM_BEARER_SECRET'
export FUSION_WORKER_SIGNING_KEY='64_HEX_ED25519_PRIVATE_SEED'
export FUSION_WORKER_BIND='127.0.0.1:8787'
export FUSION_WORKER_CACHE='worker-cache'
export FUSION_WORKER_ARTIFACTS='worker-artifacts'
export FUSION_WORKER_WORKSPACES='worker-workspaces'
export FUSION_WORKER_JOBS='worker-jobs'
cargo run --bin cloud-build-worker
```

Place a TLS reverse proxy in front of the worker for remote access. The worker
binary does not terminate TLS itself. Source packages are limited to 256 MiB by
default. The worker requires a digest-pinned image and a configured VM runtime
and disk quota helper unless `FUSION_WORKER_REQUIRE_VM=false` is explicitly set
for a trusted development worker.

## Still outstanding / operational requirements

- Cross-worker scheduling, worker discovery, load balancing, retries and
  resource-aware placement.
- Full dependency acquisition/lockfile support for Conan, CMake/vcpkg variants,
  SwiftPM registry mirrors and custom CSquared packages.
- Per-tenant cache namespaces, quotas and authorization.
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
