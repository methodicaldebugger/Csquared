//! Opt-in end-to-end test against a real VM-isolated remote worker.
//!
//! Required environment variables:
//! CSQUARED_E2E_WORKER_URL, CSQUARED_E2E_TOKEN, CSQUARED_E2E_PUBLIC_KEY,
//! CSQUARED_E2E_SANDBOX_IMAGE (digest-pinned), CSQUARED_E2E_TARGET.
//! Run with: cargo test --test remote_worker_e2e -- --ignored --nocapture
use csquared_plugin_cloud_builds::{remote::{RemoteBuildClient, RemoteBuildPool}, sandbox::SandboxPolicy, CloudBuildConfig};
use std::{collections::BTreeMap, time::Duration};

#[tokio::test]
#[ignore = "requires a live Kata/VM-isolated worker with a pinned C toolchain image"]
async fn submits_build_verifies_attestation_and_downloads_artifact() {
    let url = std::env::var("CSQUARED_E2E_WORKER_URL").expect("CSQUARED_E2E_WORKER_URL");
    let token = std::env::var("CSQUARED_E2E_TOKEN").expect("CSQUARED_E2E_TOKEN");
    let public_key = std::env::var("CSQUARED_E2E_PUBLIC_KEY").expect("CSQUARED_E2E_PUBLIC_KEY");
    let image = std::env::var("CSQUARED_E2E_SANDBOX_IMAGE").expect("CSQUARED_E2E_SANDBOX_IMAGE");
    let target = std::env::var("CSQUARED_E2E_TARGET").unwrap_or_else(|_| "x86_64-unknown-linux-gnu".into());
    assert!(csquared_plugin_cloud_builds::sandbox::is_digest_pinned(&image));

    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("probe.c"), "int CSQUARED_probe(void) { return 42; }\n").unwrap();
    let config = CloudBuildConfig {
        target_architecture: target,
        language_plugin: "c".into(),
        source_path: source.path().to_path_buf(),
        optimization_level: 2,
        timeout_seconds: Some(300),
        environment: BTreeMap::new(),
        sandbox: SandboxPolicy { enabled: true, image: Some(image), vm_isolation: true, disk_quota_mb: Some(1024), ..Default::default() },
        artifact_targets: Vec::new(),
    };
    let client = RemoteBuildClient::new(url, token).unwrap().with_attestation_public_key(public_key);
    let pool = RemoteBuildPool::new(vec![client]).unwrap();
    let job = pool.submit(&config).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
    loop {
        let status = job.status().await.unwrap();
        if status.complete {
            let result = status.result.expect("completed job must include a result");
            assert!(result.success, "remote build failed: {}", result.logs);
            let destination = tempfile::tempdir().unwrap();
            let files = job.download_attested_artifacts(destination.path()).await.unwrap();
            assert!(!files.is_empty());
            for file in files { assert!(file.is_file()); }
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "remote build timed out");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
