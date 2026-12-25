use clap::Parser;
use fusion_plugin_cloud_builds::{cli::CloudBuildCli, executor::LocalExecutor, CloudBuildConfig};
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
        sandbox: fusion_plugin_cloud_builds::sandbox::SandboxPolicy {
            enabled: cli.sandbox_image.is_some(), image: cli.sandbox_image, ..Default::default()
        },
        artifact_targets: cli.artifact_targets,
    };
    let executor = LocalExecutor {
        cache_dir: cli.cache_dir,
        artifact_dir: cli.artifact_dir,
        default_timeout_seconds: cli.timeout,
    };
    match executor.execute(&config).await {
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
