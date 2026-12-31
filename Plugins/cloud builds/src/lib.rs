//! CSquared Cloud Builds: deterministic input hashing, a local executor, and
//! remote-ready result/diagnostic types. The local executor is deliberately
//! separate from transport so the same build request can later run on workers.

pub mod cache;
pub mod cli;
pub mod executor;
pub mod ffi_loader;
pub mod orchestrator;
pub mod build_graph;
pub mod package;
pub mod sandbox;
pub mod attestation;
pub mod remote;
pub mod coordinator;
pub mod execution_journal;
pub mod artifact_store;
pub mod dependency;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CloudBuildConfig {
    pub target_architecture: String,
    /// Supported initially: c, cpp, rust, swift.
    pub language_plugin: String,
    pub source_path: PathBuf,
    pub optimization_level: u8,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub environment: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub sandbox: sandbox::SandboxPolicy,
    /// Optional Cargo target names to select; empty means select the best single artifact.
    #[serde(default)]
    pub artifact_targets: Vec<String>,
}

impl CloudBuildConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !self.source_path.is_dir() {
            return Err(format!("Source directory does not exist: {}", self.source_path.display()));
        }
        if self.optimization_level > 3 {
            return Err("Optimization level must be between 0 and 3".into());
        }
        if self.target_architecture.trim().is_empty() {
            return Err("Target architecture cannot be empty".into());
        }
        if !matches!(self.language_plugin.to_ascii_lowercase().as_str(), "c" | "cpp" | "c++" | "rust" | "swift") {
            return Err(format!("Unsupported language plugin: {}", self.language_plugin));
        }
        if !self.artifact_targets.is_empty() && !self.language_plugin.eq_ignore_ascii_case("rust") {
            return Err("artifact_targets selection is currently supported only for Rust projects".into());
        }
        for (key, value) in &self.environment {
            if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
                return Err("Invalid environment variable supplied to build".into());
            }
            let upper = key.to_ascii_uppercase();
            if ["TOKEN", "PASSWORD", "SECRET", "PRIVATE", "CREDENTIAL", "AUTH", "API_KEY", "ACCESS_KEY", "SSH", "COOKIE"]
                .iter().any(|needle| upper.contains(needle)) {
                return Err(format!("Secrets must not be supplied in build environment: {key}"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildDiagnostic {
    pub level: String,
    pub message: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildResult {
    pub success: bool,
    #[serde(default)]
    pub artifacts: Vec<BuildArtifact>,
    pub artifact_path: Option<PathBuf>,
    pub artifact_sha256: Option<String>,
    pub cache_hit: bool,
    pub build_key: String,
    pub logs: String,
    pub diagnostics: Vec<BuildDiagnostic>,
    pub execution_time_ms: u64,
    pub toolchain: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildArtifact { pub name: String, pub path: PathBuf, pub sha256: String }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactManifest { pub name: String, pub file_name: String, pub sha256: String }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildManifest {
    pub schema_version: u32,
    pub build_key: String,
    pub target_architecture: String,
    pub language_plugin: String,
    pub optimization_level: u8,
    pub toolchain: String,
    pub artifact_sha256: String,
    #[serde(default)]
    pub artifacts: Vec<ArtifactManifest>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_optimization() {
        let c = CloudBuildConfig {
            target_architecture: "x86_64-unknown-linux-gnu".into(),
            language_plugin: "c".into(),
            source_path: std::env::temp_dir(),
            optimization_level: 4,
            timeout_seconds: None,
            environment: Default::default(),
            sandbox: Default::default(),
            artifact_targets: Vec::new(),
        };
        assert!(c.validate().is_err());
    }
}
