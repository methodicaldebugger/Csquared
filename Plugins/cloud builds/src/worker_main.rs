use fusion_plugin_cloud_builds::{executor::LocalExecutor, remote::{worker_router, WorkerState}};
use std::{env, path::PathBuf};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let token = env::var("FUSION_WORKER_TOKEN").map_err(|_| "FUSION_WORKER_TOKEN must be configured")?;
    if token.len() < 32 { return Err("FUSION_WORKER_TOKEN must be at least 32 characters".into()); }
    let attestation_key = env::var("FUSION_WORKER_ATTESTATION_KEY").map_err(|_| "FUSION_WORKER_ATTESTATION_KEY must be configured")?;
    if attestation_key.len() < 32 { return Err("FUSION_WORKER_ATTESTATION_KEY must be at least 32 characters".into()); }
    let bind = env::var("FUSION_WORKER_BIND").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let cache_dir = PathBuf::from(env::var("FUSION_WORKER_CACHE").unwrap_or_else(|_| "worker-cache".into()));
    let artifacts = PathBuf::from(env::var("FUSION_WORKER_ARTIFACTS").unwrap_or_else(|_| "worker-artifacts".into()));
    let workspaces = PathBuf::from(env::var("FUSION_WORKER_WORKSPACES").unwrap_or_else(|_| "worker-workspaces".into()));
    tokio::fs::create_dir_all(&artifacts).await?;
    tokio::fs::create_dir_all(&cache_dir).await?;
    tokio::fs::create_dir_all(&workspaces).await?;
    let executor = LocalExecutor::new(cache_dir.clone(), artifacts.clone());
    let app = worker_router(WorkerState::new(executor, token, cache_dir.clone(), workspaces.clone()).with_attestation_key(attestation_key));
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    eprintln!("Fusion Cloud Build worker listening on {bind}; deploy behind TLS/reverse proxy");
    axum::serve(listener, app).await?;
    Ok(())
}
