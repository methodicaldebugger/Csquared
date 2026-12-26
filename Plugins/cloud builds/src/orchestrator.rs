use crate::{executor::LocalExecutor, BuildResult, CloudBuildConfig};
use std::{error::Error, path::Path};

/// The orchestration boundary is intentionally transport-independent. Foundry
/// can call this locally today; a remote executor can implement the same
/// request/result contract in a later milestone.
pub struct OrchestratorBridge {
    executor: LocalExecutor,
}

impl OrchestratorBridge {
    pub fn new(cache_dir: impl Into<std::path::PathBuf>, artifact_dir: impl Into<std::path::PathBuf>) -> Self {
        Self { executor: LocalExecutor::new(cache_dir, artifact_dir) }
    }

    pub fn with_remote_cache(mut self, base_url: impl Into<String>, token: impl Into<String>) -> Self {
        self.executor = self.executor.with_remote_cache(base_url, token);
        self
    }

    pub async fn dispatch_graph(&self, config: &CloudBuildConfig, graph: &crate::build_graph::BuildGraph)
        -> Result<BuildResult, Box<dyn Error + Send + Sync>> {
        self.executor.execute_graph(config, graph).await
    }

    pub async fn dispatch_build(&self, source_dir: &Path, target_arch: &str, lang: &str,
        opt_level: u8, output_dest: &Path) -> Result<BuildResult, Box<dyn Error + Send + Sync>> {
        let config = CloudBuildConfig {
            target_architecture: target_arch.to_string(),
            language_plugin: lang.to_string(),
            source_path: source_dir.to_path_buf(),
            optimization_level: opt_level,
            timeout_seconds: None,
            environment: Default::default(),
            sandbox: Default::default(),
            artifact_targets: Vec::new(),
        };
        let mut result = self.executor.execute(&config).await?;
        if result.success {
            if let Some(artifact) = &result.artifact_path {
                if let Some(parent) = output_dest.parent() { std::fs::create_dir_all(parent)?; }
                std::fs::copy(artifact, output_dest)?;
                result.artifact_path = Some(output_dest.to_path_buf());
            }
        }
        Ok(result)
    }
}
