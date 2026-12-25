//! Container sandbox command construction. A temporary directory alone is
//! not a sandbox; callers must opt into this policy and supply a pinned image.
use std::path::Path;
use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SandboxPolicy {
    pub enabled: bool,
    /// Prefer an immutable image digest (image@sha256:...).
    pub image: Option<String>,
    #[serde(default = "default_memory")] pub memory_mb: u32,
    #[serde(default = "default_cpus")] pub cpus: f32,
    #[serde(default = "default_pids")] pub pids_limit: u32,
    #[serde(default = "default_network")] pub network: String,
}
fn default_memory() -> u32 { 2048 }
fn default_cpus() -> f32 { 2.0 }
fn default_pids() -> u32 { 256 }
fn default_network() -> String { "none".into() }
impl Default for SandboxPolicy {
    fn default() -> Self { Self { enabled: false, image: None, memory_mb: default_memory(), cpus: default_cpus(), pids_limit: default_pids(), network: default_network() } }
}

pub struct CommandSpec { pub program: String, pub args: Vec<String>, pub cleanup: Option<(String, Vec<String>)> }

pub fn wrap_in_container(program: &str, args: &[String], workspace: &Path, policy: &SandboxPolicy, environment: &BTreeMap<String, String>) -> Result<CommandSpec, String> {
    if !policy.enabled { return Ok(CommandSpec { program: program.into(), args: args.to_vec(), cleanup: None }); }
    let image = policy.image.as_ref().filter(|s| !s.trim().is_empty()).ok_or("Sandbox is enabled but no container image was configured")?;
    if !image.contains("@sha256:") { return Err("Sandbox images must be pinned by immutable @sha256 digest".into()); }
    if policy.memory_mb < 128 || policy.cpus <= 0.0 || policy.pids_limit == 0 { return Err("Invalid sandbox resource limits".into()); }
    if policy.network != "none" { return Err("Only network=none is currently supported by the sandbox policy".into()); }
    let workspace = std::fs::canonicalize(workspace).map_err(|e| e.to_string())?;
    #[cfg(unix)] {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(&workspace).map_err(|e| e.to_string())?;
        if metadata.uid() == 0 { return Err("Do not run sandbox workers as root; use a dedicated unprivileged service account".into()); }
    }
    let runtime = container_runtime();
    let container_name = format!("fusion-build-{}", workspace.file_name().and_then(|v| v.to_str()).unwrap_or("workspace"));
    let mut docker_args = vec!["run".into(), "--rm".into(), format!("--name={container_name}"), "--pull=never".into(), "--network=none".into(), "--read-only".into(),
        "--cap-drop=ALL".into(), "--security-opt=no-new-privileges".into(),
        format!("--memory={}m", policy.memory_mb), format!("--cpus={}", policy.cpus),
        format!("--pids-limit={}", policy.pids_limit), "--tmpfs=/tmp:rw,noexec,nosuid,size=256m".into(),
        "--mount".into(), format!("type=bind,src={},dst=/workspace,rw", workspace.display()),
        "--workdir=/workspace".into()];
    #[cfg(unix)] {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(&workspace).map_err(|e| e.to_string())?;
        docker_args.push(format!("--user={}:{}", metadata.uid(), metadata.gid()));
    }
    for (key, value) in environment { docker_args.push("--env".into()); docker_args.push(format!("{key}={value}")); }
    docker_args.push(image.clone());
    docker_args.push(program.into());
    let workspace_text = workspace.to_string_lossy();
    for arg in args {
        let replaced = arg.replace(workspace_text.as_ref(), "/workspace");
        docker_args.push(replaced);
    }
    Ok(CommandSpec { program: runtime.clone(), args: docker_args, cleanup: Some((runtime, vec!["rm".into(), "-f".into(), container_name])) })
}

pub fn container_runtime() -> String {
    std::env::var("FUSION_CONTAINER_RUNTIME").unwrap_or_else(|_| if cfg!(windows) { "docker".into() } else { "podman".into() })
}
