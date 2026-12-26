//! Authenticated remote-worker HTTP protocol.
//!
//! POST /v1/builds accepts a tar source package and returns a job id. Jobs expose
//! status, an SSE event stream, and a separately downloadable artifact. The
//! shared cache endpoints allow trusted workers to exchange content-addressed
//! entries. Deploy behind TLS; bearer credentials are never safe over plain HTTP.
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{sse::{Event, KeepAlive, Sse}, IntoResponse, Response},
    routing::{get, post}, Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, convert::Infallible, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;
use crate::{executor::LocalExecutor, package, BuildResult};

#[derive(Clone)]
pub struct WorkerState {
    executor: LocalExecutor,
    token: Arc<String>,
    attestation_key: Arc<String>,
    jobs: Arc<RwLock<HashMap<String, Arc<Job>>>>,
    cache_dir: PathBuf,
    workspace_dir: PathBuf,
    max_upload_bytes: usize,
    semaphore: Arc<tokio::sync::Semaphore>,
    persistence_dir: Option<PathBuf>,
    job_retention_seconds: u64,
    require_vm_isolation: bool,
    worker_id: String,
    capacity: usize,
}
struct Job {
    created_unix_seconds: u64,
    events: broadcast::Sender<WorkerEvent>,
    history: std::sync::Mutex<Vec<WorkerEvent>>,
    result: RwLock<Option<BuildResult>>,
    attestation: RwLock<Option<crate::attestation::SignedAttestation>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PersistedJob {
    schema_version: u32,
    job_id: String,
    created_unix_seconds: u64,
    events: Vec<WorkerEvent>,
    result: Option<BuildResult>,
    attestation: Option<crate::attestation::SignedAttestation>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerEvent { pub kind: String, pub message: String }
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubmitResponse { pub job_id: String }
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobStatus { pub job_id: String, pub complete: bool, pub result: Option<BuildResult>, pub attestation: Option<crate::attestation::SignedAttestation> }

impl WorkerState {
    pub fn new(executor: LocalExecutor, token: impl Into<String>, cache_dir: impl Into<PathBuf>, workspace_dir: impl Into<PathBuf>) -> Self {
        Self { executor, token: Arc::new(token.into()), attestation_key: Arc::new(String::new()), jobs: Arc::new(RwLock::new(HashMap::new())),
            cache_dir: cache_dir.into(), workspace_dir: workspace_dir.into(), max_upload_bytes: 256 * 1024 * 1024,
            semaphore: Arc::new(tokio::sync::Semaphore::new(2)), persistence_dir: None, job_retention_seconds: 7 * 24 * 60 * 60,
            require_vm_isolation: true, worker_id: std::env::var("FUSION_WORKER_ID").unwrap_or_else(|_| format!("worker-{}", Uuid::new_v4())), capacity: 2 }
    }
    pub fn with_upload_limit(mut self, bytes: usize) -> Self { self.max_upload_bytes = bytes; self }
    pub fn with_signing_key(mut self, key: impl Into<String>) -> Self { self.attestation_key = Arc::new(key.into()); self }
    /// Compatibility alias; this is a private Ed25519 signing seed.
    pub fn with_attestation_key(self, key: impl Into<String>) -> Self { self.with_signing_key(key) }
    pub fn with_max_concurrent(mut self, count: usize) -> Self { self.capacity = count.max(1); self.semaphore = Arc::new(tokio::sync::Semaphore::new(self.capacity)); self }
    pub fn with_worker_id(mut self, id: impl Into<String>) -> Self { self.worker_id = id.into(); self }
    pub fn with_persistence_dir(mut self, path: impl Into<PathBuf>) -> Self { self.persistence_dir = Some(path.into()); self }
    pub fn with_job_retention(mut self, seconds: u64) -> Self { self.job_retention_seconds = seconds.max(60); self }
    pub fn with_require_vm_isolation(mut self, required: bool) -> Self { self.require_vm_isolation = required; self }

    /// Restore persisted job records. Jobs interrupted by a worker restart are
    /// marked failed rather than being incorrectly reported as still running.
    pub async fn restore_persisted_jobs(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some(dir) = &self.persistence_dir else { return Ok(()); };
        tokio::fs::create_dir_all(dir).await?;
        let mut entries = tokio::fs::read_dir(dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|v| v.to_str()) != Some("json") { continue; }
            let bytes = match tokio::fs::read(&path).await { Ok(v) => v, Err(_) => continue };
            let mut record: PersistedJob = match serde_json::from_slice::<PersistedJob>(&bytes) { Ok(v) if v.schema_version == 1 => v, _ => continue };
            if record.job_id.is_empty() || record.job_id.contains('/') || record.job_id.contains('\\') { continue; }
            if record.result.is_none() {
                record.result = Some(BuildResult { success: false, artifacts: vec![], artifact_path: None, artifact_sha256: None,
                    cache_hit: false, build_key: String::new(), logs: "Worker restarted before this job completed; the interrupted job was not automatically retried.".into(),
                    diagnostics: vec![], execution_time_ms: 0, toolchain: String::new() });
                record.events.push(WorkerEvent { kind: "error".into(), message: "worker restarted; job interrupted".into() });
                let _ = tokio::fs::write(&path, serde_json::to_vec_pretty(&record)?).await;
            }
            let (events, _) = broadcast::channel(128);
            let job = Arc::new(Job { created_unix_seconds: record.created_unix_seconds, events,
                history: std::sync::Mutex::new(record.events), result: RwLock::new(record.result), attestation: RwLock::new(record.attestation) });
            self.jobs.write().await.insert(record.job_id, job);
        }
        Ok(())
    }

    pub fn start_garbage_collector(self) {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(300));
            loop { interval.tick().await; let _ = self.collect_expired_jobs().await; }
        });
    }

    async fn collect_expired_jobs(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = unix_now();
        let mut jobs = self.jobs.write().await;
        let expired: Vec<String> = jobs.iter().filter_map(|(id, job)| {
            let complete = job.result.try_read().map(|r| r.is_some()).unwrap_or(false);
            let age = self.persistence_dir.as_ref()
                .and_then(|dir| std::fs::metadata(dir.join(format!("job-{id}.json")).as_path()).ok())
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|modified| modified.elapsed().ok())
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or_else(|| now.saturating_sub(job.created_unix_seconds));
            if complete && age > self.job_retention_seconds { Some(id.clone()) } else { None }
        }).collect();
        for id in expired {
            if let Some(job) = jobs.remove(&id) {
                if let Some(result) = job.result.read().await.clone() {
                    for artifact in result.artifacts {
                        if let (Ok(root), Ok(path)) = (std::fs::canonicalize(&self.executor.artifact_dir), std::fs::canonicalize(&artifact.path)) {
                            let referenced_elsewhere = jobs.values().any(|other| match other.result.try_read() {
                                Ok(other_result) => other_result.as_ref().map(|r| r.artifacts.iter().any(|a| std::fs::canonicalize(&a.path).map(|other_path| other_path == path).unwrap_or(false))).unwrap_or(false),
                                Err(_) => true, // conservatively retain while another job is being updated
                            });
                            if path.starts_with(&root) && !referenced_elsewhere { let _ = tokio::fs::remove_file(path).await; }
                        }
                    }
                }
                if let Some(dir) = &self.persistence_dir { let _ = tokio::fs::remove_file(dir.join(format!("job-{id}.json"))).await; }
            }
        }
        drop(jobs);
        // Expire old content blobs and cache indexes by last modification time.
        let mut cache_entries = match tokio::fs::read_dir(&self.cache_dir).await { Ok(v) => v, Err(_) => return Ok(()) };
        while let Some(entry) = cache_entries.next_entry().await? {
            let path = entry.path();
            let name = path.file_name().and_then(|v| v.to_str()).unwrap_or("");
            let metadata = match entry.metadata().await { Ok(v) => v, Err(_) => continue };
            let age = if metadata.is_dir() && name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
                tokio::fs::metadata(path.join(".last-used")).await.ok().and_then(|m| m.modified().ok())
                    .or_else(|| metadata.modified().ok()).and_then(|m| m.elapsed().ok()).map(|e| e.as_secs())
            } else if name.ends_with(".blob") || name.starts_with("index-") && name.ends_with(".json") {
                metadata.modified().ok().and_then(|m| m.elapsed().ok()).map(|e| e.as_secs())
            } else { None };
            if age.map(|seconds| seconds > self.job_retention_seconds).unwrap_or(false) {
                if metadata.is_dir() { let _ = tokio::fs::remove_dir_all(path).await; }
                else { let _ = tokio::fs::remove_file(path).await; }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerInfo {
    pub worker_id: String,
    pub active_jobs: usize,
    pub capacity: usize,
    pub vm_isolation_required: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerHealth { pub status: String }

async fn worker_health() -> Json<WorkerHealth> { Json(WorkerHealth { status: "ok".into() }) }

async fn worker_info(State(state): State<WorkerState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    let available = state.semaphore.available_permits();
    Json(WorkerInfo { worker_id: state.worker_id.clone(), active_jobs: state.capacity.saturating_sub(available),
        capacity: state.capacity, vm_isolation_required: state.require_vm_isolation }).into_response()
}

pub fn worker_router(state: WorkerState) -> Router {
    let upload_limit = state.max_upload_bytes;
    Router::new()
        .route("/v1/health", get(worker_health))
        .route("/v1/worker", get(worker_info))
        .route("/v1/builds", post(submit_build))
        .route("/v1/builds/:id", get(job_status))
        .route("/v1/builds/:id/events", get(job_events))
        .route("/v1/builds/:id/artifact", get(download_artifact))
        .route("/v1/builds/:id/artifacts/:name", get(download_named_artifact))
        .route("/v1/cache/:key", get(cache_get).put(cache_put))
        .route("/v1/cache/index/:key", get(cache_index_get).put(cache_index_put))
        .with_state(state)
        .layer(axum::extract::DefaultBodyLimit::max(upload_limit))
}

fn authorized(headers: &HeaderMap, expected: &str) -> bool {
    let Some(value) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else { return false; };
    let Some(actual) = value.strip_prefix("Bearer ") else { return false; };
    use subtle::ConstantTimeEq;
    actual.as_bytes().ct_eq(expected.as_bytes()).into()
}
fn unauthorized() -> Response { (StatusCode::UNAUTHORIZED, "invalid bearer token").into_response() }

async fn submit_build(State(state): State<WorkerState>, headers: HeaderMap, body: Bytes) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    if crate::attestation::public_key_hex(state.attestation_key.as_bytes()).is_err() {
        return (StatusCode::SERVICE_UNAVAILABLE, "worker Ed25519 signing key is not configured").into_response();
    }
    if body.len() > state.max_upload_bytes { return (StatusCode::PAYLOAD_TOO_LARGE, "source package exceeds worker limit").into_response(); }
    let permit = match state.semaphore.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => return (StatusCode::TOO_MANY_REQUESTS, "worker is at its concurrent build limit").into_response(),
    };
    let job_id = Uuid::new_v4().to_string();
    if let Err(e) = tokio::fs::create_dir_all(&state.workspace_dir).await { return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(); }
    let workspace = match tempfile::tempdir_in(&state.workspace_dir) { Ok(v) => v, Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response() };
    let (config, graph) = match package::unpack_project_with_graph(&body, workspace.path()) { Ok(v) => v, Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response() };
    if !config.sandbox.enabled { return (StatusCode::FORBIDDEN, "remote workers require an enabled container sandbox").into_response(); }
    if state.require_vm_isolation && (!config.sandbox.vm_isolation || config.sandbox.disk_quota_mb.is_none()) {
        return (StatusCode::FORBIDDEN, "worker policy requires VM isolation and an explicit disk_quota_mb").into_response();
    }
    if !config.sandbox.image.as_deref().map(crate::sandbox::is_digest_pinned).unwrap_or(false) {
        return (StatusCode::BAD_REQUEST, "worker sandbox image must be pinned as image@sha256:<64-hex-digest>").into_response();
    }
    let (events, _) = broadcast::channel(128);
    let created_unix_seconds = unix_now();
    let job = Arc::new(Job { created_unix_seconds, events, history: std::sync::Mutex::new(Vec::new()), result: RwLock::new(None), attestation: RwLock::new(None) });
    state.jobs.write().await.insert(job_id.clone(), job.clone());
    if let Some(dir) = &state.persistence_dir {
        if let Err(error) = persist_job(dir, &job_id, &job).await {
            state.jobs.write().await.remove(&job_id);
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    }
    let persistence_dir = state.persistence_dir.clone();
    let persistence_id = job_id.clone();
    let executor = state.executor.clone();
    let attestation_key = (*state.attestation_key).clone();
    let worker_id = state.worker_id.clone();
    let job_for_task = job.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let _keep_workspace_alive = workspace;
        emit_event(&job_for_task, WorkerEvent { kind: "started".into(), message: "Build accepted by worker".into() });
        let (log_tx, mut log_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let job_for_logs = job_for_task.clone();
        let log_forwarder = tokio::spawn(async move {
            while let Some(message) = log_rx.recv().await {
                emit_event(&job_for_logs, WorkerEvent { kind: "log".into(), message });
            }
        });
        let result = if let Some(graph) = graph {
            executor.execute_graph_with_log_sender(&config, &graph, Some(log_tx)).await
        } else {
            executor.execute_with_log_sender(&config, Some(log_tx)).await
        };
        let _ = log_forwarder.await;
        match result {
            Ok(result) => {
                emit_event(&job_for_task, WorkerEvent { kind: "diagnostics".into(), message: serde_json::to_string(&result.diagnostics).unwrap_or_default() });
                if result.success {
                    if let Some(hash) = result.artifact_sha256.clone() {
                        let completed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
                        let artifacts = result.artifacts.iter().map(|a| crate::attestation::AttestedArtifact { name: a.name.clone(), sha256: a.sha256.clone() }).collect();
                        let attestation = crate::attestation::BuildAttestation { schema_version: 2, build_key: result.build_key.clone(),
                            artifact_sha256: hash, artifacts, worker_id: worker_id.clone(),
                            toolchain: result.toolchain.clone(), cache_hit: result.cache_hit, completed_unix_seconds: completed };
                        if let Ok(signed) = crate::attestation::sign(attestation, attestation_key.as_bytes()) { *job_for_task.attestation.write().await = Some(signed); }
                    }
                }
                *job_for_task.result.write().await = Some(result.clone());
                emit_event(&job_for_task, WorkerEvent { kind: "complete".into(), message: if result.success { "success" } else { "failed" }.into() });
                if let Some(dir) = &persistence_dir { let _ = persist_job(dir, &persistence_id, &job_for_task).await; }
            }
            Err(error) => {
                let result = BuildResult { success: false, artifacts: vec![], artifact_path: None, artifact_sha256: None, cache_hit: false,
                    build_key: String::new(), logs: error.to_string(), diagnostics: vec![], execution_time_ms: 0, toolchain: String::new() };
                *job_for_task.result.write().await = Some(result);
                emit_event(&job_for_task, WorkerEvent { kind: "error".into(), message: error.to_string() });
                if let Some(dir) = &persistence_dir { let _ = persist_job(dir, &persistence_id, &job_for_task).await; }
            }
        }
    });
    (StatusCode::ACCEPTED, Json(SubmitResponse { job_id })).into_response()
}

fn unix_now() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() }

async fn persist_job(dir: &std::path::Path, id: &str, job: &Arc<Job>) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tokio::fs::create_dir_all(dir).await?;
    let events = job.history.lock().map_err(|_| "job event history lock poisoned")?.clone();
    let record = PersistedJob { schema_version: 1, job_id: id.to_string(), created_unix_seconds: job.created_unix_seconds,
        events, result: job.result.read().await.clone(), attestation: job.attestation.read().await.clone() };
    let bytes = serde_json::to_vec_pretty(&record)?;
    let temp = dir.join(format!("job-{id}.{}.tmp", Uuid::new_v4()));
    tokio::fs::write(&temp, bytes).await?;
    tokio::fs::rename(temp, dir.join(format!("job-{id}.json"))).await?;
    Ok(())
}

fn emit_event(job: &Job, event: WorkerEvent) {
    if let Ok(mut history) = job.history.lock() { history.push(event.clone()); if history.len() > 20_000 { let excess = history.len() - 20_000; history.drain(0..excess); } }
    let _ = job.events.send(event);
}

async fn job_status(State(state): State<WorkerState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    let Some(job) = state.jobs.read().await.get(&id).cloned() else { return StatusCode::NOT_FOUND.into_response(); };
    let result = job.result.read().await.clone();
    let attestation = job.attestation.read().await.clone();
    Json(JobStatus { job_id: id, complete: result.is_some(), result, attestation }).into_response()
}

async fn job_events(State(state): State<WorkerState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    let Some(job) = state.jobs.read().await.get(&id).cloned() else { return StatusCode::NOT_FOUND.into_response(); };
    let mut receiver = job.events.subscribe();
    let history = job.history.lock().map(|items| items.clone()).unwrap_or_default();
    let stream = async_stream::stream! {
        for event in history {
            let terminal = event.kind == "complete" || event.kind == "error";
            yield Ok::<Event, Infallible>(Event::default().event(event.kind).data(event.message));
            if terminal { return; }
        }
        loop {
            match receiver.recv().await {
                Ok(event) => {
                    let terminal = event.kind == "complete" || event.kind == "error";
                    yield Ok::<Event, Infallible>(Event::default().event(event.kind).data(event.message));
                    if terminal { break; }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    yield Ok::<Event, Infallible>(Event::default().event("warning").data(format!("Skipped {skipped} log events")));
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")).into_response()
}

async fn download_artifact(State(state): State<WorkerState>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    let Some(job) = state.jobs.read().await.get(&id).cloned() else { return StatusCode::NOT_FOUND.into_response(); };
    let Some(result) = job.result.read().await.clone() else { return (StatusCode::CONFLICT, "build is not complete").into_response(); };
    if !result.success { return (StatusCode::CONFLICT, "build did not produce an artifact").into_response(); }
    let Some(path) = result.artifact_path else { return StatusCode::NOT_FOUND.into_response(); };
    match tokio::fs::read(path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response(),
        Err(e) => (StatusCode::NOT_FOUND, e.to_string()).into_response(),
    }
}

async fn download_named_artifact(State(state): State<WorkerState>, headers: HeaderMap, Path((id, name)): Path<(String, String)>) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    let Some(job) = state.jobs.read().await.get(&id).cloned() else { return StatusCode::NOT_FOUND.into_response(); };
    let Some(result) = job.result.read().await.clone() else { return (StatusCode::CONFLICT, "build is not complete").into_response(); };
    let Some(artifact) = result.artifacts.iter().find(|item| item.name == name) else { return StatusCode::NOT_FOUND.into_response(); };
    match tokio::fs::read(&artifact.path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response(),
        Err(error) => (StatusCode::NOT_FOUND, error.to_string()).into_response(),
    }
}

async fn cache_get(State(state): State<WorkerState>, headers: HeaderMap, Path(key): Path<String>) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) { return StatusCode::BAD_REQUEST.into_response(); }
    match tokio::fs::read(state.cache_dir.join(format!("{key}.blob"))).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}
async fn cache_put(State(state): State<WorkerState>, headers: HeaderMap, Path(key): Path<String>, body: Bytes) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) { return StatusCode::BAD_REQUEST.into_response(); }
    if crate::cache::hash_bytes(&body) != key { return (StatusCode::BAD_REQUEST, "cache blob digest does not match key").into_response(); }
    if let Err(e) = tokio::fs::create_dir_all(&state.cache_dir).await { return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(); }
    let destination = state.cache_dir.join(format!("{key}.blob"));
    let temporary = state.cache_dir.join(format!("{key}.{}.tmp", Uuid::new_v4()));
    if let Err(error) = tokio::fs::write(&temporary, body).await { return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(); }
    match tokio::fs::rename(&temporary, &destination).await {
        Ok(()) => StatusCode::CREATED.into_response(),
        Err(error) => {
            let _ = tokio::fs::remove_file(&temporary).await;
            // Concurrent writers may race to publish the same content-addressed
            // blob. Treat an already-published, digest-valid blob as success.
            match tokio::fs::read(&destination).await {
                Ok(existing) if crate::cache::hash_bytes(&existing) == key => StatusCode::OK.into_response(),
                _ => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
            }
        }
    }
}

async fn cache_index_get(State(state): State<WorkerState>, headers: HeaderMap, Path(key): Path<String>) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) { return StatusCode::BAD_REQUEST.into_response(); }
    match tokio::fs::read(state.cache_dir.join(format!("index-{key}.json"))).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/json")], bytes).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn cache_index_put(State(state): State<WorkerState>, headers: HeaderMap, Path(key): Path<String>, Json(index): Json<crate::cache::RemoteCacheIndex>) -> Response {
    if !authorized(&headers, &state.token) { return unauthorized(); }
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) || index.schema_version != 1
        || index.build_key != key || index.manifest.build_key != key || index.manifest.schema_version != 3 || index.manifest.artifacts.is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut artifact_names = std::collections::BTreeSet::new();
    if index.manifest.artifacts.first().map(|a| a.sha256.as_str()) != Some(index.manifest.artifact_sha256.as_str()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    for artifact in &index.manifest.artifacts {
        if !artifact_names.insert(artifact.file_name.clone()) || artifact.sha256.len() != 64 || !artifact.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || artifact.file_name.is_empty() || artifact.file_name.contains("..")
            || !artifact.file_name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
            return StatusCode::BAD_REQUEST.into_response();
        }
        if !state.cache_dir.join(format!("{}.blob", artifact.sha256)).is_file() {
            return (StatusCode::CONFLICT, "cache index references an artifact blob that has not been uploaded").into_response();
        }
    }
    if let Err(e) = tokio::fs::create_dir_all(&state.cache_dir).await { return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(); }
    let bytes = match serde_json::to_vec(&index) { Ok(v) => v, Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response() };
    let path = state.cache_dir.join(format!("index-{key}.json"));
    let temp = state.cache_dir.join(format!("index-{key}.{}.tmp", Uuid::new_v4()));
    if let Err(e) = tokio::fs::write(&temp, bytes).await { return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(); }
    match tokio::fs::rename(&temp, &path).await {
        Ok(()) => StatusCode::CREATED.into_response(),
        Err(error) => {
            let _ = tokio::fs::remove_file(&temp).await;
            match tokio::fs::read(&path).await.and_then(|bytes| serde_json::from_slice::<crate::cache::RemoteCacheIndex>(&bytes)
                .map_err(|parse_error| std::io::Error::new(std::io::ErrorKind::InvalidData, parse_error))) {
                Ok(existing) if existing.build_key == index.build_key && existing.manifest.build_key == index.manifest.build_key && existing.manifest.artifacts.len() == index.manifest.artifacts.len() && existing.manifest.artifacts.iter().zip(index.manifest.artifacts.iter()).all(|(a, b)| a.file_name == b.file_name && a.sha256 == b.sha256) => StatusCode::OK.into_response(),
                _ => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
            }
        }
    }
}

#[derive(Clone)]
pub struct RemoteBuildClient { base_url: String, token: String, attestation_key: Option<String>, client: reqwest::Client }
impl RemoteBuildClient {
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let parsed = reqwest::Url::parse(&base_url)?;
        let local_http = parsed.scheme() == "http" && matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
        if parsed.scheme() != "https" && !local_http { return Err("Remote worker URLs must use HTTPS (HTTP is allowed only for loopback testing)".into()); }
        Ok(Self { base_url, token: token.into(), attestation_key: None, client: reqwest::Client::builder().https_only(!local_http).build()? })
    }
    /// Configure the trusted Ed25519 public key as 64 hexadecimal characters.
    pub fn with_attestation_public_key(mut self, key: impl Into<String>) -> Self { self.attestation_key = Some(key.into()); self }
    /// Backwards-compatible method name; the value is now a public key, never a shared secret.
    pub fn with_attestation_key(self, key: impl Into<String>) -> Self { self.with_attestation_public_key(key) }
    pub async fn submit(&self, config: &crate::CloudBuildConfig) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let package = package::pack_project(config)?;
        self.submit_package(package).await
    }
    pub async fn submit_graph(&self, config: &crate::CloudBuildConfig, graph: &crate::build_graph::BuildGraph) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let package = package::pack_project_with_graph(config, graph)?;
        self.submit_package(package).await
    }
    async fn submit_package(&self, package: Vec<u8>) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let response = self.client.post(format!("{}/v1/builds", self.base_url)).bearer_auth(&self.token)
            .header("content-type", "application/x-tar").body(package).send().await?.error_for_status()?;
        Ok(response.json::<SubmitResponse>().await?.job_id)
    }
    pub async fn status(&self, job_id: &str) -> Result<JobStatus, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.client.get(format!("{}/v1/builds/{job_id}", self.base_url)).bearer_auth(&self.token).send().await?.error_for_status()?.json().await?)
    }
    pub async fn worker_info(&self) -> Result<WorkerInfo, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.client.get(format!("{}/v1/worker", self.base_url)).bearer_auth(&self.token)
            .send().await?.error_for_status()?.json().await?)
    }
    pub async fn health(&self) -> Result<WorkerHealth, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.client.get(format!("{}/v1/health", self.base_url)).send().await?.error_for_status()?.json().await?)
    }
    pub async fn events(&self, job_id: &str) -> Result<reqwest::Response, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.client.get(format!("{}/v1/builds/{job_id}/events", self.base_url)).bearer_auth(&self.token).send().await?.error_for_status()?)
    }
    pub async fn download_artifact(&self, job_id: &str, destination: &std::path::Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let bytes = self.client.get(format!("{}/v1/builds/{job_id}/artifact", self.base_url)).bearer_auth(&self.token).send().await?.error_for_status()?.bytes().await?;
        if let Some(parent) = destination.parent() { tokio::fs::create_dir_all(parent).await?; }
        tokio::fs::write(destination, bytes).await?;
        let status = self.status(job_id).await?;
        if let Some(expected) = status.result.and_then(|r| r.artifact_sha256) {
            let actual = crate::cache::hash_file(destination)?;
            if actual != expected { let _ = tokio::fs::remove_file(destination).await; return Err("Downloaded artifact SHA-256 does not match worker result".into()); }
        }
        Ok(())
    }
    /// Verify the worker's Ed25519 signature and the complete artifact list
    /// before downloading any artifact bytes.
    pub async fn download_attested_artifacts(&self, job_id: &str, destination_dir: &std::path::Path)
        -> Result<Vec<std::path::PathBuf>, Box<dyn std::error::Error + Send + Sync>> {
        let status = self.status(job_id).await?;
        let result = status.result.as_ref().ok_or("Build result is not available yet")?;
        let signed = status.attestation.as_ref().ok_or("Worker did not provide a signed attestation")?;
        self.verify_attestation(signed).map_err(|e| format!("Attestation verification failed: {e}"))?;
        if signed.attestation.build_key != result.build_key || result.artifact_sha256.as_deref() != Some(signed.attestation.artifact_sha256.as_str()) {
            return Err("Attestation build key or primary artifact digest does not match the job result".into());
        }
        let mut attested: Vec<(String, String)> = signed.attestation.artifacts.iter().map(|a| (a.name.clone(), a.sha256.clone())).collect();
        let mut reported: Vec<(String, String)> = result.artifacts.iter().map(|a| (a.name.clone(), a.sha256.clone())).collect();
        attested.sort(); reported.sort();
        if attested != reported { return Err("Attested artifact list does not match the worker build result".into()); }
        self.download_artifacts(job_id, destination_dir).await
    }

    pub async fn download_artifacts(&self, job_id: &str, destination_dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>, Box<dyn std::error::Error + Send + Sync>> {
        let status = self.status(job_id).await?;
        let result = status.result.ok_or("Build result is not available yet")?;
        if !result.success { return Err("Remote build failed; there are no artifacts to download".into()); }
        tokio::fs::create_dir_all(destination_dir).await?;
        let mut paths = Vec::new();
        for artifact in result.artifacts {
            let safe: String = artifact.name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
            let extension = artifact.path.extension().and_then(|v| v.to_str()).unwrap_or("bin");
            let path = destination_dir.join(format!("{safe}.{extension}"));
            let bytes = self.client.get(format!("{}/v1/builds/{job_id}/artifacts/{}", self.base_url, artifact.name))
                .bearer_auth(&self.token).send().await?.error_for_status()?.bytes().await?;
            if crate::cache::hash_bytes(&bytes) != artifact.sha256 { return Err(format!("Artifact hash mismatch for {}", artifact.name).into()); }
            tokio::fs::write(&path, bytes).await?;
            paths.push(path);
        }
        Ok(paths)
    }
    pub async fn upload_cache_index(&self, index: &crate::cache::RemoteCacheIndex)
        -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let key = &index.build_key;
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) || index.schema_version != 1
            || index.manifest.build_key.as_str() != key.as_str() || index.manifest.schema_version != 3 || index.manifest.artifacts.is_empty() {
            return Err("Invalid remote cache index metadata".into());
        }
        self.client.put(format!("{}/v1/cache/index/{key}", self.base_url)).bearer_auth(&self.token)
            .json(index).send().await?.error_for_status()?;
        Ok(())
    }

    pub async fn download_cache_index(&self, build_key: &str)
        -> Result<Option<crate::cache::RemoteCacheIndex>, Box<dyn std::error::Error + Send + Sync>> {
        if build_key.len() != 64 || !build_key.bytes().all(|b| b.is_ascii_hexdigit()) { return Err("Invalid build cache key".into()); }
        let response = self.client.get(format!("{}/v1/cache/index/{build_key}", self.base_url)).bearer_auth(&self.token).send().await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND { return Ok(None); }
        let index: crate::cache::RemoteCacheIndex = response.error_for_status()?.json().await?;
        if index.schema_version != 1 || index.build_key != build_key || index.manifest.build_key != build_key
            || index.manifest.schema_version != 3 || index.manifest.artifacts.is_empty() {
            return Err("Remote cache index failed metadata validation".into());
        }
        Ok(Some(index))
    }

    pub fn verify_attestation(&self, signed: &crate::attestation::SignedAttestation) -> Result<(), String> {
        let key = self.attestation_key.as_deref().ok_or("No worker attestation public key configured")?;
        crate::attestation::verify(signed, key.as_bytes())
    }
    pub async fn upload_cache_blob(&self, key: &str, bytes: Vec<u8>) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if crate::cache::hash_bytes(&bytes) != key { return Err("Cache blob key must be the SHA-256 digest of its contents".into()); }
        self.client.put(format!("{}/v1/cache/{key}", self.base_url)).bearer_auth(&self.token).body(bytes).send().await?.error_for_status()?;
        Ok(())
    }
    pub async fn download_cache_blob(&self, key: &str) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
        let response = self.client.get(format!("{}/v1/cache/{key}", self.base_url)).bearer_auth(&self.token).send().await?;
        if response.status().as_u16() == 404 { return Ok(None); }
        let bytes = response.error_for_status()?.bytes().await?.to_vec();
        if crate::cache::hash_bytes(&bytes) != key { return Err("Remote cache blob failed SHA-256 verification".into()); }
        Ok(Some(bytes))
    }
}


/// A small coordinator-side worker pool. It discovers live workers through the
/// authenticated /v1/worker endpoint and places each new job on the least-loaded
/// worker. It intentionally does not retry an ambiguous POST failure because a
/// worker may have accepted the job before the network connection was lost.
#[derive(Clone)]
pub struct RemoteBuildPool {
    workers: Vec<RemoteBuildClient>,
    tie_breaker: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

pub struct RemoteJobHandle {
    pub worker_id: String,
    pub job_id: String,
    client: RemoteBuildClient,
}

impl RemoteJobHandle {
    pub async fn status(&self) -> Result<JobStatus, Box<dyn std::error::Error + Send + Sync>> {
        self.client.status(&self.job_id).await
    }
    pub async fn events(&self) -> Result<reqwest::Response, Box<dyn std::error::Error + Send + Sync>> {
        self.client.events(&self.job_id).await
    }
    pub async fn download_attested_artifacts(&self, destination: &std::path::Path)
        -> Result<Vec<std::path::PathBuf>, Box<dyn std::error::Error + Send + Sync>> {
        self.client.download_attested_artifacts(&self.job_id, destination).await
    }
}

impl RemoteBuildPool {
    pub fn new(workers: Vec<RemoteBuildClient>) -> Result<Self, String> {
        if workers.is_empty() { return Err("Remote build pool requires at least one worker".into()); }
        Ok(Self { workers, tie_breaker: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)) })
    }

    async fn choose_worker(&self, request_requires_vm: bool) -> Result<(RemoteBuildClient, WorkerInfo), Box<dyn std::error::Error + Send + Sync>> {
        let start = self.tie_breaker.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % self.workers.len();
        let mut candidates: Vec<(usize, WorkerInfo)> = Vec::new();
        let mut failures = Vec::new();
        for offset in 0..self.workers.len() {
            let index = (start + offset) % self.workers.len();
            match self.workers[index].worker_info().await {
                Ok(info) if info.capacity > 0 && info.active_jobs < info.capacity && (!info.vm_isolation_required || request_requires_vm) => candidates.push((index, info)),
                Ok(info) if info.vm_isolation_required && !request_requires_vm => failures.push(format!("{} requires VM isolation but this build request does not enable it", info.worker_id)),
                Ok(info) => failures.push(format!("{} is at capacity ({}/{})", info.worker_id, info.active_jobs, info.capacity)),
                Err(error) => failures.push(format!("worker {index} unavailable: {error}")),
            }
        }
        candidates.sort_by(|(left_index, left), (right_index, right)| {
            let left_load = (left.active_jobs as u128) * (right.capacity as u128);
            let right_load = (right.active_jobs as u128) * (left.capacity as u128);
            left_load.cmp(&right_load).then_with(|| {
                let left_rank = (*left_index + self.workers.len() - start) % self.workers.len();
                let right_rank = (*right_index + self.workers.len() - start) % self.workers.len();
                left_rank.cmp(&right_rank)
            })
        });
        let Some((index, info)) = candidates.into_iter().next() else {
            return Err(format!("No available remote build workers: {}", failures.join("; ")).into());
        };
        Ok((self.workers[index].clone(), info))
    }

    pub async fn submit(&self, config: &crate::CloudBuildConfig)
        -> Result<RemoteJobHandle, Box<dyn std::error::Error + Send + Sync>> {
        let package = package::pack_project(config)?;
        self.submit_package(package, config.sandbox.vm_isolation).await
    }

    pub async fn submit_graph(&self, config: &crate::CloudBuildConfig, graph: &crate::build_graph::BuildGraph)
        -> Result<RemoteJobHandle, Box<dyn std::error::Error + Send + Sync>> {
        let package = package::pack_project_with_graph(config, graph)?;
        self.submit_package(package, config.sandbox.vm_isolation).await
    }

    async fn submit_package(&self, package: Vec<u8>, request_requires_vm: bool)
        -> Result<RemoteJobHandle, Box<dyn std::error::Error + Send + Sync>> {
        let (client, info) = self.choose_worker(request_requires_vm).await?;
        let job_id = client.submit_package(package).await?;
        Ok(RemoteJobHandle { worker_id: info.worker_id, job_id, client })
    }
}

#[cfg(test)]
mod remote_protocol_tests {
    use super::*;

    async fn start_test_worker(temp: &tempfile::TempDir) -> (String, tokio::task::JoinHandle<()>) {
        let executor = LocalExecutor::new(temp.path().join("cache"), temp.path().join("artifacts"));
        let state = WorkerState::new(executor, "integration-test-token-0123456789", temp.path().join("cache"), temp.path().join("workspaces"))
            .with_signing_key(hex::encode([11u8; 32]))
            .with_worker_id("integration-worker")
            .with_require_vm_isolation(false)
            .with_max_concurrent(3);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { let _ = axum::serve(listener, worker_router(state)).await; });
        (format!("http://{address}"), server)
    }

    #[tokio::test]
    async fn worker_health_auth_and_remote_cache_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let (url, server) = start_test_worker(&temp).await;
        let client = RemoteBuildClient::new(url.clone(), "integration-test-token-0123456789").unwrap();
        let health = client.health().await.unwrap();
        assert_eq!(health.status, "ok");
        let info = client.worker_info().await.unwrap();
        assert_eq!(info.worker_id, "integration-worker");
        assert_eq!(info.capacity, 3);
        assert_eq!(info.active_jobs, 0);

        let payload = b"verified remote cache integration payload".to_vec();
        let key = crate::cache::hash_bytes(&payload);
        client.upload_cache_blob(&key, payload.clone()).await.unwrap();
        assert_eq!(client.download_cache_blob(&key).await.unwrap().unwrap(), payload);
        let build_key = crate::cache::hash_bytes(b"integration build key");
        let index = crate::cache::RemoteCacheIndex { schema_version: 1, build_key: build_key.clone(), manifest: crate::BuildManifest {
            schema_version: 3, build_key: build_key.clone(), target_architecture: "x86_64-unknown-linux-gnu".into(),
            language_plugin: "c".into(), optimization_level: 0, toolchain: "clang test".into(), artifact_sha256: key.clone(),
            artifacts: vec![crate::ArtifactManifest { name: "probe".into(), file_name: "probe.so".into(), sha256: key.clone() }],
        }};
        client.upload_cache_index(&index).await.unwrap();
        let restored = client.download_cache_index(&build_key).await.unwrap().unwrap();
        assert_eq!(restored.manifest.artifacts[0].sha256, key);

        let wrong_credentials = RemoteBuildClient::new(url.clone(), "incorrect-token-that-is-long-enough").unwrap();
        assert!(wrong_credentials.worker_info().await.is_err());
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn concurrent_cache_blob_uploads_are_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let (url, server) = start_test_worker(&temp).await;
        let client = RemoteBuildClient::new(url.clone(), "integration-test-token-0123456789").unwrap();
        let payload = b"same content uploaded concurrently".to_vec();
        let key = crate::cache::hash_bytes(&payload);
        let mut uploads = tokio::task::JoinSet::new();
        for _ in 0..12 {
            let client = client.clone();
            let payload = payload.clone();
            let key = key.clone();
            uploads.spawn(async move { client.upload_cache_blob(&key, payload).await });
        }
        while let Some(result) = uploads.join_next().await { result.unwrap().unwrap(); }
        assert_eq!(client.download_cache_blob(&key).await.unwrap().unwrap(), payload);
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn remote_cache_blob_survives_worker_restart() {
        let temp = tempfile::tempdir().unwrap();
        let (url, server) = start_test_worker(&temp).await;
        let client = RemoteBuildClient::new(url.clone(), "integration-test-token-0123456789").unwrap();
        let payload = b"persisted cache payload".to_vec();
        let key = crate::cache::hash_bytes(&payload);
        client.upload_cache_blob(&key, payload.clone()).await.unwrap();
        server.abort();
        let _ = server.await;
        let (url, server) = start_test_worker(&temp).await;
        let restarted = RemoteBuildClient::new(url.clone(), "integration-test-token-0123456789").unwrap();
        assert_eq!(restarted.download_cache_blob(&key).await.unwrap().unwrap(), payload);
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn worker_pool_rotates_equal_load_across_workers() {
        let temp_a = tempfile::tempdir().unwrap();
        let temp_b = tempfile::tempdir().unwrap();
        let state_a = WorkerState::new(LocalExecutor::new(temp_a.path().join("cache"), temp_a.path().join("artifacts")),
            "integration-test-token-0123456789", temp_a.path().join("cache"), temp_a.path().join("workspaces"))
            .with_signing_key(hex::encode([21u8; 32])).with_worker_id("worker-a").with_require_vm_isolation(false);
        let state_b = WorkerState::new(LocalExecutor::new(temp_b.path().join("cache"), temp_b.path().join("artifacts")),
            "integration-test-token-0123456789", temp_b.path().join("cache"), temp_b.path().join("workspaces"))
            .with_signing_key(hex::encode([22u8; 32])).with_worker_id("worker-b").with_require_vm_isolation(false);
        let listener_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address_a = listener_a.local_addr().unwrap();
        let address_b = listener_b.local_addr().unwrap();
        let server_a = tokio::spawn(async move { let _ = axum::serve(listener_a, worker_router(state_a)).await; });
        let server_b = tokio::spawn(async move { let _ = axum::serve(listener_b, worker_router(state_b)).await; });
        let client_a = RemoteBuildClient::new(format!("http://{address_a}"), "integration-test-token-0123456789").unwrap();
        let client_b = RemoteBuildClient::new(format!("http://{address_b}"), "integration-test-token-0123456789").unwrap();
        let pool = RemoteBuildPool::new(vec![client_a, client_b]).unwrap();
        let (_, first) = pool.choose_worker(false).await.unwrap();
        let (_, second) = pool.choose_worker(false).await.unwrap();
        assert_ne!(first.worker_id, second.worker_id);
        server_a.abort();
        server_b.abort();
        let _ = server_a.await;
        let _ = server_b.await;
    }

    #[tokio::test]
    async fn worker_pool_filters_workers_that_require_vm_isolation() {
        let temp = tempfile::tempdir().unwrap();
        let executor = LocalExecutor::new(temp.path().join("cache"), temp.path().join("artifacts"));
        let state = WorkerState::new(executor, "integration-test-token-0123456789", temp.path().join("cache"), temp.path().join("workspaces"))
            .with_signing_key(hex::encode([12u8; 32])).with_worker_id("vm-worker").with_require_vm_isolation(true);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { let _ = axum::serve(listener, worker_router(state)).await; });
        let client = RemoteBuildClient::new(format!("http://{address}"), "integration-test-token-0123456789").unwrap();
        let pool = RemoteBuildPool::new(vec![client]).unwrap();
        assert!(pool.choose_worker(false).await.is_err());
        assert!(pool.choose_worker(true).await.is_ok());
        server.abort();
        let _ = server.await;
    }

    #[test]
    fn remote_pool_rejects_an_empty_worker_list() {
        assert!(RemoteBuildPool::new(Vec::new()).is_err());
    }
}
