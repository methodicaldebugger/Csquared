use crate::{cache, ArtifactManifest, BuildArtifact, BuildDiagnostic, BuildManifest, BuildResult, CloudBuildConfig};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Instant,
};
use tokio::{io::{AsyncBufReadExt, BufReader}, process::Command, sync::mpsc, time::{timeout, Duration}};

#[derive(Clone, Debug)]
pub struct LocalExecutor {
    pub cache_dir: PathBuf,
    pub artifact_dir: PathBuf,
    pub default_timeout_seconds: u64,
}

impl LocalExecutor {
    pub fn new(cache_dir: impl Into<PathBuf>, artifact_dir: impl Into<PathBuf>) -> Self {
        Self { cache_dir: cache_dir.into(), artifact_dir: artifact_dir.into(), default_timeout_seconds: 900 }
    }

    pub async fn execute(&self, config: &CloudBuildConfig) -> Result<BuildResult, Box<dyn std::error::Error + Send + Sync>> {
        self.execute_with_log_sender(config, None).await
    }

    pub async fn execute_with_log_sender(&self, config: &CloudBuildConfig, log_sender: Option<mpsc::UnboundedSender<String>>) -> Result<BuildResult, Box<dyn std::error::Error + Send + Sync>> {
        config.validate().map_err(|e| format!("Invalid build request: {e}"))?;
        let started = Instant::now();
        fs::create_dir_all(&self.cache_dir)?;
        fs::create_dir_all(&self.artifact_dir)?;

        let (tool, version) = toolchain(&config.language_plugin, &config.sandbox).await?;
        let source_hash = cache::source_tree_hash(&config.source_path)?;
        let key_material = format!(
            "fusion-cloud-build-v2\n{}\n{}\n{}\n{}\n{}",
            source_hash, config.target_architecture, config.language_plugin.to_ascii_lowercase(),
            config.optimization_level, version
        ) + &serde_json::to_string(&config.environment).unwrap_or_default()
          + &serde_json::to_string(&config.artifact_targets).unwrap_or_default()
          + &serde_json::to_string(&config.sandbox).unwrap_or_default();
        let build_key = cache::hash_bytes(key_material.as_bytes());
        let entry = cache::cache_entry(&self.cache_dir, &build_key);
        let cached_manifest = entry.join("manifest.json");

        if cached_manifest.is_file() {
            let manifest: BuildManifest = serde_json::from_slice(&fs::read(&cached_manifest)?)?;
            if manifest.schema_version == 2 && manifest.build_key == build_key && !manifest.artifacts.is_empty() {
                let mut artifacts = Vec::new();
                let mut valid = true;
                for item in &manifest.artifacts {
                    let cached = entry.join("artifacts").join(&item.file_name);
                    if !cached.is_file() || cache::hash_file(&cached)? != item.sha256 { valid = false; break; }
                    let destination = self.artifact_dir.join(format!("{}-{}", &build_key[..16], item.file_name));
                    fs::copy(&cached, &destination)?;
                    artifacts.push(BuildArtifact { name: item.name.clone(), path: destination, sha256: item.sha256.clone() });
                }
                if valid && !artifacts.is_empty() {
                    let first = &artifacts[0];
                    return Ok(BuildResult { success: true, artifact_path: Some(first.path.clone()), artifact_sha256: Some(first.sha256.clone()),
                        artifacts, cache_hit: true, build_key, logs: "Build cache hit; all artifact hashes verified.".into(),
                        diagnostics: vec![], execution_time_ms: started.elapsed().as_millis() as u64, toolchain: format!("{tool} ({version})") });
                }
            }
        }

        let workspace = tempfile::tempdir()?;
        copy_project(&config.source_path, workspace.path())?;
        let output = workspace.path().join(artifact_filename(&config.language_plugin));
        let (program, args) = build_command(config, workspace.path(), &output)?;
        let mut effective_environment = config.environment.clone();
        effective_environment.insert("LC_ALL".into(), "C".into());
        effective_environment.insert("LANG".into(), "C".into());
        if config.language_plugin.eq_ignore_ascii_case("rust") && config.optimization_level > 0 {
            effective_environment.insert("CARGO_PROFILE_RELEASE_OPT_LEVEL".into(), config.optimization_level.to_string());
        }
        let command_spec = crate::sandbox::wrap_in_container(&program, &args, workspace.path(), &config.sandbox, &effective_environment)
            .map_err(|e| format!("Sandbox policy error: {e}"))?;
        let mut command = Command::new(&command_spec.program);
        command.args(&command_spec.args).current_dir(if config.sandbox.enabled { std::env::temp_dir() } else { workspace.path().to_path_buf() })
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .kill_on_drop(true);
        for (key, value) in &effective_environment { command.env(key, value); }

        let seconds = config.timeout_seconds.unwrap_or(self.default_timeout_seconds).max(1);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return Ok(failure(build_key, format!("Could not start {}: {error}", command_spec.program), started, format!("{tool} ({version})"))),
        };
        let Some(stdout_pipe) = child.stdout.take() else { let _ = child.kill().await; return Err("Could not capture compiler stdout".into()); };
        let Some(stderr_pipe) = child.stderr.take() else { let _ = child.kill().await; return Err("Could not capture compiler stderr".into()); };
        let (line_tx, mut line_rx) = mpsc::unbounded_channel::<(&'static str, String)>();
        let stdout_tx = line_tx.clone();
        let stdout_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout_pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await { if stdout_tx.send(("stdout", line)).is_err() { break; } }
        });
        let stderr_tx = line_tx.clone();
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr_pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await { if stderr_tx.send(("stderr", line)).is_err() { break; } }
        });
        drop(line_tx);
        let process_result = timeout(Duration::from_secs(seconds), async {
            let wait = child.wait();
            tokio::pin!(wait);
            let mut status = None;
            let mut stdout_text = String::new();
            let mut stderr_text = String::new();
            let mut pipes_closed = false;
            loop {
                tokio::select! {
                    result = &mut wait, if status.is_none() => { status = Some(result?); }
                    line = line_rx.recv(), if !pipes_closed => {
                        match line {
                            Some((stream, text)) => {
                                if stream == "stdout" { stdout_text.push_str(&text); stdout_text.push('\n'); }
                                else { stderr_text.push_str(&text); stderr_text.push('\n'); }
                                if let Some(sender) = &log_sender { let _ = sender.send(format!("{stream}: {text}")); }
                            }
                            None => pipes_closed = true,
                        }
                    }
                }
                if status.is_some() && pipes_closed { break; }
            }
            Ok::<_, std::io::Error>((status.expect("child status must be available"), stdout_text, stderr_text))
        }).await;
        let (exit_status, stdout, stderr) = match process_result {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => return Err(Box::new(error)),
            Err(_) => {
                let _ = child.kill().await;
                if let Some((cleanup_program, cleanup_args)) = &command_spec.cleanup {
                    let _ = Command::new(cleanup_program).args(cleanup_args).output().await;
                }
                stdout_task.abort(); stderr_task.abort();
                return Ok(failure(build_key, format!("Build timed out after {seconds} seconds; the worker terminated the container/process."), started, format!("{tool} ({version})")));
            }
        };
        let _ = stdout_task.await;
        let _ = stderr_task.await;
        let logs = format!("command: {} {}\nexit: {}\n\nstdout:\n{}\nstderr:\n{}",
            command_spec.program, command_spec.args.join(" "), exit_status, stdout, stderr);
        let diagnostics = parse_diagnostics(&stderr);

        let produced_artifacts = if config.language_plugin.eq_ignore_ascii_case("rust") {
            find_rust_artifacts(&stdout, workspace.path(), &config.artifact_targets)
        } else { vec![(config.language_plugin.clone(), output.clone())] };
        if produced_artifacts.is_empty() {
            return Ok(failure(build_key, format!("Build completed but no matching artifacts were produced.\n{logs}"), started, format!("{tool} ({version})")));
        }
        if !exit_status.success() || produced_artifacts.iter().any(|(_, path)| !path.is_file()) {
            return Ok(BuildResult { success: false, artifacts: vec![], artifact_path: None, artifact_sha256: None, cache_hit: false,
                build_key, logs, diagnostics, execution_time_ms: started.elapsed().as_millis() as u64,
                toolchain: format!("{tool} ({version})") });
        }

        let artifacts_cache = entry.join("artifacts");
        fs::create_dir_all(&artifacts_cache)?;
        let mut artifact_infos = Vec::new();
        let mut artifact_manifests = Vec::new();
        for (name, source) in &produced_artifacts {
            let sha256 = cache::hash_file(source)?;
            let extension = source.extension().and_then(|v| v.to_str()).unwrap_or("bin");
            let safe_name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
            let file_name = format!("{safe_name}.{extension}");
            let cached_path = artifacts_cache.join(&file_name);
            fs::copy(source, &cached_path)?;
            let destination = self.artifact_dir.join(format!("{}-{}", &build_key[..16], file_name));
            fs::copy(source, &destination)?;
            artifact_infos.push(BuildArtifact { name: name.clone(), path: destination, sha256: sha256.clone() });
            artifact_manifests.push(ArtifactManifest { name: name.clone(), file_name, sha256 });
        }
        let first = artifact_infos.first().ok_or("No artifacts were copied")?;
        let manifest = BuildManifest {
            schema_version: 2, build_key: build_key.clone(),
            target_architecture: config.target_architecture.clone(),
            language_plugin: config.language_plugin.clone(),
            optimization_level: config.optimization_level,
            toolchain: format!("{tool} ({version})"), artifact_sha256: first.sha256.clone(),
            artifacts: artifact_manifests,
        };
        fs::write(entry.join("manifest.json"), serde_json::to_vec_pretty(&manifest)?)?;
        let mut dependencies = std::collections::BTreeMap::new();
        if config.language_plugin.eq_ignore_ascii_case("rust") {
            let cargo_lock = workspace.path().join("Cargo.lock");
            if cargo_lock.is_file() {
                let parsed: toml::Value = toml::from_str(&fs::read_to_string(cargo_lock)?)?;
                if let Some(packages) = parsed.get("package").and_then(toml::Value::as_array) {
                    for package in packages {
                        if let (Some(name), Some(version)) = (package.get("name").and_then(toml::Value::as_str), package.get("version").and_then(toml::Value::as_str)) {
                            let source = package.get("source").and_then(toml::Value::as_str).unwrap_or("registry/local");
                            let checksum = package.get("checksum").and_then(toml::Value::as_str).unwrap_or("");
                            dependencies.insert(format!("{name}@{version}"), format!("{source} {checksum}"));
                        }
                    }
                }
            }
        }
        let lock = crate::build_graph::DependencyLock { schema_version: 1, graph_id: build_key.clone(),
            input_sha256: source_hash.clone(), toolchains: [(tool.clone(), crate::build_graph::ToolchainProvenance {
                executable: tool.clone(), version: version.clone(), executable_sha256: None })].into_iter().collect(),
            dependencies };
        fs::write(entry.join("build.lock.json"), serde_json::to_vec_pretty(&lock)?)?;

        Ok(BuildResult {
            success: true, artifact_path: Some(first.path.clone()), artifact_sha256: Some(first.sha256.clone()),
            artifacts: artifact_infos, cache_hit: false, build_key, logs, diagnostics,
            execution_time_ms: started.elapsed().as_millis() as u64,
            toolchain: format!("{tool} ({version})"),
        })
    }
}

fn artifact_filename(language: &str) -> &'static str {
    if language.eq_ignore_ascii_case("rust") { "fusion_build_artifact.bin" }
    else if cfg!(target_os = "windows") { "fusion_build.dll" }
    else if cfg!(target_os = "macos") { "libfusion_build.dylib" }
    else { "libfusion_build.so" }
}

fn find_rust_artifacts(stdout: &str, workspace: &Path, selected: &[String]) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else { continue };
        if value.get("reason").and_then(Value::as_str) != Some("compiler-artifact") { continue; }
        let Some(target) = value.get("target") else { continue };
        let name = target.get("name").and_then(Value::as_str).unwrap_or("artifact");
        if !selected.is_empty() && !selected.iter().any(|s| s == name) { continue; }
        let kinds = target.get("kind").and_then(Value::as_array);
        let eligible = kinds.map(|k| k.iter().any(|v| matches!(v.as_str(), Some("cdylib" | "dylib" | "staticlib" | "bin" | "lib")))).unwrap_or(false);
        if !eligible { continue; }
        let Some(names) = value.get("filenames").and_then(Value::as_array) else { continue };
        let mut candidates = Vec::new();
        for filename in names.iter().filter_map(Value::as_str) {
            let raw = PathBuf::from(filename);
            let path = if raw.starts_with("/workspace") { raw.strip_prefix("/workspace").map(|r| workspace.join(r)).unwrap_or(raw) }
                else if raw.is_absolute() { raw } else { workspace.join(raw) };
            if !path.is_file() { continue; }
            let priority = if filename.ends_with(".so") || filename.ends_with(".dylib") || filename.ends_with(".dll") { 0 }
                else if filename.ends_with(".exe") || path.extension().is_none() { 1 }
                else if filename.ends_with(".a") { 2 } else if filename.ends_with(".rlib") { 3 } else { 9 };
            if priority < 9 { candidates.push((priority, path)); }
        }
        candidates.sort_by_key(|(priority, path)| (*priority, path.clone()));
        if let Some((_, artifact)) = candidates.into_iter().next() { found.push((name.to_string(), artifact)); }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.dedup_by(|a, b| a.0 == b.0);
    found
}

async fn toolchain(language: &str, sandbox: &crate::sandbox::SandboxPolicy) -> Result<(String, String), Box<dyn std::error::Error + Send + Sync>> {
    let name = match language.to_ascii_lowercase().as_str() {
        "c" => "clang", "cpp" | "c++" => "clang++", "rust" => "cargo", "swift" => "swiftc",
        other => return Err(format!("Unsupported language: {other}").into()),
    };
    if sandbox.enabled {
        let image = sandbox.image.as_deref().unwrap_or("unconfigured-image");
        return Ok((name.into(), format!("container-image:{image}")));
    }
    let output = Command::new(name).arg("--version").output().await
        .map_err(|e| format!("Required toolchain '{name}' is unavailable: {e}"))?;
    if !output.status.success() { return Err(format!("Could not query {name} version").into()); }
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.lines().next().unwrap_or("unknown version").trim().to_string();
    Ok((name.into(), version))
}

fn build_command(config: &CloudBuildConfig, root: &Path, output: &Path)
    -> Result<(String, Vec<String>), Box<dyn std::error::Error + Send + Sync>> {
    let opt = format!("-O{}", config.optimization_level);
    let target = config.target_architecture.clone();
    match config.language_plugin.to_ascii_lowercase().as_str() {
        "c" | "cpp" | "c++" => {
            let ext = if config.language_plugin.eq_ignore_ascii_case("c") { "c" } else { "cc" };
            let mut sources = Vec::new();
            for entry in walkdir::WalkDir::new(root).follow_links(false) {
                let entry = entry?;
                if entry.file_type().is_file() && entry.path().extension().and_then(|s| s.to_str())
                    .map(|s| if ext == "c" { s == "c" } else { s == "cc" || s == "cpp" || s == "cxx" }).unwrap_or(false) {
                    sources.push(entry.path().to_string_lossy().to_string());
                }
            }
            sources.sort();
            if sources.is_empty() { return Err(format!("No .{ext} source files found in project").into()); }
            let compiler = if ext == "c" { "clang" } else { "clang++" };
            let mut args = vec!["-shared".into(), "-fPIC".into(), opt, "--target".into(), target, "-o".into(), output.to_string_lossy().to_string()];
            args.extend(sources);
            Ok((compiler.into(), args))
        }
        "swift" => {
            let mut sources = Vec::new();
            for entry in walkdir::WalkDir::new(root).follow_links(false) {
                let entry = entry?;
                if entry.file_type().is_file() && entry.path().extension().and_then(|s| s.to_str()) == Some("swift") {
                    sources.push(entry.path().to_string_lossy().to_string());
                }
            }
            sources.sort();
            if sources.is_empty() { return Err("No .swift source files found in project".into()); }
            let swift_opt = if config.optimization_level == 0 { "-Onone" } else { "-O" };
            let mut args = vec!["-emit-library".into(), swift_opt.into(), "-target".into(), target, "-o".into(), output.to_string_lossy().to_string()];
            args.extend(sources);
            Ok(("swiftc".into(), args))
        }
        "rust" => {
            let manifest = root.join("Cargo.toml");
            if !manifest.is_file() { return Err("Rust project must contain Cargo.toml".into()); }
            let mut args = vec!["build".into(), "--manifest-path".into(), manifest.to_string_lossy().to_string()];
            if config.optimization_level > 0 { args.push("--release".into()); }
            if config.artifact_targets.len() == 1 { args.extend(["--package".into(), config.artifact_targets[0].clone()]); }
            args.extend(["--target".into(), target, "--message-format=json".into()]);
            // Rust's actual artifact location is resolved from cargo's JSON output below.
            let _ = output;
            Ok(("cargo".into(), args))
        }
        _ => Err("Unsupported language".into()),
    }
}

fn copy_project(source: &Path, destination: &Path) -> std::io::Result<()> {
    for entry in walkdir::WalkDir::new(source).follow_links(false) {
        let entry = entry.map_err(std::io::Error::other)?;
        let relative = entry.path().strip_prefix(source).map_err(std::io::Error::other)?;
        if relative.components().any(|c| matches!(c.as_os_str().to_str(), Some(".git" | "target" | ".fusion-cache"))) { continue; }
        if entry.file_type().is_symlink() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "symlinks are not allowed in build inputs"));
        }
        let target = destination.join(relative);
        if entry.file_type().is_dir() { fs::create_dir_all(&target)?; }
        else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn parse_diagnostics(stderr: &str) -> Vec<BuildDiagnostic> {
    stderr.lines().filter(|line| {
        let l = line.to_ascii_lowercase(); l.contains("error:") || l.contains("warning:")
    }).map(|line| {
        let lower = line.to_ascii_lowercase();
        BuildDiagnostic {
            level: if lower.contains("error:") { "error" } else { "warning" }.into(),
            message: line.trim().to_string(), file: None, line: None, column: None,
        }
    }).collect()
}

fn failure(key: String, logs: String, started: std::time::Instant, toolchain: String) -> BuildResult {
    BuildResult { success: false, artifacts: vec![], artifact_path: None, artifact_sha256: None, cache_hit: false,
        build_key: key, diagnostics: parse_diagnostics(&logs), logs,
        execution_time_ms: started.elapsed().as_millis() as u64, toolchain }
}
