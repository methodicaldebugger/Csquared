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
    /// Require a VM-backed OCI runtime such as Kata Containers.
    #[serde(default)] pub vm_isolation: bool,
    /// Optional host filesystem quota in MiB. Requires CSQUARED_DISK_QUOTA_HELPER.
    #[serde(default)] pub disk_quota_mb: Option<u32>,
}
fn default_memory() -> u32 { 2048 }
fn default_cpus() -> f32 { 2.0 }
fn default_pids() -> u32 { 256 }
fn default_network() -> String { "none".into() }
impl Default for SandboxPolicy {
    fn default() -> Self { Self { enabled: false, image: None, memory_mb: default_memory(), cpus: default_cpus(), pids_limit: default_pids(), network: default_network(), vm_isolation: false, disk_quota_mb: None } }
}

pub struct CommandSpec { pub program: String, pub args: Vec<String>, pub cleanup: Option<(String, Vec<String>)> }

pub fn is_digest_pinned(image: &str) -> bool {
    match image.rsplit_once("@sha256:") {
        Some((name, digest)) => !name.trim().is_empty() && digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        None => false,
    }
}

pub fn wrap_in_container(program: &str, args: &[String], workspace: &Path, policy: &SandboxPolicy, environment: &BTreeMap<String, String>) -> Result<CommandSpec, String> {
    if !policy.enabled { return Ok(CommandSpec { program: program.into(), args: args.to_vec(), cleanup: None }); }
    let image = policy.image.as_ref().filter(|s| !s.trim().is_empty()).ok_or("Sandbox is enabled but no container image was configured")?;
    if !is_digest_pinned(image) { return Err("Sandbox images must be pinned by an image@sha256:<64-hex-digest> reference".into()); }
    if policy.memory_mb < 128 || !policy.cpus.is_finite() || policy.cpus <= 0.0 || policy.pids_limit == 0 { return Err("Invalid sandbox resource limits".into()); }
    if policy.network != "none" { return Err("Only network=none is currently supported by the sandbox policy".into()); }
    let workspace = std::fs::canonicalize(workspace).map_err(|e| e.to_string())?;
    #[cfg(unix)] {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(&workspace).map_err(|e| e.to_string())?;
        if metadata.uid() == 0 { return Err("Do not run sandbox workers as root; use a dedicated unprivileged service account".into()); }
    }
    let runtime = container_runtime();
    let container_name = format!("csquared-build-{}", workspace.file_name().and_then(|v| v.to_str()).unwrap_or("workspace"));
    let mut docker_args = vec!["run".into(), "--rm".into(), format!("--name={container_name}"), "--pull=never".into(), "--network=none".into(), "--read-only".into(),
        "--cap-drop=ALL".into(), "--security-opt=no-new-privileges".into(),
        format!("--memory={}m", policy.memory_mb), format!("--cpus={}", policy.cpus),
        format!("--pids-limit={}", policy.pids_limit), "--tmpfs=/tmp:rw,noexec,nosuid,size=256m".into(),
        "--mount".into(), format!("type=bind,src={},dst=/workspace,rw", workspace.display()),
        "--workdir=/workspace".into()];
    if policy.vm_isolation {
        let kata_runtime = std::env::var("CSQUARED_KATA_RUNTIME").unwrap_or_else(|_| "kata".into());
        docker_args.push(format!("--runtime={kata_runtime}"));
    }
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
    std::env::var("CSQUARED_CONTAINER_RUNTIME").unwrap_or_else(|_| if cfg!(windows) { "docker".into() } else { "podman".into() })
}

/// Verify that the configured OCI runtime advertises the requested VM runtime.
/// This is a preflight check, not a cryptographic proof of guest isolation; host
/// operators must still validate the runtime configuration and guest boundary.
pub async fn verify_vm_runtime(policy: &SandboxPolicy) -> Result<(), String> {
    if !policy.vm_isolation { return Ok(()); }
    let runtime = container_runtime();
    let requested = std::env::var("CSQUARED_KATA_RUNTIME").unwrap_or_else(|_| "kata".into());
    let output = tokio::process::Command::new(&runtime)
        .args(["info", "--format", "{{json .Runtimes}}"])
        .output().await
        .map_err(|e| format!("Could not query OCI runtime '{runtime}' for VM runtime '{requested}': {e}"))?;
    if !output.status.success() {
        return Err(format!("OCI runtime '{runtime}' info failed while checking VM runtime '{requested}': {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    let details = String::from_utf8_lossy(&output.stdout);
    if !details.contains(&requested) {
        return Err(format!("OCI runtime '{runtime}' does not advertise requested VM runtime '{requested}'. Refusing to run a VM-isolated build without a registered runtime."));
    }
    Ok(())
}


/// Apply a host filesystem/project quota before the sandbox starts. A helper is
/// required because quota support is filesystem-specific (XFS, ext4 project
/// quotas, etc.); silently ignoring a requested quota would be unsafe.
pub async fn apply_disk_quota(workspace: &Path, policy: &SandboxPolicy) -> Result<(), String> {
    let Some(limit) = policy.disk_quota_mb else { return Ok(()); };
    if limit < 64 { return Err("Disk quota must be at least 64 MiB".into()); }
    let helper = std::env::var("CSQUARED_DISK_QUOTA_HELPER").map_err(|_| "disk_quota_mb requires CSQUARED_DISK_QUOTA_HELPER pointing to a host quota helper")?;
    let workspace_text = workspace.to_string_lossy().to_string();
    let limit_text = limit.to_string();
    let status = tokio::process::Command::new(&helper).args(["apply", "--path", workspace_text.as_str(), "--size-mb", limit_text.as_str()])
        .status().await.map_err(|e| format!("Could not run disk quota helper: {e}"))?;
    if !status.success() { return Err(format!("Disk quota helper failed with status {status}")); }
    Ok(())
}

pub async fn release_disk_quota(workspace: &Path, policy: &SandboxPolicy) {
    if policy.disk_quota_mb.is_none() { return; }
    if let Ok(helper) = std::env::var("CSQUARED_DISK_QUOTA_HELPER") {
        let workspace_text = workspace.to_string_lossy().to_string();
        let _ = tokio::process::Command::new(helper).args(["remove", "--path", workspace_text.as_str()]).status().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_full_sha256_image_pins() {
        assert!(is_digest_pinned(&format!("toolchain@sha256:{}", "a".repeat(64))));
        assert!(!is_digest_pinned("toolchain:latest"));
        assert!(!is_digest_pinned("toolchain@sha256:abcd"));
    }

    #[test]
    fn default_policy_does_not_claim_isolation() {
        let policy = SandboxPolicy::default();
        assert!(!policy.enabled);
        assert!(!policy.vm_isolation);
        assert!(policy.disk_quota_mb.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn disk_quota_helper_apply_and_release_are_invoked() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let helper = temp.path().join("quota-helper.sh");
        let log = temp.path().join("calls.log");
        std::fs::write(&helper, format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display())).unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&helper, permissions).unwrap();
        let previous_helper = std::env::var_os("CSQUARED_DISK_QUOTA_HELPER");
        std::env::set_var("CSQUARED_DISK_QUOTA_HELPER", &helper);
        let policy = SandboxPolicy { disk_quota_mb: Some(128), ..Default::default() };
        apply_disk_quota(temp.path(), &policy).await.unwrap();
        release_disk_quota(temp.path(), &policy).await;
        if let Some(value) = previous_helper { std::env::set_var("CSQUARED_DISK_QUOTA_HELPER", value); }
        else { std::env::remove_var("CSQUARED_DISK_QUOTA_HELPER"); }
        let calls = std::fs::read_to_string(log).unwrap();
        assert!(calls.contains("apply --path"));
        assert!(calls.contains("--size-mb 128"));
        assert!(calls.contains("remove --path"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn vm_preflight_requires_runtime_to_advertise_kata() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("fake-oci-runtime.sh");
        std::fs::write(&runtime, r##"#!/bin/sh
echo '{"kata":{}}'
"##).unwrap();
        let mut permissions = std::fs::metadata(&runtime).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&runtime, permissions).unwrap();
        let old_runtime = std::env::var_os("CSQUARED_CONTAINER_RUNTIME");
        let old_kata = std::env::var_os("CSQUARED_KATA_RUNTIME");
        std::env::set_var("CSQUARED_CONTAINER_RUNTIME", &runtime);
        std::env::set_var("CSQUARED_KATA_RUNTIME", "kata");
        let policy = SandboxPolicy { enabled: true, vm_isolation: true, ..Default::default() };
        assert!(verify_vm_runtime(&policy).await.is_ok());
        std::env::set_var("CSQUARED_KATA_RUNTIME", "missing-runtime");
        assert!(verify_vm_runtime(&policy).await.is_err());
        if let Some(value) = old_runtime { std::env::set_var("CSQUARED_CONTAINER_RUNTIME", value); }
        else { std::env::remove_var("CSQUARED_CONTAINER_RUNTIME"); }
        if let Some(value) = old_kata { std::env::set_var("CSQUARED_KATA_RUNTIME", value); }
        else { std::env::remove_var("CSQUARED_KATA_RUNTIME"); }
    }

}
