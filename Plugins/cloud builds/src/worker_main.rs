use csquared_plugin_cloud_builds::{executor::LocalExecutor, remote::{worker_router, WorkerState}};
use std::{env, path::PathBuf};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let token = env::var("CSQUARED_WORKER_TOKEN").map_err(|_| "CSQUARED_WORKER_TOKEN must be configured")?;
    if token.len() < 32 { return Err("CSQUARED_WORKER_TOKEN must be at least 32 characters".into()); }
    let attestation_key = env::var("CSQUARED_WORKER_SIGNING_KEY").or_else(|_| env::var("CSQUARED_WORKER_ATTESTATION_KEY"))
        .map_err(|_| "CSQUARED_WORKER_SIGNING_KEY must be configured (64 hex characters or 32 raw bytes)")?;
    if attestation_key.len() != 64 && attestation_key.as_bytes().len() != 32 { return Err("CSQUARED_WORKER_SIGNING_KEY must be a 32-byte Ed25519 seed, preferably 64 hex characters".into()); }
    let public_key = csquared_plugin_cloud_builds::attestation::public_key_hex(attestation_key.as_bytes())?;
    eprintln!("Worker Ed25519 attestation public key (provision this out-of-band): {public_key}");
    let bind = env::var("CSQUARED_WORKER_BIND").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let cache_dir = PathBuf::from(env::var("CSQUARED_WORKER_CACHE").unwrap_or_else(|_| "worker-cache".into()));
    let artifacts = PathBuf::from(env::var("CSQUARED_WORKER_ARTIFACTS").unwrap_or_else(|_| "worker-artifacts".into()));
    let workspaces = PathBuf::from(env::var("CSQUARED_WORKER_WORKSPACES").unwrap_or_else(|_| "worker-workspaces".into()));
    let jobs_dir = PathBuf::from(env::var("CSQUARED_WORKER_JOBS").unwrap_or_else(|_| "worker-jobs".into()));
    let retention = env::var("CSQUARED_WORKER_JOB_RETENTION_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(7 * 24 * 60 * 60);
    let require_vm = env::var("CSQUARED_WORKER_REQUIRE_VM").map(|v| v != "0" && !v.eq_ignore_ascii_case("false")).unwrap_or(true);
    let worker_id = env::var("CSQUARED_WORKER_ID").unwrap_or_else(|_| format!("worker-{}", std::process::id()));
    let max_concurrent = env::var("CSQUARED_WORKER_MAX_CONCURRENT").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(2).max(1);
    if require_vm && env::var("CSQUARED_DISK_QUOTA_HELPER").is_err() {
        return Err("CSQUARED_WORKER_REQUIRE_VM is enabled but CSQUARED_DISK_QUOTA_HELPER is not configured".into());
    }
    tokio::fs::create_dir_all(&jobs_dir).await?;
    tokio::fs::create_dir_all(&artifacts).await?;
    tokio::fs::create_dir_all(&cache_dir).await?;
    tokio::fs::create_dir_all(&workspaces).await?;
    let mut executor = LocalExecutor::new(cache_dir.clone(), artifacts.clone());
    if let (Ok(url), Ok(cache_token)) = (env::var("CSQUARED_REMOTE_CACHE_URL"), env::var("CSQUARED_REMOTE_CACHE_TOKEN")) {
        executor = executor.with_remote_cache(url, cache_token);
    }
    let tenant_tokens = env::var("CSQUARED_WORKER_TENANT_TOKENS_JSON").ok()
        .map(|value| serde_json::from_str::<std::collections::HashMap<String, String>>(&value))
        .transpose()?.unwrap_or_default();
    let cpu_slots = env::var("CSQUARED_WORKER_CPU_SLOTS").ok().and_then(|v| v.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|v| v.get()).unwrap_or(1));
    let memory_mb = env::var("CSQUARED_WORKER_MEMORY_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let toolchains = env::var("CSQUARED_WORKER_TOOLCHAINS").unwrap_or_default().split(',')
        .filter(|v| !v.trim().is_empty()).map(|v| v.trim().to_ascii_lowercase()).collect();
    let labels = env::var("CSQUARED_WORKER_LABELS").unwrap_or_default().split(',')
        .filter(|v| !v.trim().is_empty()).map(|v| v.trim().to_string()).collect();
    let state = WorkerState::new(executor, token, cache_dir.clone(), workspaces.clone())
        .with_signing_key(attestation_key).with_persistence_dir(jobs_dir).with_job_retention(retention)
        .with_require_vm_isolation(require_vm).with_worker_id(worker_id).with_max_concurrent(max_concurrent)
        .with_resources(cpu_slots, memory_mb, toolchains, labels).with_tenant_tokens(tenant_tokens);
    state.restore_persisted_jobs().await?;
    state.clone().start_garbage_collector();
    let app = worker_router(state);
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    eprintln!("csquared Cloud Build worker '{}' listening on {bind} (capacity {max_concurrent}); deploy behind TLS/reverse proxy", env::var("CSQUARED_WORKER_ID").unwrap_or_else(|_| format!("worker-{}", std::process::id())));
    axum::serve(listener, app).await?;
    Ok(())
}
