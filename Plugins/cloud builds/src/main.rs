use clap::Parser;
use csquared_plugin_cloud_builds::{cli::CloudBuildCli, executor::LocalExecutor, CloudBuildConfig};
use std::collections::BTreeMap;

#[tokio::main]
async fn main() {
    let cli = CloudBuildCli::parse();
    let config = CloudBuildConfig {
        target_architecture: cli.target,
        language_plugin: cli.language,
        source_path: cli.path,
        optimization_level: cli.optimization,
        timeout_seconds: Some(cli.timeout),
        environment: BTreeMap::new(),
        sandbox: csquared_plugin_cloud_builds::sandbox::SandboxPolicy {
            enabled: cli.sandbox_image.is_some(), image: cli.sandbox_image,
            vm_isolation: cli.vm_isolation, disk_quota_mb: cli.disk_quota_mb, ..Default::default()
        },
        artifact_targets: cli.artifact_targets,
    };
    let executor = LocalExecutor {
        cache_dir: cli.cache_dir,
        artifact_dir: cli.artifact_dir,
        default_timeout_seconds: cli.timeout,
        remote_cache: std::env::var("CSQUARED_REMOTE_CACHE_URL").ok().zip(std::env::var("CSQUARED_REMOTE_CACHE_TOKEN").ok())
            .map(|(base_url, token)| csquared_plugin_cloud_builds::cache::RemoteCacheConfig { base_url, token }),
    };
    let result = if let Some(graph_path) = cli.graph {
        match tokio::fs::read(&graph_path).await {
            Ok(bytes) => match serde_json::from_slice::<csquared_plugin_cloud_builds::build_graph::BuildGraph>(&bytes) {
                Ok(graph) => executor.execute_graph(&config, &graph).await,
                Err(error) => { eprintln!("invalid build graph: {error}"); std::process::exit(2); }
            },
            Err(error) => { eprintln!("could not read build graph: {error}"); std::process::exit(2); }
        }
    } else { executor.execute(&config).await };
    match result {
        Ok(result) => {
            println!("{}", serde_json::to_string_pretty(&result).unwrap_or_else(|e| format!("{{\"serialization_error\":\"{e}\"}}")));
            if !result.success { std::process::exit(1); }
        }
        Err(error) => {
            eprintln!("cloud build error: {error}");
            std::process::exit(2);
        }
    }
}
