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
}
struct Job {
    events: broadcast::Sender<WorkerEvent>,
    history: std::sync::Mutex<Vec<WorkerEvent>>,
    result: RwLock<Option<BuildResult>>,
    attestation: RwLock<Option<crate::attestation::SignedAttestation>>,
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
            cache_dir: cache_dir.into(), workspace_dir: workspace_dir.into(), max_upload_bytes: 256 * 1024 * 1024, semaphore: Arc::new(tokio::sync::Semaphore::new(2)) }
    }
    pub fn with_upload_limit(mut self, bytes: usize) -> Self { self.max_upload_bytes = bytes; self }
    pub fn with_attestation_key(mut self, key: impl Into<String>) -> Self { self.attestation_key = Arc::new(key.into()); self }
    pub fn with_max_concurrent(mut self, count: usize) -> Self { self.semaphore = Arc::new(tokio::sync::Semaphore::new(count.max(1))); self }
}

pub fn worker_router(state: WorkerState) -> Router {
    let upload_limit = state.max_upload_bytes;
    Router::new()
        .route("/v1/builds", post(submit_build))
        .route("/v1/builds/:id", get(job_status))
        .route("/v1/builds/:id/events", get(job_events))
        .route("/v1/builds/:id/artifact", get(download_artifact))
        .route("/v1/builds/:id/artifacts/:name", get(download_named_artifact))
        .route("/v1/cache/:key", get(cache_get).put(cache_put))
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
    if body.len() > state.max_upload_bytes { return (StatusCode::PAYLOAD_TOO_LARGE, "source package exceeds worker limit").into_response(); }
    let permit = match state.semaphore.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => return (StatusCode::TOO_MANY_REQUESTS, "worker is at its concurrent build limit").into_response(),
    };
    let job_id = Uuid::new_v4().to_string();
    if let Err(e) = tokio::fs::create_dir_all(&state.workspace_dir).await { return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(); }
    let workspace = match tempfile::tempdir_in(&state.workspace_dir) { Ok(v) => v, Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response() };
    let config = match package::unpack_project(&body, workspace.path()) { Ok(v) => v, Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response() };
    if !config.sandbox.enabled { return (StatusCode::FORBIDDEN, "remote workers require an enabled container sandbox").into_response(); }
    if !config.sandbox.image.as_deref().unwrap_or_default().contains("@sha256:") { return (StatusCode::BAD_REQUEST, "worker sandbox image must be pinned by sha256 digest").into_response(); }
    let (events, _) = broadcast::channel(128);
    let job = Arc::new(Job { events, history: std::sync::Mutex::new(Vec::new()), result: RwLock::new(None), attestation: RwLock::new(None) });
    state.jobs.write().await.insert(job_id.clone(), job.clone());
    let executor = state.executor.clone();
    let attestation_key = (*state.attestation_key).clone();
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
        let result = executor.execute_with_log_sender(&config, Some(log_tx)).await;
        let _ = log_forwarder.await;
        match result {
            Ok(result) => {
                emit_event(&job_for_task, WorkerEvent { kind: "diagnostics".into(), message: serde_json::to_string(&result.diagnostics).unwrap_or_default() });
                if result.success {
                    if let Some(hash) = result.artifact_sha256.clone() {
                        let completed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
                        let attestation = crate::attestation::BuildAttestation { schema_version: 1, build_key: result.build_key.clone(),
                            artifact_sha256: hash, worker_id: std::env::var("FUSION_WORKER_ID").unwrap_or_else(|_| "unidentified-worker".into()),
                            toolchain: result.toolchain.clone(), completed_unix_seconds: completed };
                        if let Ok(signed) = crate::attestation::sign(attestation, attestation_key.as_bytes()) { *job_for_task.attestation.write().await = Some(signed); }
                    }
                }
                *job_for_task.result.write().await = Some(result.clone());
                emit_event(&job_for_task, WorkerEvent { kind: "complete".into(), message: if result.success { "success" } else { "failed" }.into() });
            }
            Err(error) => {
                let result = BuildResult { success: false, artifacts: vec![], artifact_path: None, artifact_sha256: None, cache_hit: false,
                    build_key: String::new(), logs: error.to_string(), diagnostics: vec![], execution_time_ms: 0, toolchain: String::new() };
                *job_for_task.result.write().await = Some(result);
                emit_event(&job_for_task, WorkerEvent { kind: "error".into(), message: error.to_string() });
            }
        }
    });
    (StatusCode::ACCEPTED, Json(SubmitResponse { job_id })).into_response()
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
    match tokio::fs::write(state.cache_dir.join(format!("{key}.blob")), body).await {
        Ok(()) => StatusCode::CREATED.into_response(), Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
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
    pub fn with_attestation_key(mut self, key: impl Into<String>) -> Self { self.attestation_key = Some(key.into()); self }
    pub async fn submit(&self, config: &crate::CloudBuildConfig) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let package = package::pack_project(config)?;
        let response = self.client.post(format!("{}/v1/builds", self.base_url)).bearer_auth(&self.token)
            .header("content-type", "application/x-tar").body(package).send().await?.error_for_status()?;
        Ok(response.json::<SubmitResponse>().await?.job_id)
    }
    pub async fn status(&self, job_id: &str) -> Result<JobStatus, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.client.get(format!("{}/v1/builds/{job_id}", self.base_url)).bearer_auth(&self.token).send().await?.error_for_status()?.json().await?)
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
    pub fn verify_attestation(&self, signed: &crate::attestation::SignedAttestation) -> Result<(), String> {
        let key = self.attestation_key.as_deref().ok_or("No worker attestation verification key configured")?;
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
