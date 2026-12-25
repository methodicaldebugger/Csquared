# Fusion Cloud Builds

Fusion Cloud Builds provides a reproducible local executor and an authenticated
remote-worker protocol. It is still an early implementation: use dedicated
workers and do not expose the worker directly to the public internet.

## Implemented

### Build inputs and provenance

- Stable SHA-256 source-tree hashing and tar source packages.
- Source packaging excludes `.git`, `target`, and `.fusion-cache`; symlinks are
  rejected. Worker extraction rejects absolute paths, parent traversal, and
  symlink/hard-link entries.
- Serializable build graph model (`build_graph::BuildGraph`) with node IDs,
  dependency edges, declared input/output paths, dependency metadata, cycle
  detection, and exact declared-output resolution.
- Reproducible build keys include source content, target, language, optimization,
  toolchain identity, build environment, selected Cargo targets, and sandbox
  image policy.
- A `build.lock.json` provenance record is written next to cache manifests.
  Rust package name/version/source/checksum data is read from `Cargo.lock`.
  Non-Rust dependency resolution is not automatic; declare and vendor those
  dependencies in the project/toolchain image.

### Sandboxing and resource controls

Enable sandbox mode by supplying an immutable container image digest. The
executor wraps compiler execution in Docker/Podman with:

- `--network=none`, read-only container root, and a single writable workspace;
- dropped Linux capabilities and `no-new-privileges`;
- CPU, memory, PID, and temporary-filesystem limits;
- a non-root container user matching the workspace owner;
- image digest included in the build key.

A temporary directory by itself is not a sandbox. The worker refuses builds
without sandbox mode and a digest-pinned image. The container runtime and host
kernel remain part of the trust boundary; disk quotas, custom seccomp profiles,
VM isolation, and protection from runtime/kernel vulnerabilities are not
implemented here. Keep workers unprivileged and disposable.

Example local sandbox invocation:

```sh
cloud-build --language c --target x86_64-unknown-linux-gnu \
  --sandbox-image 'registry.example/toolchains/clang@sha256:YOUR_IMAGE_DIGEST' \
  ./native-project
```

The image must already be present locally (the runtime uses `--pull=never`) and contain the requested compiler/toolchain and its target sysroot.
For Rust builds, dependencies must already be available in the image/cache or
vendored; sandbox network access is disabled.

### Artifacts and Cargo target selection

- C, C++, and Swift produce one shared-library artifact.
- Rust Cargo JSON messages are inspected and all supported produced targets
  (shared/static libraries and binaries) are collected as separate artifacts.
- Repeat `--artifact-target NAME` to select Rust Cargo target names. With no
  selectors, all supported target artifacts reported by Cargo are collected.
- Every artifact has its own SHA-256, cache entry, and result metadata.
- Declared graph outputs can be resolved and checked with
  `BuildGraph::resolve_outputs`; graph scheduling and dependency execution are
  not yet wired into the local executor.

### Cache and attestations

- Local content-addressed cache validates each artifact hash before reuse.
- Remote cache blob endpoints accept only blobs whose SHA-256 matches the URL
  digest. The client exposes upload/download helpers. Remote cache lookup is
  not yet automatically integrated into `LocalExecutor` build dispatch.
- Workers produce HMAC-SHA256 attestations for the primary artifact. This is a
  shared-secret MAC, not a public-key signature. Use a distinct high-entropy
  attestation key and distribute it securely; asymmetric signatures/KMS-backed
  signing and multi-artifact attestations are future work.

### Remote worker protocol

The worker API supports:

- `POST /v1/builds`: upload a tar source package and receive a job ID;
- `GET /v1/builds/:id`: poll build status/result;
- `GET /v1/builds/:id/events`: receive Server-Sent Events for live stdout/stderr
  lines, diagnostics, and completion;
- `GET /v1/builds/:id/artifact`: download the primary artifact;
- `GET /v1/builds/:id/artifacts/:name`: download a named artifact;
- `GET/PUT /v1/cache/:sha256`: share verified content-addressed cache blobs.

All endpoints require a bearer token. Authentication comparison is
constant-time. Use HTTPS through a reverse proxy; the worker binary defaults to
loopback binding and does not terminate TLS itself. Source packages are limited
to 256 MiB by default. Job history is in memory and is lost on worker restart;
persistent job storage, retention/garbage collection, per-tenant quotas, and
worker scheduling are not implemented.

Start a worker (set two different random secrets, each at least 32 characters):

```sh
export FUSION_WORKER_TOKEN='REPLACE_WITH_RANDOM_BEARER_SECRET'
export FUSION_WORKER_ATTESTATION_KEY='REPLACE_WITH_DIFFERENT_RANDOM_SIGNING_SECRET'
export FUSION_WORKER_BIND='127.0.0.1:8787'
cargo run --bin cloud-build-worker
```

Place a TLS reverse proxy in front of the worker for remote access. The worker
also requires a working Docker or Podman runtime and digest-pinned compiler
images. Set `FUSION_WORKER_ID` to identify the worker in attestations.

Client usage (Rust API):

```rust
use fusion_plugin_cloud_builds::{
    remote::RemoteBuildClient, sandbox::SandboxPolicy, CloudBuildConfig,
};
use std::{collections::BTreeMap, path::PathBuf};

let config = CloudBuildConfig {
    target_architecture: "x86_64-unknown-linux-gnu".into(),
    language_plugin: "rust".into(),
    source_path: PathBuf::from("./project"),
    optimization_level: 2,
    timeout_seconds: Some(900),
    environment: BTreeMap::new(),
    sandbox: SandboxPolicy {
        enabled: true,
        image: Some("registry.example/rust@sha256:YOUR_IMAGE_DIGEST".into()),
        ..Default::default()
    },
    artifact_targets: vec![],
};

let client = RemoteBuildClient::new("https://worker.example", "BEARER_SECRET")?
    .with_attestation_key("ATTESTATION_SECRET");
let job_id = client.submit(&config).await?;
// Subscribe to client.events(&job_id) for SSE log/diagnostic events.
// Poll client.status(&job_id) until complete, then call download_artifacts.
```

The client exposes `events()` as a streaming HTTP response; the caller is
responsible for parsing SSE frames and stopping after `complete` or `error`.
After completion, call `download_artifacts()` to download and SHA-256 verify all
artifacts. Verify the worker's `JobStatus.attestation` with
`client.verify_attestation()`.

## Remaining limitations

- No automatic remote-worker selection, load balancing, retries, or distributed
  scheduling.
- Remote cache is a verified blob store, not yet a transparent build-key cache.
- Rust lockfile provenance is recorded, but dependency resolution is not
  performed by the plugin. C/C++/Swift dependency manifests are not interpreted.
- Graph nodes and declared outputs are modeled and validated, but the graph is
  not yet executed as a multi-node DAG.
- HMAC attestations cover the primary artifact only; they are not independently
  verifiable without the shared secret.
- Job state is memory-only; worker restart loses status/events.
- Container sandboxing is defense-in-depth, not a formal hermetic/VM sandbox.

## Build and test

```sh
cargo test
cargo build --release
```

The source package intentionally omits `Cargo.lock`; Cargo will resolve the
manifest's dependencies and create a fresh lockfile in the checkout. Review and
commit that generated lockfile for reproducible plugin releases.
